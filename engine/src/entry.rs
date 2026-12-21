//! Entry record shared by the engine and the C ABI.
//!
//! One filesystem entry as observed during a scan. Paths are raw bytes
//! (POSIX paths are not UTF-8), NUL-free by construction.

use std::ffi::OsStr;
use std::fs::Metadata;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::SystemTime;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File = 0,
    Dir = 1,
    Symlink = 2,
    Other = 3,
}

impl Kind {
    pub fn of(md: &Metadata) -> Kind {
        let ft = md.file_type();
        if ft.is_symlink() {
            Kind::Symlink
        } else if ft.is_dir() {
            Kind::Dir
        } else if ft.is_file() {
            Kind::File
        } else {
            Kind::Other
        }
    }
}

/// Nanoseconds since the Unix epoch, 0 if the time is unavailable.
pub fn system_time_ns(t: Option<SystemTime>) -> u64 {
    t.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

pub fn path_bytes(p: &Path) -> &[u8] {
    p.as_os_str().as_bytes()
}

pub fn name_of(p: &Path) -> &OsStr {
    p.file_name().unwrap_or(p.as_os_str())
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub path: Vec<u8>,
    pub dev: u64,
    pub ino: u64,
    /// APFS clone group ID (0 = not a clone / unknown). Populated from
    /// ATTR_CMNEXT_CLONEID in the identity pass.
    pub clone_id: u64,
    pub kind: Kind,
    pub nlink: u64,
    pub size_logical: u64,
    /// st_blocks * 512 (0 on exFAT, where bulk DATAALLOCSIZE is used instead).
    pub size_ondisk: u64,
    pub birth_ns: u64,
    pub mtime_ns: u64,
    pub ctime_ns: u64,
    /// Online-only placeholder (SF_DATALESS, FR-051): counts no local bytes.
    pub dataless: bool,
    /// Logical size exceeds allocated size (FR-011: show both, never a
    /// misleading single total).
    pub sparse: bool,
}

impl Entry {
    pub fn from_metadata(path: &Path, md: &Metadata) -> Entry {
        Entry {
            path: path_bytes(path).to_vec(),
            dev: md.dev(),
            ino: md.ino(),
            clone_id: 0,
            kind: Kind::of(md),
            nlink: md.nlink(),
            size_logical: md.size(),
            size_ondisk: md.blocks() * 512,
            birth_ns: system_time_ns(md.created().ok()),
            mtime_ns: system_time_ns(md.modified().ok()),
            ctime_ns: md.ctime().max(0) as u64 * 1_000_000_000,
            dataless: false,
            sparse: md.size() > md.blocks() * 512 && md.blocks() > 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn system_time_none_is_zero() {
        assert_eq!(system_time_ns(None), 0);
    }

    #[test]
    fn fifo_is_other_kind() {
        let dir = std::env::temp_dir().join(format!("diskscan-fifo-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let fifo = dir.join("pipe");
        let rc = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(rc.success());
        let md = fs::symlink_metadata(&fifo).unwrap();
        assert_eq!(Kind::of(&md), Kind::Other);
        let e = Entry::from_metadata(&fifo, &md);
        assert_eq!(e.kind, Kind::Other);
        let _ = fs::remove_dir_all(&dir);
    }
}
