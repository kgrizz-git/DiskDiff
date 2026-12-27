//! C ABI for folder totals and Trash measurement.

use std::ffi::{c_char, c_int, c_void, CStr};
use std::sync::mpsc::SyncSender;

use crate::abi_types::{folder_size_state, DiskBatchCb, DiskEntry, DiskMeasure};
use crate::folder_totals::{FolderTotal, FolderTree};
use crate::{measure, DbMsg, ScanHandle};

const BATCH: usize = 512;

/// Hand every folder and the root total to the store thread.
pub(crate) fn store_folders(tree: &FolderTree, tx: &SyncSender<DbMsg>) {
    let mut batch = Vec::with_capacity(BATCH);
    for folder in tree.folders() {
        batch.push(folder);
        if batch.len() == BATCH {
            let full = std::mem::replace(&mut batch, Vec::with_capacity(BATCH));
            if tx.send(DbMsg::Folders(full)).is_err() {
                return; // the store failed; its error is reported by wait
            }
        }
    }
    let _ = tx.send(DbMsg::Folders(batch));
    let _ = tx.send(DbMsg::Root(tree.root_total()));
}

/// Deliver rows through `cb`. Returns false if the callback asked to stop.
pub(crate) fn deliver(rows: &[FolderTotal], cb: DiskBatchCb, user: *mut c_void) -> bool {
    for chunk in rows.chunks(BATCH) {
        // Keep NUL-terminated copies alive for the duration of the call.
        let paths: Vec<Vec<u8>> = chunk
            .iter()
            .map(|f| {
                let mut p = f.entry.path.clone();
                p.push(0);
                p
            })
            .collect();
        let entries: Vec<DiskEntry> = chunk
            .iter()
            .zip(&paths)
            .map(|(f, p)| DiskEntry {
                path: p.as_ptr() as *const c_char,
                path_len: f.entry.path.len() as u32,
                kind: f.entry.kind as u8,
                folder_size: folder_size_state(f.partial, f.shared),
                dev: f.entry.dev,
                ino: f.entry.ino,
                clone_id: 0,
                nlink: f.entry.nlink,
                size_logical: f.entry.size_logical,
                size_ondisk: f.entry.size_ondisk,
                birth_unix_ns: f.entry.birth_ns,
                mtime_unix_ns: f.entry.mtime_ns,
            })
            .collect();
        if cb(entries.as_ptr(), entries.len(), user) != 0 {
            return false;
        }
    }
    true
}

/// Folder totals of a finished scan, complete or not: the `limit` largest and
/// the `limit` most recently created folders (0 = 20000), without duplicates.
/// Call between `diskscan_scan_wait` and `diskscan_scan_free`. Returns 0, or
/// -1 on bad arguments, an unfinished scan, or a callback abort.
///
/// The four-argument symbol is the one `main` shipped. The visible count is
/// `diskscan_scan_folders_visible`, so an older caller still links.
///
/// # Safety
/// `handle` must be valid; `cb` receives entries valid only during the call.
#[no_mangle]
pub unsafe extern "C" fn diskscan_scan_folders(
    handle: *mut ScanHandle,
    limit: u32,
    cb: Option<DiskBatchCb>,
    user: *mut c_void,
) -> c_int {
    diskscan_scan_folders_visible(handle, limit, cb, user, std::ptr::null_mut())
}

/// Same rows as [`diskscan_scan_folders`]. `out_visible`, if non-null, receives
/// how many folders the scan may list. That count can exceed the rows returned,
/// and it can equal `limit` when nothing was left out.
///
/// # Safety
/// `handle` must be valid; `cb` receives entries valid only during the call;
/// `out_visible` must be null or point to a writable `u32`.
#[no_mangle]
pub unsafe extern "C" fn diskscan_scan_folders_visible(
    handle: *mut ScanHandle,
    limit: u32,
    cb: Option<DiskBatchCb>,
    user: *mut c_void,
    out_visible: *mut u32,
) -> c_int {
    let Some(cb) = cb else {
        return -1;
    };
    if handle.is_null() {
        return -1;
    }
    let limit = if limit == 0 { 20_000 } else { limit as usize };
    let (rows, visible) = {
        let folders = (*handle).folders.lock().unwrap_or_else(|p| p.into_inner());
        let Some(tree) = folders.as_ref() else {
            return -1;
        };
        (tree.top_folders(limit), tree.visible_count())
    };
    if !out_visible.is_null() {
        // A scan cannot hold more folders than a u32 can name.
        out_visible.write(u32::try_from(visible).unwrap_or(u32::MAX));
    }
    if deliver(&rows, cb, user) {
        0
    } else {
        -1
    }
}

/// Measure Trash candidates as they are on disk now. `out_items` receives one
/// result per path; `out_total` covers the whole selection, counting nested
/// paths and each hardlink or clone group once. Blocks while walking folders.
/// Returns 0, or -1 on bad arguments.
///
/// # Safety
/// `paths` must point to `n` valid C strings, `out_items` to `n` writable
/// results, and `out_total` to one.
#[no_mangle]
pub unsafe extern "C" fn diskscan_measure(
    paths: *const *const c_char,
    n: usize,
    out_items: *mut DiskMeasure,
    out_total: *mut DiskMeasure,
) -> c_int {
    if paths.is_null() || out_items.is_null() || out_total.is_null() {
        return -1;
    }
    let mut raw = Vec::with_capacity(n);
    for i in 0..n {
        let p = *paths.add(i);
        if p.is_null() {
            return -1;
        }
        raw.push(CStr::from_ptr(p).to_bytes().to_vec());
    }
    let (items, total) = measure::measure(&raw);
    for (i, item) in items.into_iter().enumerate() {
        out_items.add(i).write(item);
    }
    out_total.write(total);
    0
}
