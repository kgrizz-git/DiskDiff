//! DiskDiff scan engine: C ABI over the Rust core.
//!
//! The app links this static library and drives it through `diskscan.h`.
//! Scans run on their own thread behind an opaque handle so the UI can
//! cancel and wait independently.

mod abi_types;
mod batch;
#[cfg(target_os = "macos")]
mod bulk;
mod checkpoint_buf;
mod checkpoint_note;
mod checkpoint_scan;
pub mod db;
pub mod entry;
pub mod filters;
mod folder_totals;
mod folders_abi;
mod issues;
mod measure;
mod mounts;
mod persist;
mod persist_scan;
mod privacy;
mod query;
mod query_sort;
pub mod resume;
mod resume_restore;
mod resume_walk;
pub mod rules;
pub mod scan;
mod scan_drive;
mod scan_worker;
mod schema;
mod store_abi;
mod util;
mod volume_id;
mod writer;

use std::ffi::{c_char, c_int, c_void, CStr, CString, OsStr};

use batch::{deliver, Batch};
use util::{cstr, current_process_identity, home_dir};

use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use db::{SealSummary, StoreResult};

pub use abi_types::{
    DiskBatchCb, DiskEntry, DiskMeasure, DiskOptions, DiskQueryOptions, DiskStats,
};
pub use entry::{Entry, Kind};
pub use folder_totals::{FolderTotal, FolderTree};
pub use folders_abi::{diskscan_measure, diskscan_scan_folders, diskscan_scan_folders_visible};
pub use issues::ScanIssue;
pub use query::diskscan_query_entries;
pub use scan::{ScanOptions, ScanStats};
pub use store_abi::*;

#[derive(Clone, Copy)]
pub(crate) struct Cb {
    f: DiskBatchCb,
    user: *mut c_void,
}
// The callback and its user pointer are invoked by scan worker threads; the
// caller owns their lifetime until `diskscan_scan_wait` returns.
unsafe impl Send for Cb {}

pub(crate) enum DbMsg {
    Batch(Vec<Entry>),
    /// One visible entry, including directories, in scan-channel order.
    Visible(Entry),
    Note(crate::checkpoint_note::CheckpointNote),
    Folders(Vec<FolderTotal>),
    Root(FolderTotal),
    Finish {
        seal: bool,
        cancelled: bool,
        unreadable: i64,
        physical_ondisk: u64,
        mount_boundaries: u64,
        slow_dirs: i64,
        hidden_logical: i64,
        entries: i64,
        logical: i64,
        ondisk: i64,
        skipped: i64,
        issues: Vec<crate::issues::ScanIssue>,
    },
}

use persist::PersistConfig;

type DbOutcome = StoreResult<(Option<SealSummary>, i64)>;
type DbJoin = JoinHandle<DbOutcome>;

#[derive(Default, Clone, Copy)]
pub(crate) struct PersistOutcome {
    persisted: i64,
    snapshot_id: u64,
    run_id: i64,
}

pub struct ScanHandle {
    cancel: Arc<AtomicBool>,
    skip: Arc<Mutex<std::collections::HashSet<PathBuf>>>,
    scan_join: Mutex<Option<JoinHandle<ScanStats>>>,
    db_join: Mutex<Option<DbJoin>>,
    persist: Arc<Mutex<PersistOutcome>>,
    /// Folder totals, available once the scan thread has finished.
    folders: Arc<Mutex<Option<FolderTree>>>,
}

/// Start a scan on its own thread. The callback streams batches until the
/// scan ends.
///
/// Returns 0 on success, -1 on a null/invalid argument (including a null
/// callback and empty db_path/container_id), -2 if root, db_path or
/// container_id is not valid UTF-8, and -4 if a persist scan cannot record
/// the owner identity.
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
        if current_process_identity().is_none() {
            return -4;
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
            root: PathBuf::from(root),
            prune_mounts: o.prune_mounts != 0,
            checkpointed: crate::volume_id::root_identity(std::path::Path::new(root)).is_some(),
        })
    };

    let persist_floor = persist
        .as_ref()
        .map(|cfg| cfg.floor_bytes)
        .unwrap_or(10 << 20);
    let checkpointed = persist.as_ref().is_some_and(|cfg| cfg.checkpointed);
    let persist_slot = Arc::new(Mutex::new(PersistOutcome::default()));
    let (db_tx, db_join) = match persist {
        Some(cfg) => {
            let (tx, rx) = sync_channel::<DbMsg>(64);
            let persist_db = Arc::clone(&persist_slot);
            let join: DbJoin = std::thread::spawn(move || persist::run(cfg, rx, persist_db));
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
    let scan_floor = persist_floor;
    let scan_opts = ScanOptions {
        root: PathBuf::from(root),
        threads: o.threads.max(1) as usize,
        prune_mounts: o.prune_mounts != 0,
        slow_threshold_ms: 0,
    };
    let scan_cancel = Arc::clone(&cancel);
    let scan_skip = Arc::clone(&skip);
    let folders = Arc::new(Mutex::new(None));
    let folders_out = Arc::clone(&folders);
    let join = std::thread::spawn(move || {
        let batch_inner = Arc::clone(&batch);
        let emit = move |e: &Entry| {
            let (flight, cb, db_tx, cancel) = {
                let mut b = batch_inner.lock().unwrap_or_else(|p| p.into_inner());
                b.push(e);
                let flight = if b.full() { b.take() } else { None };
                (flight, b.cb, b.db_tx.clone(), Arc::clone(&b.cancel))
            };
            if let Some(flight) = flight {
                deliver(flight, cb, db_tx, &cancel);
            }
        };
        let persist_tx = batch
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .db_tx
            .clone();
        let (mut stats, tree) = if checkpointed {
            let entry_tx = persist_tx.clone();
            let note_tx = persist_tx.clone();
            let batch_inner = Arc::clone(&batch);
            let ui_cancel = Arc::clone(&scan_cancel);
            scan::scan_checkpointed(
                &scan_opts,
                scan_cancel,
                scan_skip,
                scan_floor,
                None,
                move |e: &Entry| {
                    if let Some(tx) = &entry_tx {
                        let _ = tx.send(DbMsg::Visible(e.clone()));
                    }
                    if ui_cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let (flight, cb, db_tx, cancel) = {
                        let mut b = batch_inner.lock().unwrap_or_else(|p| p.into_inner());
                        b.push(e);
                        let flight = if b.full() { b.take() } else { None };
                        (flight, b.cb, None, Arc::clone(&b.cancel))
                    };
                    if let Some(flight) = flight {
                        deliver(flight, cb, db_tx, &cancel);
                    }
                },
                move |note| {
                    if let Some(tx) = &note_tx {
                        let _ = tx.send(DbMsg::Note(note));
                    }
                },
            )
        } else {
            scan::scan_with_folders(&scan_opts, scan_cancel, scan_skip, emit)
        };
        let (flight, cb, db_tx, cancel) = {
            let mut b = batch.lock().unwrap_or_else(|p| p.into_inner());
            (b.take(), b.cb, b.db_tx.take(), Arc::clone(&b.cancel))
        };
        if let Some(flight) = flight {
            deliver(
                flight,
                cb,
                if checkpointed { None } else { db_tx.clone() },
                &cancel,
            );
        }
        // The final callback may have requested cancellation; re-read the flag.
        if cancel.load(Ordering::Relaxed) {
            stats.cancelled = true;
            stats.complete = false;
        }
        if let Some(tx) = db_tx {
            // Folder totals are stored at seal. A kept incomplete snapshot
            // restores them from the checkpoint instead.
            if stats.complete {
                folders_abi::store_folders(&tree, &tx);
            }
            let _ = tx.send(DbMsg::Finish {
                seal: stats.complete,
                cancelled: stats.cancelled,
                unreadable: stats.unreadable as i64,
                physical_ondisk: stats.ondisk_deduped,
                mount_boundaries: stats.mount_boundaries,
                slow_dirs: stats.slow_dirs as i64,
                hidden_logical: 0,
                entries: stats.entries as i64,
                logical: stats.logical_bytes as i64,
                ondisk: stats.ondisk_deduped as i64,
                skipped: stats.skipped_dirs as i64,
                issues: stats.issues.clone(),
            });
        }
        *folders_out.lock().unwrap_or_else(|p| p.into_inner()) = Some(tree);
        stats
    });
    let handle = Box::new(ScanHandle {
        cancel,
        skip,
        scan_join: Mutex::new(Some(join)),
        db_join: Mutex::new(db_join),
        persist: persist_slot,
        folders,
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
    let scan = (*handle)
        .scan_join
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .take();
    let Some(scan) = scan else {
        return -1;
    };
    let joined = scan.join();
    // Always join the DB thread, even if the scan thread panicked.
    let db = (*handle)
        .db_join
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .take();
    if let Some(db) = db {
        let outcome = db.join();
        let mut out = (*handle).persist.lock().unwrap_or_else(|p| p.into_inner());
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
            let p = (*handle).persist.lock().unwrap_or_else(|p| p.into_inner());
            ds.persisted = p.persisted;
            ds.snapshot_id = p.snapshot_id;
            ds.run_id = p.run_id;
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
    let scan = handle
        .scan_join
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .take();
    if let Some(j) = scan {
        let _ = j.join();
    }
    let db = handle
        .db_join
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .take();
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
