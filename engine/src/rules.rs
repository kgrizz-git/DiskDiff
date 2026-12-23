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

pub fn trash_denylisted(name: &str, kind: Kind) -> bool {
    if MimeBucket::of(name) == MimeBucket::Vm || name.eq_ignore_ascii_case("disk") {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    // Time Machine backup stores (FR-052): never delete-suggestible.
    if lower.ends_with(".backupbundle") || lower == "backups.backupdb" {
        return true;
    }
    // In-flight downloads and live documents (FR-040).
    if [
        ".crdownload",
        ".partial",
        ".download",
        ".qb",
        ".parts",
        ".part",
    ]
    .iter()
    .any(|suffix| lower.ends_with(suffix))
        || lower.starts_with(".~lock")
        || lower.starts_with("~$")
    {
        return true;
    }
    if kind == Kind::Dir {
        // Media/creative libraries and VM packages: never suggestible.
        return [
            ".photoslibrary",
            ".photolibrary",
            ".musiclibrary",
            ".tvlibrary",
            ".imovielibrary",
            ".aplibrary",
            ".theater",
            ".fcpbundle",
            ".imovieevent",
            ".band",
            ".logicx",
            ".utm",
            ".vmwarevm",
            ".pvm",
            ".hdd",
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

/// `/etc`, `/var`, `/tmp` are firmlink aliases of `/private/...`; the Data
/// volume (when addressed by its mount point) aliases the firmlinked root.
fn strip_prefix_ci<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    let bytes = path.as_bytes();
    let wanted = prefix.as_bytes();
    if bytes.len() >= wanted.len() && bytes[..wanted.len()].eq_ignore_ascii_case(wanted) {
        path.get(wanted.len()..)
    } else {
        None
    }
}

fn canonical_alias(path: &str) -> String {
    let unmounted = if path.eq_ignore_ascii_case("/System/Volumes/Data") {
        "/".to_string()
    } else if let Some(rest) = strip_prefix_ci(path, "/System/Volumes/Data/") {
        format!("/{rest}")
    } else {
        path.to_string()
    };
    let lower = unmounted.to_ascii_lowercase();
    for alias in ["etc", "var", "tmp"] {
        let prefix = format!("/{alias}");
        if lower == prefix || lower.starts_with(&format!("{prefix}/")) {
            return format!("/private{unmounted}");
        }
    }
    unmounted
}

/// Case-insensitive `/Users/<component>` extraction (also the Data-volume
/// path alias of `/Users`).
fn users_component(path: &[u8]) -> Option<&[u8]> {
    const PREFIXES: [&[u8]; 2] = [b"/Users/", b"/System/Volumes/Data/Users/"];
    for prefix in PREFIXES {
        if path.len() >= prefix.len() && path[..prefix.len()].eq_ignore_ascii_case(prefix) {
            let rest = &path[prefix.len()..];
            let end = rest.iter().position(|b| *b == b'/').unwrap_or(rest.len());
            if end > 0 {
                return Some(&rest[..end]);
            }
        }
    }
    None
}

fn is_or_under_ci(path: &[u8], prefix: &[u8]) -> bool {
    path.len() >= prefix.len()
        && path[..prefix.len()].eq_ignore_ascii_case(prefix)
        && (path.len() == prefix.len() || path[prefix.len()] == b'/')
}

/// FR-013/Q18: details of other users' home directories (and root's) are
/// never streamed or recorded; their bytes remain in the unlabeled totals.
pub fn is_other_users_path(path: &[u8], home: &[u8]) -> bool {
    if let Some(user) = users_component(path) {
        return match users_component(home) {
            Some(current) => !user.eq_ignore_ascii_case(current),
            None => true,
        };
    }
    is_or_under_ci(path, b"/var/root")
        || is_or_under_ci(path, b"/private/var/root")
        || is_or_under_ci(path, b"/System/Volumes/Data/private/var/root")
        || is_or_under_ci(path, b"/System/Volumes/Data/var/root")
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
    // Case-insensitive: macOS volumes are case-insensitive by default and
    // canonicalize may keep the caller's case, so /system must count.
    let lower = p.to_ascii_lowercase();
    const SEALED: [&str; 10] = [
        "/System",
        "/usr",
        "/bin",
        "/sbin",
        "/Library",
        "/private/etc",
        "/private/var/db",
        "/private/var/root",
        "/dev",
        "/cores",
    ];
    if SEALED.iter().any(|sealed| {
        let sealed = sealed.to_ascii_lowercase();
        lower == sealed || lower.starts_with(&format!("{sealed}/"))
    }) {
        return true;
    }
    let home = home.trim_end_matches('/').to_ascii_lowercase();
    if lower == "/users" {
        return true; // the users root itself
    }
    if lower.starts_with("/users/") && (lower == home || !lower.starts_with(&format!("{home}/"))) {
        return true; // another user's data, or the home root itself
    }
    false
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
    fn trash_denylist_protects_vm_media_and_inflight() {
        assert!(trash_denylisted("vm.qcow2", Kind::File));
        assert!(trash_denylisted("disk.dmg", Kind::File));
        assert!(trash_denylisted("disk", Kind::File));
        assert!(trash_denylisted("Photos.photoslibrary", Kind::Dir));
        assert!(trash_denylisted("Music.musiclibrary", Kind::Dir));
        assert!(trash_denylisted("Project.fcpbundle", Kind::Dir));
        assert!(trash_denylisted("Virtual Machine.utm", Kind::Dir));
        assert!(trash_denylisted("Windows.vmwarevm", Kind::Dir));
        assert!(trash_denylisted("Clip.imovielibrary", Kind::Dir));
        assert!(trash_denylisted("Photos.aplibrary", Kind::Dir));
        assert!(trash_denylisted("movie.mp4.crdownload", Kind::File));
        assert!(trash_denylisted("file.partial", Kind::File));
        assert!(trash_denylisted("firefox.part", Kind::File));
        assert!(trash_denylisted(".~lock.report.docx", Kind::File));
        assert!(trash_denylisted("~$report.docx", Kind::File));
        assert!(trash_denylisted("Backups.backupdb", Kind::Dir));
        assert!(trash_denylisted("Mac.backupbundle", Kind::Dir));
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
        assert!(trash_path_denylisted(
            "/System/Volumes/Data/Users/other/file",
            Kind::File,
            home
        ));
        assert!(!trash_path_denylisted(
            "/System/Volumes/Data/Users/me/file",
            Kind::File,
            home
        ));
        assert!(trash_path_denylisted(
            "/system/volumes/data/users/other/file",
            Kind::File,
            home
        ));
        assert!(trash_path_denylisted(
            "/System/Volumes/Data/private/var/root/x",
            Kind::File,
            home
        ));
        assert!(trash_path_denylisted(
            "/System/Volumes/Data/var/root/x",
            Kind::File,
            home
        ));
        assert!(trash_path_denylisted("/etc/hosts", Kind::File, home));
        assert!(trash_path_denylisted("/var/db/x", Kind::File, home));
        assert!(trash_path_denylisted("System/Library/x", Kind::File, home));
        // Case-insensitive volumes: different case must not bypass the check.
        assert!(trash_path_denylisted("/system/library/x", Kind::File, home));
        assert!(trash_path_denylisted("/users/other/x", Kind::File, home));
        assert!(trash_path_denylisted("/Users", Kind::Dir, home));
        assert!(trash_path_denylisted("/var/root/x", Kind::File, home));
        assert!(trash_path_denylisted("/dev/disk0", Kind::File, home));
        assert!(trash_path_denylisted(
            "/Volumes/TM/Backups.backupdb/Mac/2026-12-22/file",
            Kind::File,
            home
        ));
        assert!(trash_path_denylisted(
            "/Volumes/TM/Mac.backupbundle/band/file",
            Kind::File,
            home
        ));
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
        // Non-ASCII bytes straddling the 21-byte prefix length must not panic.
        let utf8 = format!("/{}é/x", "a".repeat(19));
        assert_eq!(utf8.len(), 24);
        assert_eq!(strip_prefix_ci(&utf8, "/System/Volumes/Data/"), None);
        assert_eq!(
            canonical_alias("/SYSTEM/VOLUMES/DATA/ETC/hosts"),
            "/private/ETC/hosts"
        );
        assert_eq!(
            canonical_alias("/system/volumes/data/Users/me"),
            "/Users/me"
        );
    }
}
