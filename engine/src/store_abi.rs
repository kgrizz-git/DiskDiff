//! Store-handle C ABI: app-side actions on the local database.

use std::ffi::{c_char, c_int};
use std::sync::Mutex;

use crate::cstr;
use crate::db::{self, Store};
use crate::util::unix_now;

/// Opaque handle to the local store for app-side actions (audit log,
/// baseline acknowledgement, latest snapshot lookup).
pub struct StoreHandle {
    store: Mutex<Store>,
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

/// Insert the pending Trash audit row before the move. Returns its row id
/// (>0), or -1 bad args, -3 store error.
///
/// # Safety
/// `handle` must be valid; string pointers must be valid C strings.
#[no_mangle]
pub unsafe extern "C" fn diskscan_begin_trash(
    handle: *mut StoreHandle,
    path: *const c_char,
    bytes: u64,
    rule: *const c_char,
) -> i64 {
    if handle.is_null() || bytes > i64::MAX as u64 {
        return -1;
    }
    let (Some(path), Some(rule)) = (cstr(path), cstr(rule)) else {
        return -1;
    };
    (*handle)
        .store
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .begin_trash(unix_now(), path, bytes as i64, rule)
        .unwrap_or(-3)
}

/// Finalize a pending Trash audit row. 0 ok, -1 bad args, -3 error, -4 missing.
///
/// # Safety
/// `handle` must be valid; string pointers must be valid C strings.
#[no_mangle]
pub unsafe extern "C" fn diskscan_finish_trash(
    handle: *mut StoreHandle,
    id: i64,
    trash_path: *const c_char,
    restore_status: *const c_char,
) -> c_int {
    if handle.is_null() || id <= 0 {
        return -1;
    }
    let (Some(trash_path), Some(restore_status)) = (cstr(trash_path), cstr(restore_status)) else {
        return -1;
    };
    match (*handle)
        .store
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .finish_trash(id, trash_path, restore_status)
    {
        Ok(0) => -4,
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

fn format_issues(issues: &[(String, String)], buf: *mut c_char, cap: usize) -> c_int {
    // Up to ten samples per category, so one noisy category cannot starve
    // the others in the buffer.
    let mut per_kind: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    let mut chosen = Vec::new();
    for (path, detail) in issues {
        let kind = if detail.starts_with("slow directory") {
            "slow"
        } else if detail.starts_with("skipped") {
            "skipped"
        } else {
            "unreadable"
        };
        let count = per_kind.entry(kind).or_insert(0);
        if *count < 10 {
            *count += 1;
            chosen.push((path, detail));
        }
    }
    // Only complete lines are written; the return value is the number of
    // lines that fit. Tabs/newlines in names are escaped so the format holds.
    let mut text = String::new();
    let mut written = 0i32;
    for (path, detail) in &chosen {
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
    // Callers validated `buf` for `cap` bytes and `line.len() < cap`.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf as *mut u8, bytes.len());
        *buf.add(bytes.len()) = 0;
    }
    written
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
    let issues = match store.recent_issues(5000) {
        Ok(v) => v,
        Err(_) => return -1,
    };
    format_issues(&issues, buf, cap)
}

/// Copy one scan run's issues (kind='scan') into `buf` in the same format.
/// Returns the number of lines written, or -1.
///
/// # Safety
/// `handle` must be valid; `buf` must be writable for `cap` bytes.
#[no_mangle]
pub unsafe extern "C" fn diskscan_run_issues(
    handle: *mut StoreHandle,
    run_id: i64,
    buf: *mut c_char,
    cap: usize,
) -> c_int {
    if handle.is_null() || buf.is_null() || cap == 0 || run_id <= 0 {
        return -1;
    }
    let store = (*handle).store.lock().unwrap_or_else(|p| p.into_inner());
    let issues = match store.issues_for_run(run_id, 5000) {
        Ok(v) => v,
        Err(_) => return -1,
    };
    format_issues(&issues, buf, cap)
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
