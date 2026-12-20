//! Name and size rules: junk classification, bundle handling, list filters.
//!
//! Pure predicates shared by the CLI, the UI and tests. Nothing here touches
//! the filesystem.

use crate::entry::Kind;

/// How an entry is hidden by default (FR-008 / FR-031).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JunkClass {
    /// Metadata/noise: AppleDouble, `.DS_Store`, Spotlight/FSEvents trash…
    Metadata,
    /// Real content that users usually want hidden from aggregate views
    /// (`node_modules`, caches, build output…).
    LikelyJunk,
    None,
}

/// FR-008 metadata junk hidden by default. `Show all` reveals it with
/// provenance.
pub fn metadata_junk(name: &str) -> bool {
    name.starts_with("._")
        || matches!(
            name,
            ".DS_Store"
                | "System Volume Information"
                | "$RECYCLE.BIN"
                | ".fseventsd"
                | ".Spotlight-V100"
                | ".Trashes"
                | ".DocumentRevisions-V100"
        )
}

/// FR-031 likely-junk directories hidden by default in aggregate views
/// (list/search default to showing them).
pub fn likely_junk_dir(name: &str) -> bool {
    matches!(
        name,
        "node_modules"
            | ".venv"
            | "Pods"
            | "target"
            | "Caches"
            | "DerivedData"
            | ".build"
            | "__pycache__"
            | ".next"
            | "dist"
            | ".gradle"
            | ".cargo"
    )
}

/// Classify one entry. `.git/objects` is junk; `.git` itself is not.
pub fn junk_class(name: &str, parent_name: &str) -> JunkClass {
    if metadata_junk(name) {
        return JunkClass::Metadata;
    }
    if likely_junk_dir(name) || (name == "objects" && parent_name == ".git") {
        return JunkClass::LikelyJunk;
    }
    JunkClass::None
}

/// How a bundle-like directory is presented (FR-016).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BundleKind {
    /// Top-level user-visible bundle: collapsed.
    Visible,
    /// Disk image / sparsebundle: collapsed by default, drill-in allowed
    /// with the deep-directory warning.
    ContainerImage,
}

pub fn bundle_kind(name: &str) -> Option<BundleKind> {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".app") || lower.ends_with(".photoslibrary") {
        Some(BundleKind::Visible)
    } else if lower.ends_with(".sparsebundle")
        || lower.ends_with(".sparseimage")
        || lower.ends_with(".dmg")
        || lower.ends_with(".iso")
    {
        Some(BundleKind::ContainerImage)
    } else {
        None
    }
}

/// Size filter (FR-025). Presets are decimal MB/GB as users read them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SizeFilter {
    pub min_bytes: Option<u64>,
    pub max_bytes: Option<u64>,
}

pub const PRESET_100MB: u64 = 100_000_000;
pub const PRESET_1GB: u64 = 1_000_000_000;
pub const PRESET_10GB: u64 = 10_000_000_000;

impl SizeFilter {
    pub fn above(min: u64) -> SizeFilter {
        SizeFilter {
            min_bytes: Some(min),
            max_bytes: None,
        }
    }

    pub fn matches(&self, ondisk: u64) -> bool {
        self.min_bytes.is_none_or(|m| ondisk >= m) && self.max_bytes.is_none_or(|m| ondisk <= m)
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
        self.after_ns.is_none_or(|a| value >= a) && self.before_ns.is_none_or(|b| value <= b)
    }
}

/// One row of the list filter state (FR-025–FR-027, FR-029–FR-031).
#[derive(Clone, Debug, Default)]
pub struct EntryFilter {
    pub kinds: Option<Vec<Kind>>,
    pub size: SizeFilter,
    pub time: TimeFilter,
    /// Maximum depth below the scan root (0 = the root itself).
    pub max_depth: Option<u32>,
    pub show_metadata_junk: bool,
    pub show_likely_junk: bool,
}

impl EntryFilter {
    pub fn matches(
        &self,
        path: &str,
        parent_name: &str,
        kind: Kind,
        ondisk: u64,
        birth_ns: u64,
        mtime_ns: u64,
    ) -> bool {
        if let Some(kinds) = &self.kinds {
            if !kinds.contains(&kind) {
                return false;
            }
        }
        if !self.size.matches(ondisk) {
            return false;
        }
        if !self.time.matches(birth_ns, mtime_ns) {
            return false;
        }
        if let Some(max) = self.max_depth {
            if depth(path) > max {
                return false;
            }
        }
        let name = path.rsplit('/').next().unwrap_or(path);
        match junk_class(name, parent_name) {
            JunkClass::Metadata => self.show_metadata_junk,
            JunkClass::LikelyJunk => self.show_likely_junk,
            JunkClass::None => true,
        }
    }
}

/// Depth below the scan root, counted as path separators.
pub fn depth(path: &str) -> u32 {
    path.bytes().filter(|b| *b == b'/').count() as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_junk_covers_fr008() {
        for name in [
            "._file",
            ".DS_Store",
            "System Volume Information",
            "$RECYCLE.BIN",
            ".fseventsd",
            ".Spotlight-V100",
            ".Trashes",
            ".DocumentRevisions-V100",
        ] {
            assert!(metadata_junk(name), "{name}");
        }
        assert!(!metadata_junk("photo.jpg"));
        assert!(!metadata_junk(".gitignore"));
    }

    #[test]
    fn likely_junk_and_git_objects() {
        assert!(likely_junk_dir("node_modules"));
        assert!(likely_junk_dir(".venv"));
        assert!(likely_junk_dir("Pods"));
        assert!(likely_junk_dir("target"));
        assert!(!likely_junk_dir("Documents"));
        assert_eq!(junk_class("objects", ".git"), JunkClass::LikelyJunk);
        assert_eq!(junk_class(".git", "repo"), JunkClass::None);
        assert_eq!(junk_class("._x", "repo"), JunkClass::Metadata);
        assert_eq!(junk_class("main.swift", "repo"), JunkClass::None);
    }

    #[test]
    fn bundles_per_fr016() {
        assert_eq!(bundle_kind("Safari.app"), Some(BundleKind::Visible));
        assert_eq!(
            bundle_kind("Photos.photoslibrary"),
            Some(BundleKind::Visible)
        );
        assert_eq!(
            bundle_kind("Backup.sparsebundle"),
            Some(BundleKind::ContainerImage)
        );
        assert_eq!(
            bundle_kind("installer.dmg"),
            Some(BundleKind::ContainerImage)
        );
        assert_eq!(bundle_kind("main.swift"), None);
    }

    #[test]
    fn size_filter_and_presets() {
        let f = SizeFilter::above(PRESET_100MB);
        assert!(!f.matches(PRESET_100MB - 1));
        assert!(f.matches(PRESET_100MB));
        assert!(f.matches(PRESET_10GB));
        assert!(SizeFilter::default().matches(0));
        let ranged = SizeFilter {
            min_bytes: Some(10),
            max_bytes: Some(20),
        };
        assert!(!ranged.matches(9));
        assert!(ranged.matches(10));
        assert!(ranged.matches(20));
        assert!(!ranged.matches(21));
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
    fn entry_filter_composes() {
        let f = EntryFilter {
            kinds: Some(vec![Kind::File]),
            size: SizeFilter::above(10),
            max_depth: Some(2),
            show_metadata_junk: false,
            show_likely_junk: false,
            ..Default::default()
        };
        assert!(f.matches("/a/b.txt", "a", Kind::File, 20, 0, 0));
        assert!(!f.matches("/a/b.txt", "a", Kind::Dir, 20, 0, 0));
        assert!(!f.matches("/a/b.txt", "a", Kind::File, 5, 0, 0));
        assert!(!f.matches("/a/b/c/d.txt", "c", Kind::File, 20, 0, 0));
        assert!(!f.matches("/a/._b", "a", Kind::File, 20, 0, 0));
        assert!(!f.matches("/a/node_modules", "a", Kind::Dir, 20, 0, 0));
        let show = EntryFilter {
            show_metadata_junk: true,
            show_likely_junk: true,
            ..Default::default()
        };
        assert!(show.matches("/a/._b", "a", Kind::File, 20, 0, 0));
        assert!(show.matches("/a/node_modules", "a", Kind::Dir, 20, 0, 0));
    }

    #[test]
    fn depth_counts_separators() {
        assert_eq!(depth("/a"), 1);
        assert_eq!(depth("/a/b/c"), 3);
    }
}
