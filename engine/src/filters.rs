//! List filters (FR-025 to FR-031): size basis and presets, time windows,
//! depth, glob, and the composed `EntryFilter`.

use crate::db::MimeBucket;
use crate::entry::Kind;
use crate::rules::{junk_class, JunkClass};

/// Which size basis a filter applies to (FR-011 keeps both).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SizeBasis {
    Logical,
    #[default]
    Ondisk,
}

/// Size filter (FR-025): min/max on either basis; presets are strict ">N".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SizeFilter {
    pub basis: SizeBasis,
    pub min_bytes: Option<u64>,
    pub max_bytes: Option<u64>,
    /// Presets are strictly greater; an explicit range is inclusive.
    pub min_exclusive: bool,
}

pub const PRESET_100MB: u64 = 100_000_000;
pub const PRESET_1GB: u64 = 1_000_000_000;
pub const PRESET_10GB: u64 = 10_000_000_000;

impl SizeFilter {
    pub fn preset(min: u64, basis: SizeBasis) -> SizeFilter {
        SizeFilter {
            basis,
            min_bytes: Some(min),
            max_bytes: None,
            min_exclusive: true,
        }
    }

    pub fn range(min: u64, max: u64, basis: SizeBasis) -> SizeFilter {
        SizeFilter {
            basis,
            min_bytes: Some(min),
            max_bytes: Some(max),
            min_exclusive: false,
        }
    }

    pub fn matches(&self, logical: u64, ondisk: u64) -> bool {
        let v = match self.basis {
            SizeBasis::Logical => logical,
            SizeBasis::Ondisk => ondisk,
        };
        let lower = self
            .min_bytes
            .is_none_or(|m| if self.min_exclusive { v > m } else { v >= m });
        lower && self.max_bytes.is_none_or(|m| v <= m)
    }
}

/// Which timestamp a created/modified filter applies to (Q8: birthtime, else
/// mtime marked approximate).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeField {
    Birth,
    Modified,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TimeFilter {
    pub field: Option<TimeField>,
    pub after_ns: Option<u64>,
    pub before_ns: Option<u64>,
}

impl TimeFilter {
    /// FR-026 presets: last 24 h, 7 d, 30 d, 90 d.
    pub fn within_days(days: u64, field: TimeField, now_ns: u64) -> TimeFilter {
        TimeFilter {
            field: Some(field),
            after_ns: Some(now_ns.saturating_sub(days.saturating_mul(86_400 * 1_000_000_000))),
            before_ns: None,
        }
    }

    /// Sort key for created-/modified-descending views (FR-027).
    pub fn sort_key(&self, birth_ns: u64, mtime_ns: u64) -> u64 {
        match self.field {
            Some(TimeField::Modified) => mtime_ns,
            _ => {
                if birth_ns > 0 {
                    birth_ns
                } else {
                    mtime_ns
                }
            }
        }
    }

    /// True when the row is shown through the birthtime→mtime fallback, so the
    /// UI can render the approximate badge (FR-026).
    pub fn approximate(&self, birth_ns: u64) -> bool {
        birth_ns == 0 && self.field != Some(TimeField::Modified)
    }

    pub fn matches(&self, birth_ns: u64, mtime_ns: u64) -> bool {
        let value = match self.field {
            Some(TimeField::Modified) => mtime_ns,
            // Birth is the default view; a missing birthtime falls back to
            // mtime (approximate, flagged elsewhere by birth_approx).
            _ => {
                if birth_ns > 0 {
                    birth_ns
                } else {
                    mtime_ns
                }
            }
        };
        // Half-open window: after is inclusive, before is exclusive.
        self.after_ns.is_none_or(|a| value >= a) && self.before_ns.is_none_or(|b| value < b)
    }
}

/// One row of the list filter state (FR-025–FR-027, FR-029–FR-031).
#[derive(Clone, Debug, Default)]
pub struct EntryFilter {
    /// Scan root: depth is measured below it.
    pub root: String,
    /// Filesystem kind (file/dir/symlink/other).
    pub kinds: Option<Vec<Kind>>,
    /// FR-029 content buckets (video, images, archives, code, VM, logs…).
    pub content_kinds: Option<Vec<MimeBucket>>,
    /// Extensions without the dot, case-insensitive.
    pub extensions: Option<Vec<String>>,
    /// Case-insensitive substring of the file name.
    pub name_contains: Option<String>,
    /// Glob on the full path (`*` and `?`).
    pub glob: Option<String>,
    pub size: SizeFilter,
    pub time: TimeFilter,
    /// Maximum depth below the scan root (0 = the root itself).
    pub max_depth: Option<u32>,
    pub show_metadata_junk: bool,
    pub show_likely_junk: bool,
}

impl EntryFilter {
    #[allow(clippy::too_many_arguments)]
    pub fn matches(
        &self,
        path: &str,
        kind: Kind,
        logical: u64,
        ondisk: u64,
        birth_ns: u64,
        mtime_ns: u64,
    ) -> bool {
        if let Some(kinds) = &self.kinds {
            if !kinds.contains(&kind) {
                return false;
            }
        }
        let name = path.rsplit('/').next().unwrap_or(path);
        if let Some(buckets) = &self.content_kinds {
            if kind == Kind::File && !buckets.contains(&MimeBucket::of(name)) {
                return false;
            }
        }
        if let Some(exts) = &self.extensions {
            let ext = extension_of(name).unwrap_or_default();
            if !exts.iter().any(|e| e.eq_ignore_ascii_case(ext)) {
                return false;
            }
        }
        if let Some(needle) = &self.name_contains {
            if !name.to_lowercase().contains(&needle.to_lowercase()) {
                return false;
            }
        }
        if let Some(pattern) = &self.glob {
            if !glob_match(pattern, path) {
                return false;
            }
        }
        if !self.size.matches(logical, ondisk) {
            return false;
        }
        if !self.time.matches(birth_ns, mtime_ns) {
            return false;
        }
        if let Some(max) = self.max_depth {
            if depth_below(&self.root, path) > max {
                return false;
            }
        }
        // Only components below the scan root count: a scan rooted inside
        // ~/Library/Caches must not classify everything as junk.
        let rel = if self.root.is_empty() {
            path
        } else {
            path.strip_prefix(self.root.trim_end_matches('/'))
                .unwrap_or(path)
                .trim_start_matches('/')
        };
        match junk_class(rel, kind) {
            JunkClass::Metadata => self.show_metadata_junk,
            JunkClass::LikelyJunk => self.show_likely_junk,
            JunkClass::None => true,
        }
    }
}

/// FR-039/FR-040: never delete-suggestible and never trashable (VM and raw
/// disk images, media libraries).
pub fn extension_of(name: &str) -> Option<&str> {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => Some(ext),
        _ => None,
    }
}

/// Depth below the scan root: root itself = 0, direct children = 1, …
pub fn depth_below(root: &str, path: &str) -> u32 {
    let root = root.trim_end_matches('/');
    let rest = path.strip_prefix(root).unwrap_or(path);
    let rest = rest.trim_start_matches('/');
    if rest.is_empty() {
        0
    } else {
        rest.matches('/').count() as u32 + 1
    }
}

/// Minimal `*`/`?` glob matcher (paths use `/` as a literal separator, no
/// character classes).
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut mark) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_filter_basis_and_presets() {
        let f = SizeFilter::preset(PRESET_100MB, SizeBasis::Ondisk);
        assert!(!f.matches(PRESET_100MB, PRESET_100MB)); // strict ">"
        assert!(f.matches(0, PRESET_100MB + 1));
        assert!(f.matches(0, PRESET_10GB));
        let logical = SizeFilter::preset(PRESET_100MB, SizeBasis::Logical);
        assert!(logical.matches(PRESET_100MB + 1, 0));
        assert!(!logical.matches(PRESET_100MB, PRESET_10GB));
        assert!(SizeFilter::default().matches(0, 0));
        let ranged = SizeFilter::range(10, 20, SizeBasis::Ondisk);
        assert!(!ranged.matches(0, 9));
        assert!(ranged.matches(0, 10));
        assert!(ranged.matches(0, 20));
        assert!(!ranged.matches(0, 21));
    }

    #[test]
    fn time_filter_uses_birth_then_mtime() {
        let f = TimeFilter {
            field: None,
            after_ns: Some(100),
            before_ns: Some(200),
        };
        assert!(f.matches(150, 999));
        assert!(!f.matches(50, 999));
        // Missing birthtime falls back to mtime.
        assert!(f.matches(0, 150));
        let m = TimeFilter {
            field: Some(TimeField::Modified),
            after_ns: Some(100),
            before_ns: None,
        };
        assert!(m.matches(0, 150));
        assert!(!m.matches(150, 50));
    }

    #[test]
    fn glob_and_depth() {
        assert!(glob_match("*.swift", "main.swift"));
        assert!(glob_match("/a/*/c", "/a/b/c"));
        assert!(!glob_match("/a/*/c", "/a/b/d"));
        assert!(glob_match("*", ""));
        assert!(glob_match("a?c", "abc"));
        // A literal '*' in the text must not defeat the wildcard.
        assert!(glob_match("/r/*a", "/r/*ba"));
        assert_eq!(depth_below("/Users/me", "/Users/me"), 0);
        assert_eq!(depth_below("/Users/me", "/Users/me/a"), 1);
        assert_eq!(depth_below("/Users/me", "/Users/me/a/b"), 2);
        assert_eq!(depth_below("/Users/me/", "/Users/me/a"), 1);
    }

    #[test]
    fn entry_filter_composes() {
        let f = EntryFilter {
            root: "/r".into(),
            kinds: Some(vec![Kind::File]),
            size: SizeFilter::range(10, 100, SizeBasis::Ondisk),
            max_depth: Some(2),
            ..Default::default()
        };
        assert!(f.matches("/r/a/b.txt", Kind::File, 20, 20, 0, 0));
        assert!(!f.matches("/r/a/b.txt", Kind::Dir, 20, 20, 0, 0));
        assert!(!f.matches("/r/a/b.txt", Kind::File, 5, 5, 0, 0));
        assert!(!f.matches("/r/a/b/c/d.txt", Kind::File, 20, 20, 0, 0));
        assert!(!f.matches("/r/a/._b", Kind::File, 20, 20, 0, 0));
        assert!(!f.matches("/r/a/node_modules", Kind::Dir, 20, 20, 0, 0));

        let show = EntryFilter {
            show_metadata_junk: true,
            show_likely_junk: true,
            ..Default::default()
        };
        assert!(show.matches("/r/a/._b", Kind::File, 20, 20, 0, 0));
        assert!(show.matches("/r/a/node_modules", Kind::Dir, 20, 20, 0, 0));

        let content = EntryFilter {
            content_kinds: Some(vec![MimeBucket::Video]),
            ..Default::default()
        };
        assert!(content.matches("/r/movie.mov", Kind::File, 0, 0, 0, 0));
        assert!(!content.matches("/r/photo.png", Kind::File, 0, 0, 0, 0));

        let named = EntryFilter {
            extensions: Some(vec!["SWIFT".into()]),
            name_contains: Some("MAIN".into()),
            glob: Some("/r/*/main.swift".into()),
            ..Default::default()
        };
        assert!(named.matches("/r/src/main.swift", Kind::File, 0, 0, 0, 0));
    }

    #[test]
    fn junk_is_relative_to_scan_root() {
        let in_caches = EntryFilter {
            root: "/r/Library/Caches".into(),
            ..Default::default()
        };
        assert!(in_caches.matches("/r/Library/Caches/a/b.bin", Kind::File, 0, 0, 0, 0));
        let wider = EntryFilter {
            root: "/r".into(),
            ..Default::default()
        };
        assert!(!wider.matches("/r/Library/Caches/a/b.bin", Kind::File, 0, 0, 0, 0));
    }

    #[test]
    fn time_presets_and_approximate_badge() {
        let now = 1_000 * 86_400 * 1_000_000_000u64;
        let week = TimeFilter::within_days(7, TimeField::Modified, now);
        assert!(week.matches(0, now - 86_400 * 1_000_000_000));
        assert!(!week.matches(0, now - 8 * 86_400 * 1_000_000_000));
        assert!(TimeFilter::default().approximate(0));
        assert!(!TimeFilter::default().approximate(5));
        assert_eq!(week.sort_key(0, 42), 42);
    }

    #[test]
    fn dotfiles_have_no_extension() {
        assert_eq!(extension_of(".bashrc"), None);
        assert_eq!(extension_of("a.tar.gz"), Some("gz"));
        assert_eq!(extension_of("noext"), None);
    }
}
