//! Scan-root identity used by a checkpoint manifest.
//!
//! The root device comes from `stat` after following a symlinked root, matching
//! the scan. The volume UUID comes from `getattrlist` `ATTR_VOL_UUID` on that
//! same followed root. Either read failing makes the checkpoint not resumable.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

const ATTR_BIT_MAP_COUNT: u16 = 5;
const ATTR_VOL_INFO: u32 = 0x8000_0000;
const ATTR_VOL_UUID: u32 = 0x0004_0000;

#[repr(C)]
struct AttrList {
    bitmapcount: u16,
    reserved: u16,
    commonattr: u32,
    volattr: u32,
    dirattr: u32,
    fileattr: u32,
    forkattr: u32,
}

/// Device id and volume UUID of the followed scan root.
pub fn root_identity(root: &Path) -> Option<(u64, String)> {
    let dev = std::fs::metadata(root).ok()?.dev();
    let uuid = volume_uuid(root)?;
    Some((dev, uuid))
}

fn volume_uuid(root: &Path) -> Option<String> {
    let c_path = CString::new(root.as_os_str().as_bytes()).ok()?;
    let mut attrs = AttrList {
        bitmapcount: ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: 0,
        volattr: ATTR_VOL_INFO | ATTR_VOL_UUID,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let mut buf = [0u8; 32];
    let rc = unsafe {
        libc::getattrlist(
            c_path.as_ptr(),
            (&mut attrs as *mut AttrList).cast(),
            buf.as_mut_ptr().cast(),
            buf.len(),
            0,
        )
    };
    if rc != 0 {
        return None;
    }
    let len = u32::from_ne_bytes(buf[0..4].try_into().ok()?) as usize;
    if len < 20 {
        return None;
    }
    let raw = &buf[4..20];
    if raw.iter().all(|b| *b == 0) {
        return None;
    }
    Some(format!(
        "{:02X}{:02X}{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7], raw[8], raw[9], raw[10],
        raw[11], raw[12], raw[13], raw[14], raw[15]
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_dir_has_a_volume_uuid() {
        let dir = std::env::temp_dir();
        let (dev, uuid) = root_identity(&dir).expect("volume identity");
        assert!(dev > 0);
        assert_eq!(uuid.len(), 36);
        assert!(uuid.as_bytes().iter().any(|b| *b != b'0' && *b != b'-'));
    }
}
