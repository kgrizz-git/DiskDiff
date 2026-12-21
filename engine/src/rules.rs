//! Name and size rules: junk classification, bundle handling, list filters.
//!
//! Pure predicates shared by the CLI, the UI and tests. Nothing here touches
//! the filesystem. Content kind buckets reuse [`crate::db::MimeBucket`].

use crate::db::MimeBucket;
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

/// FR-008 metadata junk hidden by default (`Show all` reveals it with
/// provenance). Names are matched case-insensitively.
pub fn metadata_junk(name: &str) -> bool {
    if name.starts_with("._") {
        return true;
    }
    [
        ".ds_store",
        "system volume information",
        "$recycle.bin",
        ".fseventsd",
        ".spotlight-v100",
        ".trashes",
        ".documentrevisions-v100",
    ]
    .iter()
    .any(|j| name.eq_ignore_ascii_case(j))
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

/// Classify one entry by its full path. Any junk component marks the whole
/// subtree (a file inside `node_modules` is junk); a junk *name* only counts
/// for directories when it is the entry itself.
pub fn junk_class(path: &str, kind: Kind) -> JunkClass {
    let comps: Vec<&str> = path.split('/').filter(|c| !c.is_empty()).collect();
    let mut prev = "";
    let mut likely = false;
    for (i, c) in comps.iter().enumerate() {
        if metadata_junk(c) {
            return JunkClass::Metadata;
        }
        let is_last = i + 1 == comps.len();
        if likely_junk_dir(c) && (!is_last || kind == Kind::Dir) {
            likely = true;
        }
        if *c == "objects" && prev == ".git" && (!is_last || kind == Kind::Dir) {
            likely = true;
        }
        prev = c;
    }
    if likely {
        JunkClass::LikelyJunk
    } else {
        JunkClass::None
    }
}

/// How a bundle-like item is presented (FR-010: only top-level user-visible
/// bundles collapse; the caller applies the depth rule).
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
pub fn trash_denylisted(name: &str, kind: Kind) -> bool {
    if MimeBucket::of(name) == MimeBucket::Vm || name.eq_ignore_ascii_case("disk") {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    // In-flight downloads and live documents (FR-040).
    if [".crdownload", ".partial", ".download", ".qb", ".parts"]
        .iter()
        .any(|suffix| lower.ends_with(suffix))
        || lower.starts_with(".~lock")
        || lower.starts_with("~$")
    {
        return true;
    }
    if kind == Kind::Dir {
        // Media and creative libraries: never suggestible.
        return [
            ".photoslibrary",
            ".photolibrary",
            ".musiclibrary",
            ".tvlibrary",
            ".fcpbundle",
            ".imovieevent",
            ".band",
            ".logicx",
        ]
        .iter()
        .any(|suffix| lower.ends_with(suffix));
    }
    false
}

/// Lexically normalize a path: collapse `.`/`..` and duplicate slashes.
pub fn normalize_lexical(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for c in path.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    if absolute {
        format!("/{joined}")
    } else {
        joined
    }
}

/// `/etc`, `/var`, `/tmp` are firmlink aliases of `/private/...`.
fn canonical_alias(path: &str) -> String {
    for alias in ["etc", "var", "tmp"] {
        let prefix = format!("/{alias}");
        if path == prefix || path.starts_with(&format!("{prefix}/")) {
            return format!("/private{path}");
        }
    }
    path.to_string()
}

/// FR-043 action-layer protection on the full path: sealed system locations,
/// other users' home directories, bundle and media-library internals, plus
/// everything `trash_denylisted` covers. Fails closed on an unknown home.
pub fn trash_path_denylisted(path: &str, kind: Kind, home: &str) -> bool {
    if home.is_empty() || !path.starts_with('/') {
        return true; // cannot tell whose data this is, or not absolute: refuse
    }
    let normalized = canonical_alias(&normalize_lexical(path));
    let p = normalized.as_str();
    if p == "/" {
        return true;
    }
    let components: Vec<&str> = p.split('/').filter(|c| !c.is_empty()).collect();
    // Any ancestor that is a bundle or protected container protects the item
    // inside it (/Applications/Foo.app/Contents/..., Photos.photoslibrary/...).
    for (i, component) in components.iter().enumerate() {
        if i + 1 == components.len() {
            break;
        }
        if bundle_kind(component).is_some() || trash_denylisted(component, Kind::Dir) {
            return true;
        }
    }
    let name = components.last().copied().unwrap_or(p);
    if trash_denylisted(name, kind) {
        return true;
    }
    const SEALED: [&str; 7] = [
        "/System",
        "/usr",
        "/bin",
        "/sbin",
        "/Library",
        "/private/etc",
        "/private/var/db",
    ];
    if SEALED
        .iter()
        .any(|sealed| p == *sealed || p.starts_with(&format!("{sealed}/")))
    {
        return true;
    }
    let home = home.trim_end_matches('/');
    if p.starts_with("/Users/") && (p == home || !p.starts_with(&format!("{home}/"))) {
        return true; // another user's data, or the home root itself
    }
    false
}

/// Extension without the dot; a dotfile with no other dot has none.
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
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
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
    fn metadata_junk_covers_fr008_case_insensitively() {
        for name in [
            "._file",
            ".DS_Store",
            ".ds_store",
            "System Volume Information",
            "$Recycle.Bin",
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
        assert_eq!(
            junk_class("/repo/.git/objects/pack/p.pack", Kind::File),
            JunkClass::LikelyJunk
        );
        assert_eq!(junk_class("/repo/.git/config", Kind::File), JunkClass::None);
        assert_eq!(
            junk_class("/repo/node_modules/x/index.js", Kind::File),
            JunkClass::LikelyJunk
        );
        assert_eq!(junk_class("/repo/._x", Kind::File), JunkClass::Metadata);
        // A *file* named like a junk dir is not junk.
        assert_eq!(junk_class("/repo/dist", Kind::File), JunkClass::None);
        assert_eq!(junk_class("/repo/dist", Kind::Dir), JunkClass::LikelyJunk);
        assert_eq!(junk_class("/repo/main.swift", Kind::File), JunkClass::None);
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

    #[test]
    fn trash_denylist_protects_vm_media_and_inflight() {
        assert!(trash_denylisted("vm.qcow2", Kind::File));
        assert!(trash_denylisted("disk.dmg", Kind::File));
        assert!(trash_denylisted("disk", Kind::File));
        assert!(trash_denylisted("Photos.photoslibrary", Kind::Dir));
        assert!(trash_denylisted("Music.musiclibrary", Kind::Dir));
        assert!(trash_denylisted("Project.fcpbundle", Kind::Dir));
        assert!(trash_denylisted("movie.mp4.crdownload", Kind::File));
        assert!(trash_denylisted("file.partial", Kind::File));
        assert!(trash_denylisted(".~lock.report.docx", Kind::File));
        assert!(trash_denylisted("~$report.docx", Kind::File));
        assert!(!trash_denylisted("notes.txt", Kind::File));
        assert!(!trash_denylisted("Caches", Kind::Dir));
    }

    #[test]
    fn trash_path_layer_protects_system_and_other_users() {
        let home = "/Users/me";
        assert!(trash_path_denylisted("/", Kind::Dir, home));
        assert!(trash_path_denylisted("/System/Library/x", Kind::File, home));
        assert!(trash_path_denylisted("/usr/bin/true", Kind::File, home));
        assert!(trash_path_denylisted(
            "/Users/other/Documents/x.zip",
            Kind::File,
            home
        ));
        assert!(trash_path_denylisted(home, Kind::Dir, home));
        assert!(trash_path_denylisted(
            "/Volumes/Extreme SSD/vm.qcow2/",
            Kind::File,
            home
        ));
        assert!(!trash_path_denylisted(
            "/Users/me/Downloads/big.zip",
            Kind::File,
            home
        ));
        assert!(!trash_path_denylisted(
            "/Volumes/Extreme SSD/old.dmg.bak",
            Kind::File,
            home
        ));
        // Bundle and media-library internals are protected.
        assert!(trash_path_denylisted(
            "/Applications/Foo.app/Contents/MacOS/Foo",
            Kind::File,
            home
        ));
        assert!(trash_path_denylisted(
            "/Users/me/Pictures/Photos.photoslibrary/originals/x.jpg",
            Kind::File,
            home
        ));
        // Lexical traversal, firmlink aliases and relative paths cannot bypass.
        assert!(trash_path_denylisted(
            "/Users/me/../other/file",
            Kind::File,
            home
        ));
        assert!(trash_path_denylisted("/etc/hosts", Kind::File, home));
        assert!(trash_path_denylisted("/var/db/x", Kind::File, home));
        assert!(trash_path_denylisted("System/Library/x", Kind::File, home));
        // Fail closed when the home directory is unknown.
        assert!(trash_path_denylisted("/Users/me/x", Kind::File, ""));
    }

    #[test]
    fn normalize_and_aliases() {
        assert_eq!(normalize_lexical("/a/./b//c/../d"), "/a/b/d");
        assert_eq!(normalize_lexical("/"), "/");
        assert_eq!(canonical_alias("/etc/hosts"), "/private/etc/hosts");
        assert_eq!(canonical_alias("/var"), "/private/var");
        assert_eq!(canonical_alias("/Users/me"), "/Users/me");
    }
}
