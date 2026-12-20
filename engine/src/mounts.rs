//! Mount-point discovery.
//!
//! A container scan must not wander into other filesystems, but a plain
//! `st_dev` comparison also prunes APFS **firmlinks** (`/usr`, `/System`,
//! `/Applications` live on the System volume while their parent path is on
//! Data). Firmlinks are part of the same logical tree, so the walker prunes
//! only real mount points, identified from the OS mount table.

use std::collections::HashSet;
use std::ffi::CStr;
use std::fs;
use std::os::unix::fs::MetadataExt;

/// `(st_dev, st_ino)` of every mounted filesystem root. Comparing identities
/// (not paths) is firmlink-safe: `/Volumes/X` and `/System/Volumes/Data/Volumes/X`
/// are the same mount root reached by different paths.
pub fn mount_roots() -> HashSet<(u64, u64)> {
    let mut roots = HashSet::new();
    let mut buf: *mut libc::statfs = std::ptr::null_mut();
    let n = unsafe { libc::getmntinfo(&mut buf, libc::MNT_NOWAIT) };
    if n <= 0 || buf.is_null() {
        return roots;
    }
    for i in 0..n as usize {
        let sf = unsafe { &*buf.add(i) };
        let path = unsafe { CStr::from_ptr(sf.f_mntonname.as_ptr()) };
        if let Ok(p) = path.to_str() {
            if let Ok(md) = fs::metadata(p) {
                roots.insert((md.dev(), md.ino()));
            }
        }
    }
    roots
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_is_a_mount() {
        let roots = mount_roots();
        assert!(!roots.is_empty(), "mount table should not be empty");
        let md = fs::metadata("/").unwrap();
        assert!(roots.contains(&(md.dev(), md.ino())));
    }
}
