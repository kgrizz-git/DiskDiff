//! Bulk directory metadata via `getattrlistbulk(2)` (FR-004).
//!
//! One syscall returns many entries with their metadata: name, device,
//! object type, birth/mod/change times, flags (dataless), inode, logical and
//! allocated sizes, link count and APFS clone-ID/refcount. This is the fast
//! primitive the P0 spikes measured (~2M entries/s on exFAT vs 1,261/s for
//! `readdir`+`stat`).

use std::ffi::CStr;
use std::fs::File;
use std::os::unix::io::AsRawFd;
use std::path::Path;

use crate::entry::{path_bytes, Entry, Kind};

const ATTR_BIT_MAP_COUNT: u16 = 5;
const ATTR_CMN_RETURNED_ATTRS: u32 = 0x8000_0000;
const ATTR_CMN_NAME: u32 = 0x0000_0001;
const ATTR_CMN_DEVID: u32 = 0x0000_0002;
const ATTR_CMN_OBJTYPE: u32 = 0x0000_0008;
const ATTR_CMN_CRTIME: u32 = 0x0000_0200;
const ATTR_CMN_MODTIME: u32 = 0x0000_0400;
const ATTR_CMN_CHGTIME: u32 = 0x0000_0800;
const ATTR_CMN_FLAGS: u32 = 0x0004_0000;
const ATTR_CMN_FILEID: u32 = 0x0200_0000;
const ATTR_FILE_LINKCOUNT: u32 = 0x0000_0001;
const ATTR_FILE_DATALENGTH: u32 = 0x0000_0200;
const ATTR_FILE_DATAALLOCSIZE: u32 = 0x0000_0400;
const ATTR_CMNEXT_CLONEID: u32 = 0x0000_0100;
const ATTR_CMNEXT_CLONE_REFCNT: u32 = 0x0000_1000;
const FSOPT_ATTR_CMN_EXTENDED: u64 = 0x0000_0020;

/// `SF_DATALESS` from `sys/stat.h`: an online-only placeholder.
pub const SF_DATALESS: u32 = 0x4000_0000;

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

#[repr(C)]
#[derive(Clone, Copy)]
struct AttrRef {
    dataoffset: i32,
    length: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct AttrSet {
    commonattr: u32,
    volattr: u32,
    dirattr: u32,
    fileattr: u32,
    forkattr: u32,
}

extern "C" {
    fn getattrlistbulk(
        dirfd: libc::c_int,
        alist: *mut AttrList,
        attribute_buffer: *mut libc::c_void,
        buffer_size: libc::size_t,
        options: u64,
    ) -> libc::c_int;
}

fn attrlist() -> AttrList {
    AttrList {
        bitmapcount: ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: ATTR_CMN_RETURNED_ATTRS
            | ATTR_CMN_NAME
            | ATTR_CMN_DEVID
            | ATTR_CMN_OBJTYPE
            | ATTR_CMN_CRTIME
            | ATTR_CMN_MODTIME
            | ATTR_CMN_CHGTIME
            | ATTR_CMN_FLAGS
            | ATTR_CMN_FILEID,
        volattr: 0,
        dirattr: 0,
        fileattr: ATTR_FILE_LINKCOUNT | ATTR_FILE_DATALENGTH | ATTR_FILE_DATAALLOCSIZE,
        // CMNEXT attributes live in the forkattr field (sys/attr.h).
        forkattr: ATTR_CMNEXT_CLONEID | ATTR_CMNEXT_CLONE_REFCNT,
    }
}

struct Reader<'a> {
    rec: &'a [u8],
    off: usize,
}

impl<'a> Reader<'a> {
    fn skip_len(&mut self) {
        self.off = 4;
    }

    fn align(&mut self, a: usize) {
        self.off = (self.off + a - 1) & !(a - 1);
    }

    fn take<T: Copy>(&mut self) -> Option<T> {
        let size = std::mem::size_of::<T>();
        if self.off + size > self.rec.len() {
            return None;
        }
        let mut v = std::mem::MaybeUninit::<T>::uninit();
        unsafe {
            std::ptr::copy_nonoverlapping(
                self.rec.as_ptr().add(self.off),
                v.as_mut_ptr() as *mut u8,
                size,
            );
            self.off += size;
            Some(v.assume_init())
        }
    }
}

fn ns(sec: i64, nsec: i64) -> u64 {
    if sec <= 0 {
        return 0;
    }
    (sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(nsec.max(0) as u64)
}

fn parse_record(dir: &Path, rec: &[u8]) -> Option<Entry> {
    let mut r = Reader { rec, off: 0 };
    r.skip_len();
    let ret: AttrSet = r.take()?;

    let mut name = String::new();
    if ret.commonattr & ATTR_CMN_NAME != 0 {
        r.align(4);
        let name_off = r.off;
        let ar: AttrRef = r.take()?;
        let start = (name_off as isize + ar.dataoffset as isize) as usize;
        if start < rec.len() {
            name = CStr::from_bytes_until_nul(&rec[start..])
                .ok()?
                .to_string_lossy()
                .into_owned();
        }
    }

    let mut dev = 0u64;
    if ret.commonattr & ATTR_CMN_DEVID != 0 {
        r.align(4);
        dev = r.take::<u32>()? as u64;
    }
    let mut objtype = 0u32;
    if ret.commonattr & ATTR_CMN_OBJTYPE != 0 {
        r.align(4);
        objtype = r.take()?;
    }
    let mut birth = 0u64;
    if ret.commonattr & ATTR_CMN_CRTIME != 0 {
        r.align(4);
        let sec: i64 = r.take()?;
        let nsec: i64 = r.take()?;
        birth = ns(sec, nsec);
    }
    let mut mtime = 0u64;
    if ret.commonattr & ATTR_CMN_MODTIME != 0 {
        r.align(4);
        let sec: i64 = r.take()?;
        let nsec: i64 = r.take()?;
        mtime = ns(sec, nsec);
    }
    let mut ctime = 0u64;
    if ret.commonattr & ATTR_CMN_CHGTIME != 0 {
        r.align(4);
        let sec: i64 = r.take()?;
        let nsec: i64 = r.take()?;
        ctime = ns(sec, nsec);
    }
    let mut flags = 0u32;
    if ret.commonattr & ATTR_CMN_FLAGS != 0 {
        r.align(4);
        flags = r.take()?;
    }
    let mut ino = 0u64;
    if ret.commonattr & ATTR_CMN_FILEID != 0 {
        r.align(4);
        ino = r.take()?;
    }
    let mut nlink = 1u64;
    if ret.fileattr & ATTR_FILE_LINKCOUNT != 0 {
        r.align(4);
        nlink = r.take::<u32>()? as u64;
    }
    let mut logical = 0u64;
    if ret.fileattr & ATTR_FILE_DATALENGTH != 0 {
        r.align(4);
        logical = r.take()?;
    }
    let mut ondisk = 0u64;
    if ret.fileattr & ATTR_FILE_DATAALLOCSIZE != 0 {
        r.align(4);
        ondisk = r.take()?;
    }
    let mut clone_id = 0u64;
    let mut clone_refcnt = 0u32;
    if ret.forkattr & ATTR_CMNEXT_CLONEID != 0 {
        r.align(8);
        clone_id = r.take()?;
    }
    if ret.forkattr & ATTR_CMNEXT_CLONE_REFCNT != 0 {
        r.align(4);
        clone_refcnt = r.take()?;
    }
    if clone_refcnt <= 1 {
        clone_id = 0; // not sharing extents
    }

    let kind = match objtype {
        1 => Kind::File,
        2 => Kind::Dir,
        5 => Kind::Symlink,
        _ => Kind::Other,
    };
    let path = dir.join(&name);
    let dataless = flags & SF_DATALESS != 0;
    Some(Entry {
        path: path_bytes(&path).to_vec(),
        dev,
        ino,
        clone_id,
        kind,
        nlink,
        size_logical: logical,
        size_ondisk: if dataless { 0 } else { ondisk },
        birth_ns: birth,
        mtime_ns: mtime,
        ctime_ns: ctime,
        dataless,
        sparse: logical > ondisk && ondisk > 0,
    })
}

/// Stream the entries of one directory through `f` using bulk metadata.
/// Returns the number of entries read; an error after some entries were read
/// returns them via the count in `Err`'s payload.
pub fn read_dir<F: FnMut(Entry)>(
    dir: &Path,
    buf: &mut Vec<u8>,
    mut f: F,
) -> Result<u64, (u64, std::io::Error)> {
    let file = File::open(dir).map_err(|e| (0, e))?;
    let fd = file.as_raw_fd();
    let mut al = attrlist();
    if buf.is_empty() {
        buf.resize(256 * 1024, 0);
    }
    let mut total = 0u64;
    loop {
        let n = unsafe {
            getattrlistbulk(
                fd,
                &mut al,
                buf.as_mut_ptr() as *mut libc::c_void,
                buf.len(),
                FSOPT_ATTR_CMN_EXTENDED,
            )
        };
        if n < 0 {
            return Err((total, std::io::Error::last_os_error()));
        }
        if n == 0 {
            return Ok(total);
        }
        let mut off = 0usize;
        for _ in 0..n {
            let len = u32::from_ne_bytes(buf[off..off + 4].try_into().unwrap()) as usize;
            if len < 4 || off + len > buf.len() {
                return Err((
                    total,
                    std::io::Error::new(std::io::ErrorKind::InvalidData, "bad bulk record"),
                ));
            }
            if let Some(e) = parse_record(dir, &buf[off..off + len]) {
                f(e);
                total += 1;
            }
            off += len;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../tmp/engine-tests")
            .join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn bulk_reads_real_entries() {
        let dir = scratch("bulk");
        fs::write(dir.join("a.txt"), b"hello").unwrap();
        fs::create_dir(dir.join("sub")).unwrap();
        std::os::unix::fs::symlink(dir.join("a.txt"), dir.join("link")).unwrap();
        let mut got = Vec::new();
        let n = read_dir(&dir, &mut Vec::new(), |e| got.push(e)).unwrap();
        assert_eq!(n, 3);
        got.sort_by_key(|e| e.path.clone());
        assert!(got.iter().any(|e| e.kind == Kind::Dir));
        assert!(got.iter().any(|e| e.kind == Kind::Symlink));
        let file = got.iter().find(|e| e.kind == Kind::File).unwrap();
        assert_eq!(file.size_logical, 5);
        assert!(file.size_ondisk > 0);
        assert!(file.ino > 0);
        assert_eq!(file.nlink, 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn bulk_reports_clone_ids() {
        let dir = scratch("bulk-clone");
        fs::write(dir.join("orig"), vec![7u8; 1 << 20]).unwrap();
        assert!(std::process::Command::new("cp")
            .args([
                "-c",
                dir.join("orig").to_str().unwrap(),
                dir.join("clone").to_str().unwrap()
            ])
            .status()
            .unwrap()
            .success());
        let mut ids = Vec::new();
        read_dir(&dir, &mut Vec::new(), |e| {
            if e.kind == Kind::File {
                ids.push((e.clone_id, e.ino));
            }
        })
        .unwrap();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0].1, ids[1].1, "clone keeps distinct inodes");
        assert!(
            ids[0].0 != 0 && ids[0].0 == ids[1].0,
            "one clone group: {ids:?}"
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
