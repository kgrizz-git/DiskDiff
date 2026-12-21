//! DiskDiff scan engine: C ABI over the Rust core.
//!
//! The app links this static library and drives it through `diskscan.h`.
//! Scans run on their own thread behind an opaque handle so the UI can
//! cancel and wait independently.

#[cfg(target_os = "macos")]
mod bulk;
pub mod db;
pub mod entry;
mod mounts;
pub mod rules;
pub mod scan;
mod schema;

use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

use db::{SealSummary, Store, StoreResult};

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

/// Aggregate scan statistics. Live counters are raw progress (they include
/// metadata files such as AppleDouble); a sealed snapshot's `entry_count` is
/// the content count, which excludes AppleDouble (FR-008).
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
    /// 1 = snapshot sealed, 0 = not persisted/discarded, -1 = store error.
    pub persisted: i64,
    pub snapshot_id: u64,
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
            persisted: 0,
            snapshot_id: 0,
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
    /// Optional SQLite database path (NULL = no persistence).
    pub db_path: *const c_char,
    /// Container id for the stored snapshot (required with `db_path`).
    pub container_id: *const c_char,
    /// Sub-floor threshold (0 = 10 MiB).
    pub floor_bytes: u64,
    /// Full snapshots retained (0 = 2).
    pub full_keep: c_uint,
    /// Rollup-only tail snapshots retained (0 = 3).
    pub tail_cap: c_uint,
}

impl Default for DiskOptions {
    fn default() -> Self {
        DiskOptions {
            root: std::ptr::null(),
            threads: 1,
            prune_mounts: 1,
            db_path: std::ptr::null(),
            container_id: std::ptr::null(),
            floor_bytes: 0,
            full_keep: 0,
            tail_cap: 0,
        }
    }
}

// Layout parity with diskscan.h (64-bit targets); the header carries matching
// _Static_asserts.
const _: () = {
    assert!(std::mem::size_of::<DiskEntry>() == 80);
    assert!(std::mem::size_of::<DiskStats>() == 136);
    assert!(std::mem::size_of::<DiskOptions>() == 48);
    assert!(std::mem::offset_of!(DiskEntry, dev) == 16);
    assert!(std::mem::offset_of!(DiskEntry, birth_unix_ns) == 64);
    assert!(std::mem::offset_of!(DiskStats, cancelled) == 88);
    assert!(std::mem::offset_of!(DiskStats, duration_ms) == 96);
    assert!(std::mem::offset_of!(DiskStats, persisted) == 120);
    assert!(std::mem::offset_of!(DiskStats, snapshot_id) == 128);
};

/// Streamed batch callback. It may be invoked from any scan worker thread
/// (calls are serialized). Return 0 to continue, non-zero to cancel.
/// Do NOT call `diskscan_scan_wait` or `diskscan_scan_free` from inside it.
pub type DiskBatchCb =
    extern "C" fn(entries: *const DiskEntry, n: usize, user: *mut c_void) -> c_int;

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
                    for msg in rx {
                        match msg {
                            DbMsg::Batch(v) => w.push_batch(&v)?,
                            DbMsg::Finish {
                                seal: s,
                                unreadable: u,
                                physical_ondisk,
                                issues,
                            } => {
                                seal = s;
                                unreadable = u;
                                physical = physical_ondisk;
                                finish_issues = issues;
                                break;
                            }
                        }
                    }
                    if seal {
                        w.mark_complete();
                        w.set_physical_ondisk(physical);
                        let summary = w.seal()?;
                        // Retention failure does not invalidate the sealed snapshot.
                        let _ = store.apply_retention(cfg.full_keep, cfg.tail_cap);
                        let _ = store.prune_partial_runs(20);
                        store.record_issues(run, &finish_issues)?;
                        store.finish_scan_run(run, "complete", unreadable, unix_now())?;
                        Ok((Some(summary), snap))
                    } else {
                        drop(w);
                        // Keep the run and its issues so the remediation UI
                        // can show why the scan was partial.
                        store.discard_snapshot_keep_run(snap)?;
                        store.record_issues(run, &finish_issues)?;
                        store.finish_scan_run(run, "partial", unreadable, unix_now())?;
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
    };
    let scan_cancel = Arc::clone(&cancel);
    let join = std::thread::spawn(move || {
        let batch_inner = Arc::clone(&batch);
        let mut stats = scan::scan(&scan_opts, scan_cancel, move |e| {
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
                issues: stats.issues.clone(),
            });
        }
        stats
    });
    let handle = Box::new(ScanHandle {
        cancel,
        scan_join: Mutex::new(Some(join)),
        db_join: Mutex::new(db_join),
        persist: Mutex::new(PersistOutcome::default()),
    });
    *out = Box::into_raw(handle);
    0
}

const ENGINE_VERSION: &str = "diskscan 0.1.0";

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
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
    let Some(path) = cstr(path) else {
        return 1;
    };
    let home = home_dir();
    let k = if kind == 1 { Kind::Dir } else { Kind::File };
    c_int::from(rules::trash_path_denylisted(path, k, home))
}

/// Junk classification for one path (FR-008/FR-031): 0 = none,
/// 1 = metadata junk, 2 = likely junk. `kind` is the DiskEntry kind.
///
/// # Safety
/// `path` must be a valid C string.
#[no_mangle]
pub unsafe extern "C" fn diskscan_junk_class(path: *const c_char, kind: c_int) -> c_int {
    let Some(path) = cstr(path) else {
        return 0;
    };
    let k = if kind == 1 { Kind::Dir } else { Kind::File };
    match rules::junk_class(path, k) {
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
    let Some(path) = cstr(path) else {
        return 1;
    };
    let home = home_dir();
    let k = if kind == 1 { Kind::Dir } else { Kind::File };
    // Resolve symlinks and relative components first; refuse if that fails.
    let Ok(real) = std::fs::canonicalize(path) else {
        return 1;
    };
    let real = real.to_string_lossy();
    // Full-path layer (FR-043) plus the name-based classes (FR-039/040).
    c_int::from(rules::trash_path_denylisted(&real, k, home))
}

/// Opaque handle to the local store for app-side actions (audit log,
/// baseline acknowledgement, latest snapshot lookup).
pub struct StoreHandle {
    store: Mutex<Store>,
}

/// The current user's home directory, resolved once and cached.
/// `$HOME` is not trustworthy in every process context, so ask the system
/// with the reentrant `getpwuid_r`.
fn home_dir() -> &'static str {
    static HOME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    HOME.get_or_init(|| {
        unsafe {
            let mut pwd: libc::passwd = std::mem::zeroed();
            let mut buf = [0u8; 4096];
            let mut result: *mut libc::passwd = std::ptr::null_mut();
            let rc = libc::getpwuid_r(
                libc::getuid(),
                &mut pwd,
                buf.as_mut_ptr() as *mut libc::c_char,
                buf.len(),
                &mut result,
            );
            if rc == 0 && !result.is_null() && !pwd.pw_dir.is_null() {
                if let Ok(s) = CStr::from_ptr(pwd.pw_dir).to_str() {
                    return s.to_string();
                }
            }
        }
        std::env::var("HOME").unwrap_or_default()
    })
}

unsafe fn cstr<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        None
    } else {
        CStr::from_ptr(p).to_str().ok()
    }
}

/// Open (or create) the local database. Returns 0, -1 bad args, -2 non-UTF-8
/// path, -3 store error.
///
/// # Safety
/// `db_path` must be a valid C string; `out` must be writable.
#[no_mangle]
pub unsafe extern "C" fn diskscan_store_open(
    db_path: *const c_char,
    out: *mut *mut StoreHandle,
) -> c_int {
    if db_path.is_null() || out.is_null() {
        return -1;
    }
    let Some(path) = cstr(db_path) else {
        return -2;
    };
    if path.is_empty() {
        return -1;
    }
    match Store::open(std::path::Path::new(path)) {
        Ok(store) => {
            *out = Box::into_raw(Box::new(StoreHandle {
                store: Mutex::new(store),
            }));
            0
        }
        Err(_) => -3,
    }
}

/// Release a store handle.
///
/// # Safety
/// `handle` must come from `diskscan_store_open` and be freed once.
#[no_mangle]
pub unsafe extern "C" fn diskscan_store_close(handle: *mut StoreHandle) {
    if !handle.is_null() {
        drop(Box::from_raw(handle));
    }
}

/// Append a Trash action to the audit log. Returns 0, -1 bad args, -3 error.
///
/// # Safety
/// `handle` must be valid; string pointers must be valid C strings.
#[no_mangle]
pub unsafe extern "C" fn diskscan_log_trash(
    handle: *mut StoreHandle,
    path: *const c_char,
    trash_path: *const c_char,
    bytes: u64,
    rule: *const c_char,
    restore_status: *const c_char,
) -> c_int {
    if handle.is_null() || bytes > i64::MAX as u64 {
        return -1;
    }
    let (Some(path), Some(trash_path), Some(rule), Some(restore_status)) = (
        cstr(path),
        cstr(trash_path),
        cstr(rule),
        cstr(restore_status),
    ) else {
        return -1;
    };
    match (*handle)
        .store
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .log_trash(
            unix_now(),
            path,
            trash_path,
            bytes as i64,
            rule,
            restore_status,
        ) {
        Ok(_) => 0,
        Err(_) => -3,
    }
}

/// Acknowledge a complete snapshot as a baseline. `notes` may be NULL.
/// Returns 0, -1 bad args, -2 non-UTF-8 notes, -3 store error, -4 incomplete
/// snapshot, -5 not found.
///
/// # Safety
/// `handle` must be valid; `notes` may be NULL.
#[no_mangle]
pub unsafe extern "C" fn diskscan_acknowledge_baseline(
    handle: *mut StoreHandle,
    snapshot_id: i64,
    notes: *const c_char,
) -> c_int {
    if handle.is_null() {
        return -1;
    }
    let notes = if notes.is_null() {
        ""
    } else {
        match cstr(notes) {
            Some(n) => n,
            None => return -2,
        }
    };
    let mut store = (*handle).store.lock().unwrap_or_else(|p| p.into_inner());
    match store.acknowledge_baseline(snapshot_id, unix_now(), notes) {
        Ok(_) => 0,
        Err(db::StoreError::IncompleteSnapshot(_)) => -4,
        Err(db::StoreError::SnapshotNotFound(_)) => -5,
        Err(_) => -3,
    }
}

/// Copy the newest run's scan issues into `buf` as NUL-terminated
/// "path<TAB>detail" lines (only complete lines that fit). Returns the number
/// of lines written, or -1.
///
/// # Safety
/// `handle` must be valid; `buf` must be writable for `cap` bytes.
#[no_mangle]
pub unsafe extern "C" fn diskscan_recent_issues(
    handle: *mut StoreHandle,
    buf: *mut c_char,
    cap: usize,
) -> c_int {
    if handle.is_null() || buf.is_null() || cap == 0 {
        return -1;
    }
    let store = (*handle).store.lock().unwrap_or_else(|p| p.into_inner());
    let issues = match store.recent_issues(50) {
        Ok(v) => v,
        Err(_) => return -1,
    };
    // Only complete lines are written; the return value is the number of
    // lines that fit. Tabs/newlines in names are escaped so the format holds.
    let mut text = String::new();
    let mut written = 0i32;
    for (path, detail) in &issues {
        let line = format!(
            "{}\t{}\n",
            path.replace('\t', "\\t").replace('\n', "\\n"),
            detail.replace('\t', "\\t").replace('\n', "\\n")
        );
        if text.len() + line.len() >= cap {
            break;
        }
        text.push_str(&line);
        written += 1;
    }
    let bytes = text.as_bytes();
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf as *mut u8, bytes.len());
    *buf.add(bytes.len()) = 0;
    written
}

/// Newest complete snapshot id. Returns 0 on success, -1 bad args, -3 error,
/// -6 none.
///
/// # Safety
/// `handle` must be valid; `out_id` must be writable.
#[no_mangle]
pub unsafe extern "C" fn diskscan_latest_snapshot(
    handle: *mut StoreHandle,
    out_id: *mut i64,
) -> c_int {
    if handle.is_null() || out_id.is_null() {
        return -1;
    }
    let store = (*handle).store.lock().unwrap_or_else(|p| p.into_inner());
    match store.latest_snapshot_id() {
        Ok(Some(id)) => {
            *out_id = id;
            0
        }
        Ok(None) => -6,
        Err(_) => -3,
    }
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
            unsafe { diskscan_recent_issues(std::ptr::null_mut(), std::ptr::null_mut(), 0) },
            -1
        );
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
            ..DiskOptions::default()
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
            ..DiskOptions::default()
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
            ..DiskOptions::default()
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
