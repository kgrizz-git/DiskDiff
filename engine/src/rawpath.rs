//! Raw-byte path helpers shared by checkpoint and resume.

use std::path::PathBuf;

/// Parent of a raw path. `/` is its own parent. A bare name has none.
pub(crate) fn parent(path: &[u8]) -> &[u8] {
    match path.iter().rposition(|b| *b == b'/') {
        Some(0) => &path[..1],
        Some(i) => &path[..i],
        None => &[],
    }
}

/// True when `path` lies strictly below `dir`, including when `dir` is `/`.
pub(crate) fn under(path: &[u8], dir: &[u8]) -> bool {
    path.len() > dir.len()
        && path.starts_with(dir)
        && (dir.ends_with(b"/") || path[dir.len()] == b'/')
}

/// The spelling stored for a scan root: no trailing or repeated separators.
/// Child paths are joined onto the root, so `/a/b/` and `/a/b` must not
/// become two different roots.
pub(crate) fn normalize_root(root: impl Into<PathBuf>) -> PathBuf {
    root.into().components().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_spelling_and_parents() {
        assert_eq!(normalize_root("/a//b/"), PathBuf::from("/a/b"));
        assert_eq!(normalize_root("/"), PathBuf::from("/"));
        assert_eq!(parent(b"/a"), b"/");
        assert_eq!(parent(b"/"), b"/");
        assert!(under(b"/a", b"/"));
        assert!(under(b"/a/b", b"/a"));
        assert!(!under(b"/ab", b"/a"));
        assert!(!under(b"/", b"/"));
    }
}
