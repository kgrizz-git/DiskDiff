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

extern "C" {
    /// Reentrant getmntinfo: the caller owns the returned buffer.
    /// On Intel macOS the inode64 variant is the real symbol.
    #[cfg_attr(
        all(target_os = "macos", target_arch = "x86_64"),
        link_name = "getmntinfo_r_np$INODE64"
    )]
    fn getmntinfo_r_np(mntbufp: *mut *mut libc::statfs, flags: libc::c_int) -> libc::c_int;
}

/// One mounted filesystem, with the raw mount-point path.
pub struct MountInfo {
    pub path: Vec<u8>,
    pub dev: u64,
    pub ino: u64,
}

/// Path-aware mount table used to recheck a resumed scan.
pub fn mount_table() -> Vec<MountInfo> {
    let mut out = Vec::new();
    let mut buf: *mut libc::statfs = std::ptr::null_mut();
    let n = unsafe { getmntinfo_r_np(&mut buf, libc::MNT_NOWAIT) };
    if n <= 0 || buf.is_null() {
        return out;
    }
    for i in 0..n as usize {
        let sf = unsafe { &*buf.add(i) };
        let path = unsafe { CStr::from_ptr(sf.f_mntonname.as_ptr()) };
        let bytes = path.to_bytes().to_vec();
        if let Ok(md) = fs::metadata(path.to_str().unwrap_or("")) {
            out.push(MountInfo {
                path: bytes,
                dev: md.dev(),
                ino: md.ino(),
            });
        }
    }
    unsafe { libc::free(buf as *mut libc::c_void) };
    out
}

/// `(st_dev, st_ino)` of every mounted filesystem root. Comparing identities
/// (not paths) is firmlink-safe: `/Volumes/X` and `/System/Volumes/Data/Volumes/X`
/// are the same mount root reached by different paths.
pub fn mount_roots() -> HashSet<(u64, u64)> {
    let mut roots = HashSet::new();
    let mut buf: *mut libc::statfs = std::ptr::null_mut();
    let n = unsafe { getmntinfo_r_np(&mut buf, libc::MNT_NOWAIT) };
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
    unsafe { libc::free(buf as *mut libc::c_void) };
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
