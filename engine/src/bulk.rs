//! Bulk directory metadata via `getattrlistbulk(2)` (FR-004).
//!
//! One syscall returns many entries with their metadata: name, device,
//! object type, mount status, birth/mod/change times, flags (dataless),
//! inode, logical and allocated sizes, link count and APFS clone-ID/refcount.
//! This is the fast primitive the P0 spikes measured (~2M entries/s on exFAT
//! vs 1,261/s for `readdir`+`stat`).
//!
//! The record layout follows `sys/attr.h`: a uint32 length, the returned
//! attribute set, then the requested attributes in ascending bit order within
//! each group (common, directory, file, fork), every value 4-byte aligned.

use std::ffi::{CStr, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use crate::entry::{path_bytes, Entry, Kind, SF_DATALESS, UF_COMPRESSED};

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
const ATTR_DIR_MOUNTSTATUS: u32 = 0x0000_0004;
const ATTR_FILE_LINKCOUNT: u32 = 0x0000_0001;
const ATTR_FILE_DATALENGTH: u32 = 0x0000_0200;
const ATTR_FILE_DATAALLOCSIZE: u32 = 0x0000_0400;
const ATTR_CMNEXT_CLONEID: u32 = 0x0000_0100;
const ATTR_CMNEXT_CLONE_REFCNT: u32 = 0x0000_1000;
const FSOPT_ATTR_CMN_EXTENDED: u64 = 0x0000_0020;

const DIR_MNTSTATUS_MNTPOINT: u32 = 0x0000_0001;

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
        dirattr: ATTR_DIR_MOUNTSTATUS,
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

    fn align(&mut self) {
        self.off = (self.off + 3) & !3;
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

    let mut name: Vec<u8> = Vec::new();
    if ret.commonattr & ATTR_CMN_NAME != 0 {
        r.align();
        let name_off = r.off;
        let ar: AttrRef = r.take()?;
        let start = (name_off as isize + ar.dataoffset as isize) as usize;
        if start >= rec.len() {
            return None;
        }
        let bytes = CStr::from_bytes_until_nul(&rec[start..]).ok()?.to_bytes();
        name = bytes.to_vec();
    }
    if name.is_empty() {
        return None; // a nameless entry would duplicate its parent path
    }

    let mut dev = 0u64;
    if ret.commonattr & ATTR_CMN_DEVID != 0 {
        r.align();
        dev = r.take::<u32>()? as u64;
    }
    let mut objtype = 0u32;
    if ret.commonattr & ATTR_CMN_OBJTYPE != 0 {
        r.align();
        objtype = r.take()?;
    }
    let mut birth = 0u64;
    if ret.commonattr & ATTR_CMN_CRTIME != 0 {
        r.align();
        let sec: i64 = r.take()?;
        let nsec: i64 = r.take()?;
        birth = ns(sec, nsec);
    }
    let mut mtime = 0u64;
    if ret.commonattr & ATTR_CMN_MODTIME != 0 {
        r.align();
        let sec: i64 = r.take()?;
        let nsec: i64 = r.take()?;
        mtime = ns(sec, nsec);
    }
    let mut ctime = 0u64;
    if ret.commonattr & ATTR_CMN_CHGTIME != 0 {
        r.align();
        let sec: i64 = r.take()?;
        let nsec: i64 = r.take()?;
        ctime = ns(sec, nsec);
    }
    let mut flags = 0u32;
    if ret.commonattr & ATTR_CMN_FLAGS != 0 {
        r.align();
        flags = r.take()?;
    }
    let mut ino = 0u64;
    if ret.commonattr & ATTR_CMN_FILEID != 0 {
        r.align();
        ino = r.take()?;
    }
    let mut mount_status = 0u32;
    if ret.dirattr & ATTR_DIR_MOUNTSTATUS != 0 {
        r.align();
        mount_status = r.take()?;
    }
    let mut nlink = 1u64;
    if ret.fileattr & ATTR_FILE_LINKCOUNT != 0 {
        r.align();
        nlink = r.take::<u32>()? as u64;
    }
    let mut logical = 0u64;
    if ret.fileattr & ATTR_FILE_DATALENGTH != 0 {
        r.align();
        logical = r.take()?;
    }
    let mut ondisk = 0u64;
    if ret.fileattr & ATTR_FILE_DATAALLOCSIZE != 0 {
        r.align();
        ondisk = r.take()?;
    }
    let mut clone_id = 0u64;
    let mut clone_refcnt = 0u32;
    if ret.forkattr & ATTR_CMNEXT_CLONEID != 0 {
        r.align();
        clone_id = r.take()?;
    }
    if ret.forkattr & ATTR_CMNEXT_CLONE_REFCNT != 0 {
        r.align();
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
    let path = dir.join(OsStr::from_bytes(&name));
    let dataless = flags & SF_DATALESS != 0;
    let (logical, ondisk) = if kind == Kind::Dir {
        (0, 0) // descendant sums, never directory metadata (SPEC 3.1)
    } else {
        (logical, ondisk)
    };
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
        sparse: !dataless && flags & UF_COMPRESSED == 0 && logical > ondisk,
        mount_point: mount_status & DIR_MNTSTATUS_MNTPOINT != 0,
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BulkOutcome {
    pub entries: u64,
    /// The caller's stop predicate ended the read early (user skip).
    pub stopped: bool,
    /// Records that could not be parsed; the caller must treat the
    /// directory as incomplete if this is non-zero.
    pub malformed: u64,
}

/// Metadata of one path, never following a final symlink. Works when the
/// parent directory cannot be listed.
pub fn read_one(path: &Path) -> std::io::Result<Entry> {
    let c_path = std::ffi::CString::new(path_bytes(path))?;
    let mut al = attrlist();
    // Fixed attributes plus one name (at most 255 UTF-16 units) fit easily.
    let mut buf = [0u8; 2048];
    let rc = unsafe {
        libc::getattrlist(
            c_path.as_ptr(),
            (&mut al as *mut AttrList).cast(),
            buf.as_mut_ptr().cast(),
            buf.len(),
            FSOPT_ATTR_CMN_EXTENDED as u32 | libc::FSOPT_NOFOLLOW,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let len = u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    let parent = path.parent().unwrap_or(path);
    let mut entry = buf
        .get(..len)
        .and_then(|rec| parse_record(parent, rec))
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "bad record"))?;
    // The name of a hardlinked file may come back as another of its links.
    entry.path = path_bytes(path).to_vec();
    Ok(entry)
}

/// Fill in the clone ID that `lstat` cannot report, so a directory read
/// without bulk metadata still groups its clones.
pub fn add_clone_id(e: &mut Entry, path: &Path) {
    if e.kind != Kind::File {
        return;
    }
    if let Ok(one) = read_one(path) {
        if (one.dev, one.ino) == (e.dev, e.ino) {
            e.clone_id = one.clone_id;
        }
    }
}

/// Stream the entries of one directory through `f` using bulk metadata.
pub fn read_dir<F: FnMut(Entry)>(
    dir: &Path,
    buf: &mut Vec<u8>,
    cancel: &AtomicBool,
    stop: &dyn Fn() -> bool,
    no_follow: bool,
    mut f: F,
) -> Result<BulkOutcome, (BulkOutcome, std::io::Error)> {
    use std::sync::atomic::Ordering;
    // O_NOFOLLOW: a queued directory replaced by a symlink must not redirect
    // the enumeration. O_DIRECTORY: it must still be a directory.
    use std::os::unix::fs::OpenOptionsExt;
    let flags = if no_follow { libc::O_NOFOLLOW } else { 0 } | libc::O_DIRECTORY;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(dir)
        .map_err(|e| (BulkOutcome::default(), e))?;
    let fd = file.as_raw_fd();
    let mut al = attrlist();
    if buf.is_empty() {
        buf.resize(256 * 1024, 0);
    }
    let mut out = BulkOutcome::default();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(out);
        }
        if stop() {
            out.stopped = true;
            return Ok(out);
        }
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
            return Err((out, std::io::Error::last_os_error()));
        }
        if n == 0 {
            return Ok(out);
        }
        let mut off = 0usize;
        for _ in 0..n {
            if off + 4 > buf.len() {
                return Err((
                    out,
                    std::io::Error::new(std::io::ErrorKind::InvalidData, "truncated bulk record"),
                ));
            }
            let len = u32::from_ne_bytes(buf[off..off + 4].try_into().unwrap()) as usize;
            if len < 4 || off + len > buf.len() {
                return Err((
                    out,
                    std::io::Error::new(std::io::ErrorKind::InvalidData, "bad bulk record"),
                ));
            }
            match parse_record(dir, &buf[off..off + len]) {
                Some(e) => {
                    f(e);
                    out.entries += 1;
                }
                None => out.malformed += 1,
            }
            off += len;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::MetadataExt;

    fn scratch(name: &str) -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../tmp/engine-tests")
            .join(format!(
                "{name}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn collect(dir: &Path) -> (Vec<Entry>, BulkOutcome) {
        let mut got = Vec::new();
        let cancel = AtomicBool::new(false);
        let out = read_dir(dir, &mut Vec::new(), &cancel, &|| false, true, |e| {
            got.push(e)
        })
        .unwrap();
        (got, out)
    }

    #[test]
    fn one_path_reads_like_its_directory() {
        let dir = scratch("one");
        fs::write(dir.join("file"), vec![1u8; 70_000]).unwrap();
        fs::hard_link(dir.join("file"), dir.join("other-name")).unwrap();
        std::os::unix::fs::symlink("file", dir.join("link")).unwrap();
        fs::create_dir_all(dir.join("sub")).unwrap();
        let (got, _) = collect(&dir);
        assert_eq!(got.len(), 4);
        for e in &got {
            let one = read_one(Path::new(OsStr::from_bytes(&e.path))).unwrap();
            assert_eq!(format!("{one:?}"), format!("{e:?}"));
        }
        assert!(read_one(&dir.join("gone")).is_err());
    }

    #[test]
    fn bulk_fields_match_lstat() {
        let dir = scratch("bulk");
        fs::write(dir.join("a.txt"), b"hello").unwrap();
        fs::create_dir(dir.join("sub")).unwrap();
        std::os::unix::fs::symlink(dir.join("a.txt"), dir.join("link")).unwrap();
        let (got, out) = collect(&dir);
        assert_eq!(out.entries, 3);
        assert_eq!(out.malformed, 0);
        for e in &got {
            let md =
                fs::symlink_metadata(Path::new(std::str::from_utf8(&e.path).unwrap())).unwrap();
            assert_eq!(e.dev, md.dev(), "dev for {:?}", e.path);
            assert_eq!(e.ino, md.ino(), "ino for {:?}", e.path);
            let mtime = md.mtime() as u64 * 1_000_000_000 + md.mtime_nsec() as u64;
            let ctime = md.ctime() as u64 * 1_000_000_000 + md.ctime_nsec() as u64;
            assert_eq!(e.mtime_ns, mtime, "mtime for {:?}", e.path);
            assert_eq!(e.ctime_ns, ctime, "ctime for {:?}", e.path);
            let born = md
                .created()
                .unwrap()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap();
            assert_eq!(
                e.birth_ns,
                born.as_nanos() as u64,
                "birthtime for {:?}",
                e.path
            );
            if e.kind != Kind::Dir {
                // Directory sizes come from descendants (SPEC 3.1).
                assert_eq!(e.size_logical, md.size(), "size for {:?}", e.path);
            }
            if e.kind == Kind::File {
                // ATTR_FILE_LINKCOUNT is a file attribute (dir link counts are
                // not part of the bulk record).
                assert_eq!(e.nlink, md.nlink(), "nlink for {:?}", e.path);
                assert_eq!(e.size_ondisk, md.blocks() * 512, "alloc for {:?}", e.path);
                assert_eq!(e.clone_id, 0, "unshared file has no clone id");
            }
        }
        let sub = got.iter().find(|e| e.kind == Kind::Dir).unwrap();
        assert_eq!(sub.clone_id, 0, "directory forkattr alignment");
        assert!(!sub.mount_point);
        assert!(got.iter().any(|e| e.kind == Kind::Symlink));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn bulk_preserves_non_utf8_names() {
        use std::os::unix::ffi::OsStrExt;
        let dir = scratch("bulk-nonutf8");
        let name = OsStr::from_bytes(b"bad\xffname.txt");
        if fs::write(dir.join(name), b"x").is_err() {
            // APFS rejects non-UTF-8 names (EILSEQ); exFAT allows them.
            fs::remove_dir_all(&dir).unwrap();
            return;
        }
        let (got, _) = collect(&dir);
        assert_eq!(got.len(), 1);
        assert!(
            got[0].path.ends_with(b"bad\xffname.txt"),
            "{:?}",
            got[0].path
        );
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
        let (got, _) = collect(&dir);
        let files: Vec<_> = got.iter().filter(|e| e.kind == Kind::File).collect();
        let ids: Vec<(u64, u64)> = files.iter().map(|e| (e.clone_id, e.ino)).collect();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0].1, ids[1].1, "clone keeps distinct inodes");
        assert!(
            ids[0].0 != 0 && ids[0].0 == ids[1].0,
            "one clone group: {ids:?}"
        );
        for file in &files {
            let path = Path::new(OsStr::from_bytes(&file.path));
            let mut e = Entry::from_metadata(path, &fs::symlink_metadata(path).unwrap());
            assert_eq!(e.clone_id, 0);
            add_clone_id(&mut e, path);
            assert_eq!(e.clone_id, file.clone_id, "lstat entry joins its group");
        }
        // Fresh `cp -c` clones that still share a clone ID also share
        // DATAALLOCSIZE on this APFS volume (measured 2026-12-23).
        assert_eq!(
            files[0].size_ondisk,
            files[1].size_ondisk,
            "shared clone allocation: {:?}",
            files
                .iter()
                .map(|e| (e.clone_id, e.size_ondisk))
                .collect::<Vec<_>>()
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn bulk_cancels_within_a_directory() {
        let dir = scratch("bulk-cancel");
        for i in 0..1000 {
            fs::write(dir.join(format!("f{i}")), b"x").unwrap();
        }
        let cancel = AtomicBool::new(true);
        let mut count = 0;
        let out = read_dir(&dir, &mut Vec::new(), &cancel, &|| false, true, |_| {
            count += 1
        })
        .unwrap();
        assert_eq!(count, 0);
        assert_eq!(out.entries, 0);
        fs::remove_dir_all(&dir).unwrap();
    }
}
