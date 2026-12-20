//! DiskDiff scan engine: C ABI over the Rust core.
//!
//! The app links this static library and drives it through `diskscan.h`.
//! Scans run on their own thread behind an opaque handle so the UI can
//! cancel and wait independently.

pub mod db;
pub mod entry;
mod mounts;
pub mod scan;
mod schema;

use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

pub use entry::{Entry, Kind};
pub use scan::{ScanOptions, ScanStats};

/// One streamed entry. `path` is valid only during the callback.
#[repr(C)]
pub struct DiskEntry {
    pub path: *const c_char,
    pub path_len: u32,
    pub kind: u8,
    pub dev: u64,
    pub ino: u64,
    pub clone_id: u64,
    pub nlink: u64,
    pub size_logical: u64,
    pub size_ondisk: u64,
    pub birth_unix_ns: u64,
    pub mtime_unix_ns: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DiskStats {
    pub entries: u64,
    pub files: u64,
    pub dirs: u64,
    pub symlinks: u64,
    pub other: u64,
    pub logical_bytes: u64,
    pub ondisk_bytes: u64,
    pub ondisk_deduped: u64,
    pub hardlinks_deduped: u64,
    pub unreadable: u64,
    pub mount_boundaries: u64,
    pub cancelled: c_int,
    pub complete: c_int,
    pub duration_ms: u64,
    pub first_batch_ms: u64,
    pub entries_100k_ms: u64,
}

impl From<ScanStats> for DiskStats {
    fn from(s: ScanStats) -> Self {
        DiskStats {
            entries: s.entries,
            files: s.files,
            dirs: s.dirs,
            symlinks: s.symlinks,
            other: s.other,
            logical_bytes: s.logical_bytes,
            ondisk_bytes: s.ondisk_bytes,
            ondisk_deduped: s.ondisk_deduped,
            hardlinks_deduped: s.hardlinks_deduped,
            unreadable: s.unreadable,
            mount_boundaries: s.mount_boundaries,
            cancelled: s.cancelled as c_int,
            complete: s.complete as c_int,
            duration_ms: s.duration_ms,
            first_batch_ms: s.first_batch_ms,
            entries_100k_ms: s.entries_100k_ms,
        }
    }
}

#[repr(C)]
pub struct DiskOptions {
    /// NUL-terminated UTF-8 root path.
    pub root: *const c_char,
    pub threads: c_uint,
    /// Non-zero: do not descend into mount points (other filesystems).
    /// APFS firmlinks are still traversed.
    pub prune_mounts: c_int,
}

// Layout parity with diskscan.h (64-bit targets); the header carries matching
// _Static_asserts.
const _: () = {
    assert!(std::mem::size_of::<DiskEntry>() == 80);
    assert!(std::mem::size_of::<DiskStats>() == 120);
    assert!(std::mem::size_of::<DiskOptions>() == 16);
};

/// Streamed batch callback. It may be invoked from any scan worker thread
/// (calls are serialized). Return 0 to continue, non-zero to cancel.
/// Do NOT call `diskscan_scan_wait` or `diskscan_scan_free` from inside it.
pub type DiskBatchCb =
    extern "C" fn(entries: *const DiskEntry, n: usize, user: *mut c_void) -> c_int;

struct Cb {
    f: DiskBatchCb,
    user: *mut c_void,
}
// The callback and its user pointer are invoked by scan worker threads; the
// caller owns their lifetime until `diskscan_scan_wait` returns.
unsafe impl Send for Cb {}

struct Batch {
    cb: Cb,
    cancel: Arc<AtomicBool>,
    paths: Vec<CString>,
    entries: Vec<DiskEntry>,
}
// DiskEntry holds raw path pointers, but they point into `paths` and are only
// used on the callback thread; the batch itself moves under a mutex.
unsafe impl Send for Batch {}

impl Batch {
    const MAX: usize = 512;
    fn push(&mut self, e: &Entry) {
        let Ok(path) = CString::new(e.path.clone()) else {
            return; // interior NUL cannot come from the OS
        };
        self.entries.push(DiskEntry {
            path: path.as_ptr(),
            path_len: path.as_bytes().len() as u32,
            kind: e.kind as u8,
            dev: e.dev,
            ino: e.ino,
            clone_id: e.clone_id,
            nlink: e.nlink,
            size_logical: e.size_logical,
            size_ondisk: e.size_ondisk,
            birth_unix_ns: e.birth_ns,
            mtime_unix_ns: e.mtime_ns,
        });
        self.paths.push(path);
        if self.entries.len() >= Self::MAX {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if self.entries.is_empty() {
            return;
        }
        let r = (self.cb.f)(self.entries.as_ptr(), self.entries.len(), self.cb.user);
        self.entries.clear();
        self.paths.clear();
        if r != 0 {
            self.cancel.store(true, Ordering::Relaxed);
        }
    }
}

pub struct ScanHandle {
    cancel: Arc<AtomicBool>,
    join: Mutex<Option<JoinHandle<ScanStats>>>,
}

/// Start a scan on its own thread. The callback streams batches until the
/// scan ends.
///
/// Returns 0 on success, -1 on a null/invalid argument (including a null
/// callback), -2 if the root is not valid UTF-8.
///
/// # Safety
/// `opts` must point to a valid `DiskOptions` whose `root` outlives the call;
/// `out` must be a valid pointer to receive the handle.
#[no_mangle]
pub unsafe extern "C" fn diskscan_scan_start(
    opts: *const DiskOptions,
    cb: Option<DiskBatchCb>,
    user: *mut c_void,
    out: *mut *mut ScanHandle,
) -> c_int {
    if opts.is_null() || out.is_null() {
        return -1;
    }
    let Some(cb) = cb else {
        return -1;
    };
    let o = &*opts;
    if o.root.is_null() {
        return -1;
    }
    let Ok(root) = CStr::from_ptr(o.root).to_str() else {
        return -2;
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let batch = Arc::new(Mutex::new(Batch {
        cb: Cb { f: cb, user },
        cancel: Arc::clone(&cancel),
        paths: Vec::with_capacity(Batch::MAX),
        entries: Vec::with_capacity(Batch::MAX),
    }));
    let scan_opts = ScanOptions {
        root: PathBuf::from(root),
        threads: o.threads.max(1) as usize,
        prune_mounts: o.prune_mounts != 0,
    };
    let scan_cancel = Arc::clone(&cancel);
    let join = std::thread::spawn(move || {
        let batch_inner = Arc::clone(&batch);
        let stats = scan::scan(&scan_opts, scan_cancel, move |e| {
            batch_inner.lock().unwrap().push(e);
        });
        batch.lock().unwrap().flush();
        stats
    });
    let handle = Box::new(ScanHandle {
        cancel,
        join: Mutex::new(Some(join)),
    });
    *out = Box::into_raw(handle);
    0
}

/// Request cancellation. Safe to call from another thread while a scan runs.
/// Returns 0, or -1 for a null handle.
///
/// # Safety
/// `handle` must be a pointer returned by `diskscan_scan_start` and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn diskscan_scan_cancel(handle: *mut ScanHandle) -> c_int {
    if handle.is_null() {
        return -1;
    }
    (*handle).cancel.store(true, Ordering::Relaxed);
    0
}

/// Block until the scan finishes and copy its statistics to `out_stats`.
/// Returns 0, -1 for a null handle/double wait, -3 if the scan thread panicked.
///
/// # Safety
/// `handle` as for `diskscan_scan_cancel`; `out_stats` must be writable.
#[no_mangle]
pub unsafe extern "C" fn diskscan_scan_wait(
    handle: *mut ScanHandle,
    out_stats: *mut DiskStats,
) -> c_int {
    if handle.is_null() || out_stats.is_null() {
        return -1;
    }
    let join = (*handle).join.lock().unwrap().take();
    let Some(join) = join else {
        return -1;
    };
    match join.join() {
        Ok(stats) => {
            *out_stats = DiskStats::from(stats);
            0
        }
        Err(_) => -3,
    }
}

/// Release the handle. Joins the scan thread if `diskscan_scan_wait` was not called.
///
/// # Safety
/// `handle` must be a pointer returned by `diskscan_scan_start`, freed exactly once.
#[no_mangle]
pub unsafe extern "C" fn diskscan_scan_free(handle: *mut ScanHandle) {
    if handle.is_null() {
        return;
    }
    let handle = Box::from_raw(handle);
    let join = handle.join.lock().unwrap().take();
    if let Some(j) = join {
        let _ = j.join();
    }
}

#[no_mangle]
pub extern "C" fn diskscan_version() -> *const c_char {
    c"diskscan 0.1.0".as_ptr()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn bad_pointers_return_errors() {
        assert_eq!(
            unsafe {
                diskscan_scan_start(
                    std::ptr::null(),
                    Some(dummy_cb),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            },
            -1
        );
        assert_eq!(unsafe { diskscan_scan_cancel(std::ptr::null_mut()) }, -1);
        assert_eq!(
            unsafe { diskscan_scan_wait(std::ptr::null_mut(), std::ptr::null_mut()) },
            -1
        );
        unsafe { diskscan_scan_free(std::ptr::null_mut()) };
    }

    extern "C" fn dummy_cb(_: *const DiskEntry, _: usize, _: *mut c_void) -> c_int {
        0
    }

    #[test]
    fn bad_roots_return_errors() {
        let mut out: *mut ScanHandle = std::ptr::null_mut();
        let opts = DiskOptions {
            root: std::ptr::null(),
            threads: 1,
            prune_mounts: 1,
        };
        assert_eq!(
            unsafe { diskscan_scan_start(&opts, Some(dummy_cb), std::ptr::null_mut(), &mut out) },
            -1
        );
        // Invalid UTF-8 root (0xff is not a NUL, so the C string is valid).
        let bad = CString::new(vec![0x66u8, 0xff]).unwrap();
        let opts = DiskOptions {
            root: bad.as_ptr(),
            threads: 1,
            prune_mounts: 1,
        };
        assert_eq!(
            unsafe { diskscan_scan_start(&opts, Some(dummy_cb), std::ptr::null_mut(), &mut out) },
            -2
        );
    }

    #[test]
    fn wait_twice_is_an_error() {
        let dir = std::env::temp_dir().join(format!("diskscan-wait-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let root = CString::new(dir.to_str().unwrap()).unwrap();
        let opts = DiskOptions {
            root: root.as_ptr(),
            threads: 1,
            prune_mounts: 1,
        };
        let mut handle: *mut ScanHandle = std::ptr::null_mut();
        assert_eq!(
            unsafe {
                diskscan_scan_start(&opts, Some(dummy_cb), std::ptr::null_mut(), &mut handle)
            },
            0
        );
        let mut stats = DiskStats::default();
        assert_eq!(unsafe { diskscan_scan_wait(handle, &mut stats) }, 0);
        assert_eq!(unsafe { diskscan_scan_wait(handle, &mut stats) }, -1);
        unsafe { diskscan_scan_free(handle) };
        let _ = std::fs::remove_dir_all(&dir);
    }
}
