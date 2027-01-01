//! C ABI for checkpoint lookup, incomplete reads, resume, and discard.
//!
//! These calls do not change `diskscan_scan_start` or `diskscan_query_entries`.
//! A kept incomplete snapshot stays unqueryable as a complete snapshot.

use std::ffi::{c_char, c_int, c_void, CStr};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use crate::abi_types::DiskCheckpoint;
use crate::db::Store;
use crate::incomplete_read::{lookup, partial_folders, partial_rows};
use crate::persist_run::owner_ready;
use crate::privacy::PrivacyMap;
use crate::resume::{run_claimed, ResumeClaim};
use crate::scan::ScanOptions;
use crate::{DiskBatchCb, DiskEntry, DiskOptions, PersistOutcome, ScanHandle};

/// Find the newest usable incomplete checkpoint.
///
/// `root` may be null to select the newest checkpoint whose identity still
/// matches. `out_root` receives that checkpoint's root when `root_cap` is
/// large enough for the path and a trailing NUL.
///
/// Returns 0 when a checkpoint was found, -1 on bad arguments or a short
/// root buffer, -2 if a string is not UTF-8, -3 on a store error, and -6
/// when no usable checkpoint matches.
///
/// # Safety
/// Pointer arguments must be valid. `out` and `out_root` must be writable.
#[no_mangle]
pub unsafe extern "C" fn diskscan_checkpoint_lookup(
    db_path: *const c_char,
    root: *const c_char,
    out: *mut DiskCheckpoint,
    out_root: *mut c_char,
    root_cap: usize,
) -> c_int {
    if db_path.is_null() || out.is_null() || out_root.is_null() || root_cap == 0 {
        return -1;
    }
    let Ok(db) = CStr::from_ptr(db_path).to_str() else {
        return -2;
    };
    if db.is_empty() {
        return -1;
    }
    let root_bytes = if root.is_null() {
        None
    } else {
        let Ok(text) = CStr::from_ptr(root).to_str() else {
            return -2;
        };
        Some(text.as_bytes())
    };
    let found = match lookup(std::path::Path::new(db), root_bytes, None) {
        Ok(found) => found,
        Err(()) => return -3,
    };
    let Some(found) = found else {
        return -6;
    };
    if found.root.contains(&0) || found.root.len() + 1 > root_cap {
        return -1;
    }
    if std::str::from_utf8(&found.root).is_err() {
        return -2;
    }
    std::ptr::copy_nonoverlapping(found.root.as_ptr(), out_root as *mut u8, found.root.len());
    *out_root.add(found.root.len()) = 0;
    *out = DiskCheckpoint {
        run_id: found.run_id,
        snapshot_id: found.snapshot_id as u64,
        blocked: i32::from(found.blocked),
        incomplete: 1,
        status: status_code(&found.status),
        floor_bytes: found.floor_bytes,
        prune_mounts: i32::from(found.prune_mounts),
        entries: found.entries,
        logical_bytes: found.logical_bytes,
        ondisk_bytes: found.ondisk_bytes,
        unreadable: found.unreadable,
        skipped_dirs: found.skipped_dirs,
    };
    0
}

fn status_code(status: &str) -> i32 {
    match status {
        "cancelled" => 1,
        "partial" => 2,
        "failed" => 3,
        "interrupted" => 4,
        "running" => 5,
        _ => 0,
    }
}

/// Stream stored rows of an incomplete checkpoint. Other-user paths are
/// omitted. `out_incomplete` is set to 1. The snapshot stays incomplete.
///
/// Returns 0, -1 on bad arguments or a callback abort, -3 on a store error,
/// and -4 when the run is not a usable incomplete checkpoint.
///
/// # Safety
/// `cb` receives entries valid only during the call.
#[no_mangle]
pub unsafe extern "C" fn diskscan_checkpoint_entries(
    db_path: *const c_char,
    run_id: i64,
    limit: u32,
    cb: Option<DiskBatchCb>,
    user: *mut c_void,
    out_total: *mut u64,
    out_incomplete: *mut i32,
) -> c_int {
    let Some(cb) = cb else {
        return -1;
    };
    if db_path.is_null() || out_total.is_null() || out_incomplete.is_null() || run_id <= 0 {
        return -1;
    }
    let Ok(db) = CStr::from_ptr(db_path).to_str() else {
        return -2;
    };
    let (rows, total) = match partial_rows(std::path::Path::new(db), run_id, limit) {
        Ok(read) => read,
        Err(code) => return code,
    };
    *out_total = total;
    *out_incomplete = 1;
    deliver_entries(&rows, cb, user)
}

/// Stream recomputed folder totals for an incomplete checkpoint.
/// `out_incomplete` is set to 1. Other-user folders are omitted.
///
/// # Safety
/// `cb` receives entries valid only during the call. `out_visible` may be null.
#[no_mangle]
pub unsafe extern "C" fn diskscan_checkpoint_folders(
    db_path: *const c_char,
    run_id: i64,
    limit: u32,
    cb: Option<DiskBatchCb>,
    user: *mut c_void,
    out_visible: *mut u32,
    out_incomplete: *mut i32,
) -> c_int {
    let Some(cb) = cb else {
        return -1;
    };
    if db_path.is_null() || out_incomplete.is_null() || run_id <= 0 {
        return -1;
    }
    let Ok(db) = CStr::from_ptr(db_path).to_str() else {
        return -2;
    };
    let limit = if limit == 0 { 20_000 } else { limit as usize };
    let (rows, visible) = match partial_folders(std::path::Path::new(db), run_id, limit) {
        Ok(found) => found,
        Err(code) => return code,
    };
    if !out_visible.is_null() {
        *out_visible = u32::try_from(visible).unwrap_or(u32::MAX);
    }
    *out_incomplete = 1;
    if crate::folders_abi::deliver(&rows, cb, user) {
        0
    } else {
        -1
    }
}

/// Resume a checkpointed run on its own thread. The returned handle uses the
/// same wait, cancel, skip, and free calls as `diskscan_scan_start`.
///
/// A run that is still `running`, including an unknown owner, is refused and
/// is not discarded. Returns -4 when owner identity cannot be recorded, and
/// -5 when resume is refused. A refused resume leaves the checkpoint unchanged.
///
/// # Safety
/// Same pointer rules as `diskscan_scan_start`.
#[no_mangle]
pub unsafe extern "C" fn diskscan_resume_start(
    opts: *const DiskOptions,
    run_id: i64,
    cb: Option<DiskBatchCb>,
    user: *mut c_void,
    out: *mut *mut ScanHandle,
) -> c_int {
    if opts.is_null() || out.is_null() || run_id <= 0 {
        return -1;
    }
    let Some(cb) = cb else {
        return -1;
    };
    let o = &*opts;
    if o.root.is_null() || o.db_path.is_null() || o.container_id.is_null() {
        return -1;
    }
    let Ok(root) = CStr::from_ptr(o.root).to_str() else {
        return -2;
    };
    let Ok(db_path) = CStr::from_ptr(o.db_path).to_str() else {
        return -2;
    };
    let Ok(container) = CStr::from_ptr(o.container_id).to_str() else {
        return -2;
    };
    if db_path.is_empty() || container.is_empty() {
        return -1;
    }
    if !owner_ready() {
        return -4;
    }
    let floor = if o.floor_bytes == 0 {
        10 << 20
    } else {
        o.floor_bytes
    };
    let scan_opts = ScanOptions {
        root: crate::rawpath::normalize_root(root),
        threads: o.threads.max(1) as usize,
        prune_mounts: o.prune_mounts != 0,
        slow_threshold_ms: 0,
    };
    let claim = match claim_for_abi(db_path, run_id, container, &scan_opts, floor) {
        Ok(claim) => claim,
        Err(code) => return code,
    };
    let full_keep = if o.full_keep == 0 {
        2
    } else {
        o.full_keep as usize
    };
    let tail_cap = if o.tail_cap == 0 {
        3
    } else {
        o.tail_cap as usize
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let skip = Arc::new(Mutex::new(std::collections::HashSet::new()));
    let persist = Arc::new(Mutex::new(PersistOutcome::default()));
    let folders = Arc::new(Mutex::new(None));
    let privacy = PrivacyMap::resolve(&scan_opts.root);
    let db = db_path.to_string();
    let scan_cancel = Arc::clone(&cancel);
    let scan_skip = Arc::clone(&skip);
    let slot = Arc::clone(&persist);
    let folders_out = Arc::clone(&folders);
    let ui = crate::Cb { f: cb, user };
    let join = std::thread::spawn(move || {
        let ui_cancel = Arc::clone(&scan_cancel);
        let batch = Arc::new(Mutex::new(crate::batch::Batch {
            cb: ui,
            cancel: Arc::clone(&ui_cancel),
            paths: Vec::with_capacity(crate::batch::Batch::MAX),
            entries: Vec::with_capacity(crate::batch::Batch::MAX),
            rust_entries: Vec::with_capacity(crate::batch::Batch::MAX),
            db_tx: None,
        }));
        let batch_emit = Arc::clone(&batch);
        let batch_tail = Arc::clone(&batch);
        let result = run_claimed(
            claim,
            full_keep,
            tail_cap,
            scan_cancel,
            scan_skip,
            move |entry| {
                if ui_cancel.load(std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
                let (flight, cb, db_tx, flag) = {
                    let mut b = batch_emit.lock().unwrap_or_else(|p| p.into_inner());
                    b.push(entry);
                    let flight = if b.full() { b.take() } else { None };
                    (flight, b.cb, b.db_tx.clone(), Arc::clone(&b.cancel))
                };
                if let Some(flight) = flight {
                    crate::batch::deliver(flight, cb, db_tx, &flag);
                }
            },
            move || {
                let (flight, cb, db_tx, flag) = {
                    let mut b = batch_tail.lock().unwrap_or_else(|p| p.into_inner());
                    (b.take(), b.cb, b.db_tx.take(), Arc::clone(&b.cancel))
                };
                if let Some(flight) = flight {
                    crate::batch::deliver(flight, cb, db_tx, &flag);
                }
            },
        );
        let mut outcome = PersistOutcome {
            persisted: 0,
            snapshot_id: 0,
            run_id,
        };
        let stats = match result {
            Ok(done) => {
                if !done.saved {
                    outcome.persisted = -1;
                } else {
                    match Store::open(std::path::Path::new(&db))
                        .and_then(|store| store.run_snapshot(run_id))
                    {
                        Ok(Some((snap, true))) => {
                            outcome.persisted = 1;
                            outcome.snapshot_id = snap as u64;
                        }
                        // Saved and still incomplete.
                        Ok(_) => {}
                        Err(_) => outcome.persisted = -1,
                    }
                }
                *folders_out.lock().unwrap_or_else(|p| p.into_inner()) = Some(done.tree);
                done.stats
            }
            Err(_) => {
                outcome.persisted = -1;
                crate::scan::ScanStats::default()
            }
        };
        *slot.lock().unwrap_or_else(|p| p.into_inner()) = outcome;
        stats
    });
    *out = Box::into_raw(Box::new(ScanHandle {
        cancel,
        skip,
        scan_join: Mutex::new(Some(join)),
        db_join: Mutex::new(None),
        persist,
        folders,
        privacy,
    }));
    0
}

/// Reopen the run before a handle exists, so a second resume of the same run
/// is refused here. A running run is not discarded.
fn claim_for_abi(
    db_path: &str,
    run_id: i64,
    container: &str,
    opts: &ScanOptions,
    floor: u64,
) -> Result<ResumeClaim, c_int> {
    let store = Store::open(std::path::Path::new(db_path)).map_err(|_| -3)?;
    let target = store.resume_target(run_id).map_err(|_| -3)?.ok_or(-5)?;
    if target.container_id != container {
        return Err(-5);
    }
    crate::resume::claim_resume(std::path::Path::new(db_path), run_id, opts, floor).map_err(|err| {
        match err {
            crate::resume::ResumeError::IdentityUnavailable => -4,
            crate::resume::ResumeError::Store => -3,
            _ => -5,
        }
    })
}

/// Discard a running checkpoint whose owner is not alive. Refused while the
/// owner is alive, and refused after the run has sealed or finished.
/// Returns 0 when discarded, -1 on bad arguments, -3 on a store error, and
/// -4 when the discard is refused.
///
/// # Safety
/// `db_path` must be a valid C string.
#[no_mangle]
pub unsafe extern "C" fn diskscan_checkpoint_discard(db_path: *const c_char, run_id: i64) -> c_int {
    if db_path.is_null() || run_id <= 0 {
        return -1;
    }
    let Ok(db) = CStr::from_ptr(db_path).to_str() else {
        return -2;
    };
    let mut store = match Store::open(std::path::Path::new(db)) {
        Ok(store) => store,
        Err(_) => return -3,
    };
    match store.discard_running_checkpoint(run_id) {
        Ok(true) => 0,
        Ok(false) => -4,
        Err(_) => -3,
    }
}

fn deliver_entries(rows: &[crate::entry::Entry], cb: DiskBatchCb, user: *mut c_void) -> c_int {
    for chunk in rows.chunks(512) {
        let paths: Vec<Vec<u8>> = chunk
            .iter()
            .map(|entry| {
                let mut path = entry.path.clone();
                path.push(0);
                path
            })
            .collect();
        let entries: Vec<DiskEntry> = chunk
            .iter()
            .zip(paths.iter())
            .map(|(entry, path)| DiskEntry {
                path: path.as_ptr() as *const c_char,
                path_len: entry.path.len() as u32,
                kind: entry.kind as u8,
                folder_size: 0,
                dev: entry.dev,
                ino: entry.ino,
                clone_id: entry.clone_id,
                nlink: entry.nlink,
                size_logical: entry.size_logical,
                size_ondisk: entry.size_ondisk,
                birth_unix_ns: entry.birth_ns,
                mtime_unix_ns: entry.mtime_ns,
            })
            .collect();
        if cb(entries.as_ptr(), entries.len(), user) != 0 {
            return -1;
        }
    }
    0
}
