//! Alias-aware FR-013/Q18 privacy for streamed scan details and saved queries.
//!
//! Other users' file names and issue samples stay hidden. A followed symlink
//! or alias scan root keeps the raw path the walker stored, so a lexical
//! `/Users/<other>` check is not enough: the same bytes may appear under a
//! non-`/Users` prefix. This module resolves the scan/query root once, maps
//! each raw path through that resolved root, and hides a detail when either
//! identity is another user's. If the root cannot be resolved, every detail
//! is suppressed (fail closed). Scan aggregates still count hidden entries.
//!
//! Inputs: a scan or query root path, a raw entry/issue path, and the current
//! user's home directory bytes.
//! Output: whether that path's details must be omitted.
//! Requirements: `rules::is_other_users_path` for the lexical home check;
//! `std::fs::canonicalize` to follow a root alias once per scan/query.

use std::fs;
use std::path::Path;

use crate::rules::is_other_users_path;

/// Root identity resolved once for a scan or saved query.
#[derive(Clone, Debug)]
pub struct PrivacyMap {
    /// Caller-supplied root after trailing-slash normalization. `/` stays `/`.
    scan_root: Vec<u8>,
    /// Canonical root used for mapping. `None` means fail closed.
    resolved_root: Option<Vec<u8>>,
}

impl PrivacyMap {
    /// Resolve `root` once. Relative roots are canonicalized, then mapped.
    /// A missing, still-relative, or otherwise unresolvable root fails closed.
    pub fn resolve(root: &Path) -> Self {
        let scan_root = normalize_root(root.as_os_str().as_encoded_bytes());
        let resolved_root = fs::canonicalize(root).ok().and_then(|canon| {
            if !canon.is_absolute() {
                return None;
            }
            Some(normalize_root(canon.as_os_str().as_encoded_bytes()))
        });
        Self {
            scan_root,
            resolved_root,
        }
    }

    /// True when the root could not be resolved and every detail is hidden.
    pub fn fail_closed(&self) -> bool {
        self.resolved_root.is_none()
    }

    /// Hide entry or issue details for `path`.
    ///
    /// Fail closed hides every path. Otherwise hide when the raw lexical path
    /// or the resolved-root mapping is another user's, so a raw `/Users/bob`
    /// alias cannot leak and a followed alias onto `/Users/Shared` cannot
    /// either. Current-user aliases stay visible and keep their raw paths.
    pub fn hide_details(&self, path: &[u8], home: &[u8]) -> bool {
        if self.fail_closed() {
            return true;
        }
        if is_other_users_path(path, home) {
            return true;
        }
        match self.map_path(path) {
            Some(mapped) if mapped.as_slice() != path => is_other_users_path(&mapped, home),
            _ => false,
        }
    }

    /// Rewrite `path` from the scan root prefix onto the resolved root.
    /// Mapping requires a path boundary (`/a` does not match `/ab`).
    fn map_path(&self, path: &[u8]) -> Option<Vec<u8>> {
        let resolved = self.resolved_root.as_deref()?;
        let root = self.scan_root.as_slice();
        // No alias rewrite is needed when the resolved identity already is the
        // scan root: raw classification above is complete (and allocation-free).
        if root == resolved {
            return None;
        }
        if !is_or_under(path, root) {
            return None;
        }
        if path.len() == root.len() {
            return Some(resolved.to_vec());
        }
        let rest = &path[root.len()..];
        if resolved == b"/" {
            return Some(rest.to_vec());
        }
        let mut mapped = resolved.to_vec();
        mapped.extend_from_slice(rest);
        Some(mapped)
    }
}

/// Strip a trailing slash except for the filesystem root `/`.
fn normalize_root(bytes: &[u8]) -> Vec<u8> {
    if bytes == b"/" {
        return b"/".to_vec();
    }
    let mut out = bytes.to_vec();
    while out.len() > 1 && out.last() == Some(&b'/') {
        out.pop();
    }
    out
}

/// True when `path` is `root` or a descendant, requiring a `/` boundary.
fn is_or_under(path: &[u8], root: &[u8]) -> bool {
    if root == b"/" {
        return path.starts_with(b"/");
    }
    path == root || (path.len() > root.len() && path.starts_with(root) && path[root.len()] == b'/')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn scratch(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../tmp/engine-tests")
            .join(format!("privacy-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn trailing_slash_and_root_slash_normalize() {
        assert_eq!(normalize_root(b"/"), b"/");
        assert_eq!(normalize_root(b"/tmp/alias/"), b"/tmp/alias");
        assert_eq!(normalize_root(b"/tmp/alias"), b"/tmp/alias");
    }

    #[test]
    fn mapping_requires_a_path_boundary() {
        assert!(is_or_under(b"/a/b", b"/a"));
        assert!(is_or_under(b"/a", b"/a"));
        assert!(!is_or_under(b"/ab/c", b"/a"));
        assert!(is_or_under(b"/foo", b"/"));
    }

    #[test]
    fn unresolvable_root_fails_closed() {
        let missing = PathBuf::from("/no/such/diskdiff-privacy-root");
        let map = PrivacyMap::resolve(&missing);
        assert!(map.fail_closed());
        assert!(map.hide_details(b"/tmp/visible.txt", b"/Users/alice"));
    }

    #[test]
    fn alias_onto_shared_hides_mapped_children() {
        let dir = scratch("shared-alias");
        let alias = dir.join("alias");
        std::os::unix::fs::symlink("/Users/Shared", &alias).unwrap();
        let map = PrivacyMap::resolve(&alias);
        assert!(!map.fail_closed());
        let child = alias.join("secret.txt");
        let home = crate::util::home_dir().as_bytes();
        assert!(
            map.hide_details(child.as_os_str().as_encoded_bytes(), home),
            "followed Shared alias must hide raw alias children"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn current_user_alias_keeps_raw_paths_visible() {
        let dir = scratch("home-alias");
        let real = dir.join("real");
        fs::create_dir(&real).unwrap();
        fs::write(real.join("note.txt"), b"x").unwrap();
        let alias = dir.join("alias");
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let map = PrivacyMap::resolve(&alias);
        let child = alias.join("note.txt");
        let home = crate::util::home_dir().as_bytes();
        assert!(!map.hide_details(child.as_os_str().as_encoded_bytes(), home));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn raw_other_user_path_hides_even_without_mapping() {
        let dir = scratch("raw-other");
        let map = PrivacyMap::resolve(&dir);
        let home = b"/Users/alice";
        assert!(map.hide_details(b"/Users/bob/file.txt", home));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn trailing_slash_root_maps_like_the_bare_root() {
        let dir = scratch("slash");
        let alias = dir.join("alias");
        std::os::unix::fs::symlink("/Users/Shared", &alias).unwrap();
        let mut with_slash = alias.clone().into_os_string();
        with_slash.push("/");
        let map = PrivacyMap::resolve(Path::new(&with_slash));
        let child = alias.join("x");
        let home = crate::util::home_dir().as_bytes();
        assert!(map.hide_details(child.as_os_str().as_encoded_bytes(), home));
        fs::remove_dir_all(&dir).unwrap();
    }
}
