//! C ABI for starting, skipping, cancelling, waiting, and freeing a scan.
//!
//! Persist scans use the shared pipeline in `persist_run`. A scan without a
//! database keeps the previous in-memory walk. Skip refuses a path the scan
//! is not allowed to show and does not record it.

use std::ffi::{c_char, c_int, c_void, CStr, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::batch::{deliver, Batch};
use crate::db::Store;
use crate::persist_run::{owner_ready, run_persist, PersistStart};
use crate::privacy::PrivacyMap;
use crate::scan::{scan_with_folders, ScanOptions};
use crate::util::home_dir;
use crate::{Cb, DiskBatchCb, DiskOptions, DiskStats, PersistOutcome, ScanHandle};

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
    let persist = match parse_persist(o, root) {
        Ok(cfg) => cfg,
        Err(code) => return code,
    };
    if persist.as_ref().is_some_and(another_scan_running) {
        return -5;
    }
    let floor = persist
        .as_ref()
        .map(|cfg| cfg.floor_bytes)
        .unwrap_or(10 << 20);
    let cancel = Arc::new(AtomicBool::new(false));
    let skip = Arc::new(Mutex::new(std::collections::HashSet::new()));
    let persist_slot = Arc::new(Mutex::new(PersistOutcome::default()));
    let folders = Arc::new(Mutex::new(None));
    let scan_opts = ScanOptions {
        root: crate::rawpath::normalize_root(root),
        threads: o.threads.max(1) as usize,
        prune_mounts: o.prune_mounts != 0,
        slow_threshold_ms: 0,
    };
    let privacy = PrivacyMap::resolve(&scan_opts.root);
    let ui = Cb { f: cb, user };
    let scan_cancel = Arc::clone(&cancel);
    let scan_skip = Arc::clone(&skip);
    let folders_out = Arc::clone(&folders);
    let slot = Arc::clone(&persist_slot);
    let join = std::thread::spawn(move || {
        if let Some(start) = persist {
            let (stats, tree, outcome) =
                run_persist(&scan_opts, start, scan_cancel, scan_skip, Some(ui));
            *slot.lock().unwrap_or_else(|p| p.into_inner()) = outcome;
            *folders_out.lock().unwrap_or_else(|p| p.into_inner()) = Some(tree);
            stats
        } else {
            let _ = floor;
            walk_memory(&scan_opts, scan_cancel, scan_skip, ui, &folders_out)
        }
    });
    let handle = Box::new(ScanHandle {
        cancel,
        skip,
        scan_join: Mutex::new(Some(join)),
        db_join: Mutex::new(None),
        persist: persist_slot,
        folders,
        privacy,
    });
    *out = Box::into_raw(handle);
    0
}

/// True when another run of this container is still running. A store that
/// cannot be read is left to the scan, which reports it as a store error.
fn another_scan_running(start: &PersistStart) -> bool {
    Store::open(&start.db_path)
        .and_then(|store| store.other_running_blocks(&start.container_id, 0))
        .unwrap_or(false)
}

/// Parse optional persist arguments. A missing owner identity returns -4
/// before any run is created.
fn parse_persist(o: &DiskOptions, root: &str) -> Result<Option<PersistStart>, c_int> {
    if o.db_path.is_null() {
        return Ok(None);
    }
    let Ok(db_path) = (unsafe { CStr::from_ptr(o.db_path) }).to_str() else {
        return Err(-2);
    };
    if db_path.is_empty() || o.container_id.is_null() {
        return Err(-1);
    }
    let Ok(container_id) = (unsafe { CStr::from_ptr(o.container_id) }).to_str() else {
        return Err(-2);
    };
    if container_id.is_empty() {
        return Err(-1);
    }
    if !owner_ready() {
        return Err(-4);
    }
    Ok(Some(PersistStart {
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
        root: crate::rawpath::normalize_root(root),
        prune_mounts: o.prune_mounts != 0,
    }))
}

/// In-memory scan with no store. Folder totals stay on the handle.
fn walk_memory(
    opts: &ScanOptions,
    cancel: Arc<AtomicBool>,
    skip: Arc<Mutex<std::collections::HashSet<PathBuf>>>,
    ui: Cb,
    folders_out: &Arc<Mutex<Option<crate::folder_totals::FolderTree>>>,
) -> crate::scan::ScanStats {
    let batch = Arc::new(Mutex::new(Batch {
        cb: ui,
        cancel: Arc::clone(&cancel),
        paths: Vec::with_capacity(Batch::MAX),
        entries: Vec::with_capacity(Batch::MAX),
        rust_entries: Vec::with_capacity(Batch::MAX),
        db_tx: None,
    }));
    let batch_inner = Arc::clone(&batch);
    let emit = move |e: &crate::entry::Entry| {
        let (flight, cb, db_tx, flag) = {
            let mut b = batch_inner.lock().unwrap_or_else(|p| p.into_inner());
            b.push(e);
            let flight = if b.full() { b.take() } else { None };
            (flight, b.cb, b.db_tx.clone(), Arc::clone(&b.cancel))
        };
        if let Some(flight) = flight {
            deliver(flight, cb, db_tx, &flag);
        }
    };
    let (mut stats, tree) = scan_with_folders(opts, Arc::clone(&cancel), skip, emit);
    let (flight, cb, db_tx, flag) = {
        let mut b = batch.lock().unwrap_or_else(|p| p.into_inner());
        (b.take(), b.cb, b.db_tx.take(), Arc::clone(&b.cancel))
    };
    if let Some(flight) = flight {
        deliver(flight, cb, db_tx, &flag);
    }
    if flag_cancelled(&cancel) {
        stats.cancelled = true;
        stats.complete = false;
    }
    *folders_out.lock().unwrap_or_else(|p| p.into_inner()) = Some(tree);
    stats
}

fn flag_cancelled(cancel: &AtomicBool) -> bool {
    cancel.load(Ordering::Relaxed)
}

/// Ask the scan to skip a subtree (FR-006). Paths are compared as prefixes;
/// takes effect for directories not yet started. Returns 0, -1 on an invalid
/// or missing path, -2 if it is not a directory, and -5 if the scan is not
/// allowed to show that path. A refused path is not recorded.
///
/// # Safety
/// `handle` must be valid; `path` must be a valid C string.
#[no_mangle]
pub unsafe extern "C" fn diskscan_scan_skip(handle: *mut ScanHandle, path: *const c_char) -> c_int {
    if handle.is_null() || path.is_null() {
        return -1;
    }
    let raw = CStr::from_ptr(path).to_bytes();
    let p = PathBuf::from(OsStr::from_bytes(raw));
    if !p.is_absolute() {
        return -1;
    }
    if (*handle).privacy.hide_details(raw, home_dir().as_bytes()) {
        return -5;
    }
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
