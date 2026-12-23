//! Integration tests for the store-handle C ABI.

use std::ffi::{c_void, CString};
use std::fs;
use std::path::PathBuf;

use diskscan::{
    diskscan_acknowledge_baseline, diskscan_begin_trash, diskscan_finish_trash,
    diskscan_latest_snapshot, diskscan_log_trash, diskscan_recent_issues, diskscan_run_issues,
    diskscan_scan_free, diskscan_scan_start, diskscan_scan_wait, diskscan_store_close,
    diskscan_store_open, DiskEntry, DiskOptions, DiskStats,
};

fn scratch(name: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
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

struct Ctx {
    entries: u64,
}

extern "C" fn on_batch(_entries: *const DiskEntry, n: usize, user: *mut std::ffi::c_void) -> i32 {
    let ctx = unsafe { &mut *(user as *mut Ctx) };
    ctx.entries += n as u64;
    0
}

fn persisted_scan(
    dir: &std::path::Path,
    db: &std::path::Path,
    full_keep: u32,
    tail_cap: u32,
) -> DiskStats {
    let root = CString::new(dir.to_str().unwrap()).unwrap();
    let db_c = CString::new(db.to_str().unwrap()).unwrap();
    let container = CString::new("c1").unwrap();
    let o = DiskOptions {
        root: root.as_ptr(),
        threads: 2,
        prune_mounts: 1,
        db_path: db_c.as_ptr(),
        container_id: container.as_ptr(),
        floor_bytes: 0,
        full_keep,
        tail_cap,
    };
    let mut ctx = Ctx { entries: 0 };
    let mut handle = std::ptr::null_mut();
    assert_eq!(
        unsafe {
            diskscan_scan_start(
                &o,
                Some(on_batch),
                &mut ctx as *mut Ctx as *mut c_void,
                &mut handle,
            )
        },
        0
    );
    let mut stats = DiskStats::default();
    assert_eq!(unsafe { diskscan_scan_wait(handle, &mut stats) }, 0);
    unsafe { diskscan_scan_free(handle) };
    stats
}

#[test]
fn store_abi_logs_trash_and_acknowledges() {
    let dir = scratch("store-abi");
    fs::write(dir.join("f"), b"hello").unwrap();
    let db_dir = scratch("store-abi-db");
    let db = db_dir.join("index.sqlite3");
    let stats = persisted_scan(&dir, &db, 2, 3);
    assert_eq!(stats.persisted, 1);
    assert!(stats.run_id > 0);
    assert!(stats.snapshot_id > 0);

    let db_c = CString::new(db.to_str().unwrap()).unwrap();
    let mut store = std::ptr::null_mut();
    assert_eq!(unsafe { diskscan_store_open(db_c.as_ptr(), &mut store) }, 0);
    let mut latest: i64 = 0;
    assert_eq!(unsafe { diskscan_latest_snapshot(store, &mut latest) }, 0);
    assert_eq!(latest, stats.snapshot_id as i64);

    let path = CString::new("/x/y.zip").unwrap();
    let trash_path = CString::new("/Trash/y.zip").unwrap();
    let rule = CString::new("large-archive").unwrap();
    let status = CString::new("trashed").unwrap();
    assert_eq!(
        unsafe {
            diskscan_log_trash(
                store,
                path.as_ptr(),
                trash_path.as_ptr(),
                123,
                rule.as_ptr(),
                status.as_ptr(),
            )
        },
        0
    );
    let notes = CString::new("baseline").unwrap();
    assert_eq!(
        unsafe { diskscan_acknowledge_baseline(store, latest, notes.as_ptr()) },
        0
    );
    // Pending-row audit: begin before the move, finish after.
    let pending_path = CString::new("/x/pending.partial").unwrap();
    let pending_id =
        unsafe { diskscan_begin_trash(store, pending_path.as_ptr(), 77, rule.as_ptr()) };
    assert!(pending_id > 0);
    let pending_trash = CString::new("/Trash/pending.partial").unwrap();
    let rest = CString::new("pending").unwrap();
    assert_eq!(
        unsafe { diskscan_finish_trash(store, pending_id, pending_trash.as_ptr(), rest.as_ptr()) },
        0
    );
    assert_eq!(
        unsafe {
            diskscan_finish_trash(
                store,
                pending_id + 100,
                pending_trash.as_ptr(),
                rest.as_ptr(),
            )
        },
        -4
    );
    assert_eq!(
        unsafe { diskscan_begin_trash(store, std::ptr::null(), 1, rule.as_ptr()) },
        -1
    );
    let mut issue_buf = [0 as std::ffi::c_char; 256];
    assert_eq!(
        unsafe { diskscan_recent_issues(store, issue_buf.as_mut_ptr(), issue_buf.len()) },
        0
    );
    assert_eq!(
        unsafe {
            diskscan_run_issues(store, stats.run_id, issue_buf.as_mut_ptr(), issue_buf.len())
        },
        0
    );
    assert_eq!(
        unsafe { diskscan_run_issues(store, 0, issue_buf.as_mut_ptr(), issue_buf.len()) },
        -1
    );
    unsafe { diskscan_store_close(store) };

    let con = rusqlite::Connection::open(&db).unwrap();
    let (logged_path, bytes): (String, i64) = con
        .query_row(
            "select path, bytes from trash_log where path='/x/y.zip'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(logged_path, "/x/y.zip");
    assert_eq!(bytes, 123);
    let (trash_path, status): (String, String) = con
        .query_row(
            "select trash_path, restore_status from trash_log where id=?1",
            [pending_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(trash_path, "/Trash/pending.partial");
    assert_eq!(status, "pending");
    let baselines: i64 = con
        .query_row("select count(*) from baselines", [], |r| r.get(0))
        .unwrap();
    assert_eq!(baselines, 1);
    fs::remove_dir_all(&dir).unwrap();
    fs::remove_dir_all(&db_dir).unwrap();
}

#[test]
fn store_abi_error_paths() {
    let db_dir = scratch("store-abi-errors");
    let db = db_dir.join("index.sqlite3");
    let db_c = CString::new(db.to_str().unwrap()).unwrap();
    let mut store = std::ptr::null_mut();
    assert_eq!(unsafe { diskscan_store_open(db_c.as_ptr(), &mut store) }, 0);
    let mut latest: i64 = 0;
    assert_eq!(unsafe { diskscan_latest_snapshot(store, &mut latest) }, -6);
    assert_eq!(
        unsafe { diskscan_acknowledge_baseline(store, 123, std::ptr::null()) },
        -5
    );
    assert_eq!(
        unsafe {
            diskscan_log_trash(
                store,
                std::ptr::null(),
                std::ptr::null(),
                0,
                std::ptr::null(),
                std::ptr::null(),
            )
        },
        -1
    );
    unsafe { diskscan_store_close(store) };

    let mut out = std::ptr::null_mut();
    assert_eq!(
        unsafe { diskscan_store_open(std::ptr::null(), &mut out) },
        -1
    );
    assert_eq!(
        unsafe { diskscan_store_open(db_c.as_ptr(), std::ptr::null_mut()) },
        -1
    );
    fs::remove_dir_all(&db_dir).unwrap();
}
