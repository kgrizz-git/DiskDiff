//! DiskDiff scan engine: C ABI over the Rust core.
//!
//! The app links this static library and drives it through `diskscan.h`.
//! Scans run on their own thread behind an opaque handle so the UI can
//! cancel and wait independently.

mod abi_types;
#[cfg(target_os = "macos")]
mod bulk;
pub mod db;
pub mod entry;
pub mod filters;
mod mounts;
pub mod rules;
pub mod scan;
mod schema;
mod store_abi;
mod util;
mod writer;

use std::ffi::{c_char, c_int, c_void, CStr, CString, OsStr};

use util::{cstr, home_dir, unix_now};

use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use db::{SealSummary, Store, StoreResult};

pub use abi_types::{DiskBatchCb, DiskEntry, DiskOptions, DiskStats};
pub use entry::{Entry, Kind};
pub use scan::{ScanOptions, ScanStats};
pub use store_abi::*;

#[derive(Clone, Copy)]
struct Cb {
    f: DiskBatchCb,
    user: *mut c_void,
}
// The callback and its user pointer are invoked by scan worker threads; the
// caller owns their lifetime until `diskscan_scan_wait` returns.
unsafe impl Send for Cb {}

enum DbMsg {
    Batch(Vec<Entry>),
    Finish {
        seal: bool,
        unreadable: i64,
        physical_ondisk: u64,
        mount_boundaries: u64,
        slow_dirs: i64,
        issues: Vec<(String, String)>,
    },
}

struct PersistConfig {
    db_path: PathBuf,
    container_id: String,
    floor_bytes: u64,
    full_keep: usize,
    tail_cap: usize,
}

struct Batch {
    cb: Cb,
    cancel: Arc<AtomicBool>,
    paths: Vec<CString>,
    entries: Vec<DiskEntry>,
    rust_entries: Vec<Entry>,
    db_tx: Option<SyncSender<DbMsg>>,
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
        if self.db_tx.is_some() {
            self.rust_entries.push(e.clone());
        }
    }

    fn full(&self) -> bool {
        self.entries.len() >= Self::MAX
    }

    /// Remove the pending batch, if any, so the callback can run without
    /// holding the mutex.
    fn take(&mut self) -> Option<InFlight> {
        if self.entries.is_empty() {
            return None;
        }
        Some(InFlight {
            entries: std::mem::take(&mut self.entries),
            paths: std::mem::take(&mut self.paths),
            rust_entries: std::mem::take(&mut self.rust_entries),
        })
    }
}

struct InFlight {
    entries: Vec<DiskEntry>,
    // Owns the memory the entry path pointers point into.
    paths: Vec<CString>,
    rust_entries: Vec<Entry>,
}

/// Invoke the foreign callback (and hand the batch to the DB thread) with no
/// engine mutex held.
fn deliver(flight: InFlight, cb: Cb, db_tx: Option<SyncSender<DbMsg>>, cancel: &AtomicBool) {
    let InFlight {
        entries,
        paths,
        rust_entries,
    } = flight;
    let r = (cb.f)(entries.as_ptr(), entries.len(), cb.user);
    if let Some(tx) = db_tx {
        // Bounded channel: backpressure here is intended.
        let _ = tx.send(DbMsg::Batch(rust_entries));
    }
    // The callback is done; its path pointers can go now.
    drop(paths);
    drop(entries);
    if r != 0 {
        cancel.store(true, Ordering::Relaxed);
    }
}

type DbOutcome = StoreResult<(Option<SealSummary>, i64)>;
type DbJoin = JoinHandle<DbOutcome>;

#[derive(Default, Clone, Copy)]
struct PersistOutcome {
    persisted: i64,
    snapshot_id: u64,
}

pub struct ScanHandle {
    cancel: Arc<AtomicBool>,
    skip: Arc<Mutex<std::collections::HashSet<PathBuf>>>,
    scan_join: Mutex<Option<JoinHandle<ScanStats>>>,
    db_join: Mutex<Option<DbJoin>>,
    persist: Mutex<PersistOutcome>,
}

/// Start a scan on its own thread. The callback streams batches until the
/// scan ends.
///
/// Returns 0 on success, -1 on a null/invalid argument (including a null
/// callback and empty db_path/container_id), -2 if root, db_path or
/// container_id is not valid UTF-8.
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
    let persist = if o.db_path.is_null() {
        None
    } else {
        let Ok(db_path) = CStr::from_ptr(o.db_path).to_str() else {
            return -2;
        };
        if db_path.is_empty() || o.container_id.is_null() {
            return -1;
        }
        let Ok(container_id) = CStr::from_ptr(o.container_id).to_str() else {
            return -2;
        };
        if container_id.is_empty() {
            return -1;
        }
        Some(PersistConfig {
            db_path: PathBuf::from(db_path),
            container_id: container_id.to_string(),
            floor_bytes: if o.floor_bytes == 0 {
                10 << 20
            } else {
                o.floor_bytes
            },
            full_keep: if o.full_keep == 0 {
                2
            } else {
                o.full_keep as usize
            },
            tail_cap: if o.tail_cap == 0 {
                3
            } else {
                o.tail_cap as usize
            },
        })
    };

    let (db_tx, db_join) = match persist {
        Some(cfg) => {
            let (tx, rx) = sync_channel::<DbMsg>(64);
            let join: DbJoin = std::thread::spawn(move || -> DbOutcome {
                let mut store = Store::open(&cfg.db_path)?;
                let now = unix_now();
                let run = store.begin_scan_run(&cfg.container_id, ENGINE_VERSION, "[]", now)?;
                let snap = match store.insert_snapshot(
                    run,
                    &cfg.container_id,
                    now,
                    false,
                    ENGINE_VERSION,
                    "[]",
                ) {
                    Ok(snap) => snap,
                    Err(e) => {
                        let _ = store.finish_scan_run(run, "failed", 0, unix_now());
                        return Err(e);
                    }
                };
                let outcome = (|| -> StoreResult<(Option<SealSummary>, i64)> {
                    let mut w =
                        store.start_snapshot_writer(snap, &cfg.container_id, cfg.floor_bytes);
                    let mut seal = false;
                    let mut unreadable = 0i64;
                    let mut physical = 0u64;
                    let mut finish_issues: Vec<(String, String)> = Vec::new();
                    let mut finish_mounts = 0u64;
                    let mut finish_slow = 0i64;
                    for msg in rx {
                        match msg {
                            DbMsg::Batch(v) => w.push_batch(&v)?,
                            DbMsg::Finish {
                                seal: s,
                                unreadable: u,
                                physical_ondisk,
                                mount_boundaries,
                                slow_dirs,
                                issues,
                            } => {
                                seal = s;
                                unreadable = u;
                                physical = physical_ondisk;
                                finish_mounts = mount_boundaries;
                                finish_slow = slow_dirs;
                                finish_issues = issues;
                                break;
                            }
                        }
                    }
                    if seal {
                        w.mark_complete();
                        w.set_physical_ondisk(physical);
                        let excludes = if finish_mounts > 0 {
                            format!("[\"mount-points-skipped:{finish_mounts}\"]")
                        } else {
                            "[]".to_string()
                        };
                        w.set_excludes(&excludes, run);
                        w.set_finalization(db::Finalization {
                            unreadable,
                            slow_dirs: finish_slow,
                            finished_at: unix_now(),
                            issues: finish_issues.clone(),
                        });
                        let summary = w.seal()?;
                        // The snapshot is sealed: nothing after this may
                        // discard it. Retention is best effort.
                        let _ = store.apply_retention(cfg.full_keep, cfg.tail_cap);
                        let _ = store.prune_partial_runs(20);
                        Ok((Some(summary), snap))
                    } else {
                        drop(w);
                        // Keep the run and its issues so the remediation UI
                        // can show why the scan was partial.
                        store.discard_snapshot_keep_run(snap)?;
                        store.record_issues(run, &finish_issues)?;
                        store.finish_scan_run(run, "partial", unreadable, unix_now())?;
                        let _ = store.prune_partial_runs(20);
                        Ok((None, 0))
                    }
                })();
                if outcome.is_err() {
                    // Never leave a half-written snapshot behind.
                    let _ = store.discard_snapshot(snap);
                    let _ = store.finish_scan_run(run, "failed", 0, unix_now());
                }
                outcome
            });
            (Some(tx), Some(join))
        }
        None => (None, None),
    };

    let cancel = Arc::new(AtomicBool::new(false));
    let skip = Arc::new(Mutex::new(std::collections::HashSet::new()));
    let batch = Arc::new(Mutex::new(Batch {
        cb: Cb { f: cb, user },
        cancel: Arc::clone(&cancel),
        paths: Vec::with_capacity(Batch::MAX),
        entries: Vec::with_capacity(Batch::MAX),
        rust_entries: Vec::with_capacity(Batch::MAX),
        db_tx,
    }));
    let scan_opts = ScanOptions {
        root: PathBuf::from(root),
        threads: o.threads.max(1) as usize,
        prune_mounts: o.prune_mounts != 0,
        slow_threshold_ms: 0,
    };
    let scan_cancel = Arc::clone(&cancel);
    let scan_skip = Arc::clone(&skip);
    let join = std::thread::spawn(move || {
        let batch_inner = Arc::clone(&batch);
        let mut stats = scan::scan_with_skip(&scan_opts, scan_cancel, scan_skip, move |e| {
            let (flight, cb, db_tx, cancel) = {
                let mut b = batch_inner.lock().unwrap_or_else(|p| p.into_inner());
                b.push(e);
                let flight = if b.full() { b.take() } else { None };
                (flight, b.cb, b.db_tx.clone(), Arc::clone(&b.cancel))
            };
            if let Some(flight) = flight {
                deliver(flight, cb, db_tx, &cancel);
            }
        });
        let (flight, cb, db_tx, cancel) = {
            let mut b = batch.lock().unwrap_or_else(|p| p.into_inner());
            (b.take(), b.cb, b.db_tx.take(), Arc::clone(&b.cancel))
        };
        if let Some(flight) = flight {
            deliver(flight, cb, db_tx.clone(), &cancel);
        }
        // The final callback may have requested cancellation; re-read the flag.
        if cancel.load(Ordering::Relaxed) {
            stats.cancelled = true;
            stats.complete = false;
        }
        if let Some(tx) = db_tx {
            let _ = tx.send(DbMsg::Finish {
                seal: stats.complete,
                unreadable: stats.unreadable as i64,
                physical_ondisk: stats.ondisk_deduped,
                mount_boundaries: stats.mount_boundaries,
                slow_dirs: stats.slow_dirs as i64,
                issues: stats.issues.clone(),
            });
        }
        stats
    });
    let handle = Box::new(ScanHandle {
        cancel,
        skip,
        scan_join: Mutex::new(Some(join)),
        db_join: Mutex::new(db_join),
        persist: Mutex::new(PersistOutcome::default()),
    });
    *out = Box::into_raw(handle);
    0
}

const ENGINE_VERSION: &str = "diskscan 0.1.0";

/// Ask the scan to skip a subtree (FR-006). Paths are compared as prefixes;
/// takes effect for directories not yet started. Returns 0, -1 on an invalid
/// or missing path, -2 if it is not a directory.
///
/// # Safety
/// `handle` must be valid; `path` must be a valid C string.
#[no_mangle]
pub unsafe extern "C" fn diskscan_scan_skip(handle: *mut ScanHandle, path: *const c_char) -> c_int {
    if handle.is_null() {
        return -1;
    }
    if path.is_null() {
        return -1;
    }
    let p = PathBuf::from(OsStr::from_bytes(CStr::from_ptr(path).to_bytes()));
    if !p.is_absolute() {
        return -1;
    }
    // Only directories can be skipped; a file request would appear to
    // succeed without any effect.
    // symlink_metadata: the walker never descends through a symlinked child.
    match std::fs::symlink_metadata(&p) {
        Ok(md) if md.is_dir() => {}
        Ok(_) => return -2,
        Err(_) => return -1,
    }
    (*handle)
        .skip
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(p);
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
    let scan = (*handle).scan_join.lock().unwrap().take();
    let Some(scan) = scan else {
        return -1;
    };
    let joined = scan.join();
    // Always join the DB thread, even if the scan thread panicked.
    let db = (*handle).db_join.lock().unwrap().take();
    if let Some(db) = db {
        let outcome = db.join();
        let mut out = (*handle).persist.lock().unwrap();
        match outcome {
            Ok(Ok((summary, snap))) => {
                out.persisted = if summary.is_some() { 1 } else { 0 };
                out.snapshot_id = if summary.is_some() { snap as u64 } else { 0 };
            }
            _ => out.persisted = -1,
        }
    }
    match joined {
        Ok(stats) => {
            let mut ds = DiskStats::from(stats);
            if let Ok(p) = (*handle).persist.lock() {
                ds.persisted = p.persisted;
                ds.snapshot_id = p.snapshot_id;
            }
            *out_stats = ds;
            0
        }
        Err(_) => -3,
    }
}

/// Release the handle. Joins the scan and DB threads if `diskscan_scan_wait` was not called.
///
/// # Safety
/// `handle` must be a pointer returned by `diskscan_scan_start`, freed exactly once.
#[no_mangle]
pub unsafe extern "C" fn diskscan_scan_free(handle: *mut ScanHandle) {
    if handle.is_null() {
        return;
    }
    let handle = Box::from_raw(handle);
    let scan = handle.scan_join.lock().unwrap().take();
    if let Some(j) = scan {
        let _ = j.join();
    }
    let db = handle.db_join.lock().unwrap().take();
    if let Some(j) = db {
        let _ = j.join();
    }
}

static VERSION_C: std::sync::OnceLock<CString> = std::sync::OnceLock::new();

#[no_mangle]
pub extern "C" fn diskscan_version() -> *const c_char {
    VERSION_C
        .get_or_init(|| CString::new(ENGINE_VERSION).expect("no NUL in version"))
        .as_ptr()
}

/// Lexical protection check (no filesystem access): 1 if the path is in a
/// protected class by name/path shape (FR-039/FR-040/FR-043), else 0. Cheap
/// enough for every streamed entry. The action path must use
/// `diskscan_trash_denylisted`, which also resolves the real path.
///
/// # Safety
/// `path` must be a valid C string.
#[no_mangle]
pub unsafe extern "C" fn diskscan_trash_denylisted_lexical(
    path: *const c_char,
    kind: c_int,
) -> c_int {
    if path.is_null() {
        return 1;
    }
    // Classification only: raw bytes are shown lossily, never trusted.
    let display = String::from_utf8_lossy(CStr::from_ptr(path).to_bytes());
    let home = home_dir();
    let k = if kind == 1 { Kind::Dir } else { Kind::File };
    c_int::from(rules::trash_path_denylisted(&display, k, home))
}

/// Junk classification for one path (FR-008/FR-031): 0 = none,
/// 1 = metadata junk, 2 = likely junk. `kind` is the DiskEntry kind.
///
/// # Safety
/// `path` must be a valid C string.
#[no_mangle]
pub unsafe extern "C" fn diskscan_junk_class(path: *const c_char, kind: c_int) -> c_int {
    if path.is_null() {
        return 0;
    }
    // Raw bytes: a non-UTF-8 name must still classify by its ASCII ancestors.
    let display = String::from_utf8_lossy(CStr::from_ptr(path).to_bytes());
    let k = if kind == 1 { Kind::Dir } else { Kind::File };
    match rules::junk_class(&display, k) {
        rules::JunkClass::Metadata => 1,
        rules::JunkClass::LikelyJunk => 2,
        rules::JunkClass::None => 0,
    }
}

/// 1 if the item is never trashable or delete-suggestible (FR-039/FR-040/
/// FR-043: VM/disk images, media libraries, in-flight files, sealed system
/// paths, other users' homes), else 0. Conservative: 1 on bad input. Uses
/// the cached current-user home directory.
///
/// # Safety
/// `path` must be a valid C string.
#[no_mangle]
pub unsafe extern "C" fn diskscan_trash_denylisted(path: *const c_char, kind: c_int) -> c_int {
    if path.is_null() {
        return 1;
    }
    // Raw bytes: filesystem paths are not always UTF-8.
    let raw = CStr::from_ptr(path).to_bytes();
    let p = PathBuf::from(OsStr::from_bytes(raw));
    let home = home_dir();
    let _ = kind;
    // Resolve symlinks and relative components first; refuse if that fails.
    let Ok(real) = std::fs::canonicalize(&p) else {
        return 1;
    };
    let Ok(md) = std::fs::symlink_metadata(&real) else {
        return 1;
    };
    // Current kind, not the one remembered at scan time.
    let k = if md.is_dir() { Kind::Dir } else { Kind::File };
    let original = String::from_utf8_lossy(raw);
    let resolved = real.to_string_lossy();
    // Both the original path (bundle internals, even when a symlink resolves
    // outside) and the resolved target must be allowed.
    let blocked = rules::trash_path_denylisted(&original, k, home)
        || rules::trash_path_denylisted(&resolved, k, home);
    c_int::from(blocked)
}

#[cfg(test)]
#[path = "abi_tests.rs"]
mod tests;
