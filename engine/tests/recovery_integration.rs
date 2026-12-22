//! Failed-scan recovery across the C ABI (kept separate from abi_integration).

use std::ffi::{c_void, CString};
use std::fs;
use std::path::PathBuf;

use diskscan::{
    diskscan_run_issues, diskscan_scan_free, diskscan_scan_start, diskscan_scan_wait,
    diskscan_store_close, diskscan_store_open, DiskEntry, DiskOptions, DiskStats,
};

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tmp/engine-tests")
        .join(format!("{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

extern "C" fn on_batch(_entries: *const DiskEntry, _n: usize, _user: *mut c_void) -> i32 {
    0
}

fn scan(dir: &std::path::Path, db: &std::path::Path) -> DiskStats {
    let root = CString::new(dir.to_str().unwrap()).unwrap();
    let db_c = CString::new(db.to_str().unwrap()).unwrap();
    let container = CString::new("c1").unwrap();
    let o = DiskOptions {
        root: root.as_ptr(),
        threads: 2,
        prune_mounts: 1,
        db_path: db_c.as_ptr(),
        container_id: container.as_ptr(),
        floor_bytes: 1,
        full_keep: 2,
        tail_cap: 3,
    };
    let mut handle = std::ptr::null_mut();
    assert_eq!(
        unsafe { diskscan_scan_start(&o, Some(on_batch), std::ptr::null_mut(), &mut handle,) },
        0
    );
    let mut stats = DiskStats::default();
    assert_eq!(unsafe { diskscan_scan_wait(handle, &mut stats) }, 0);
    unsafe { diskscan_scan_free(handle) };
    stats
}

#[test]
fn failed_scan_keeps_its_run_and_ids_are_not_reused() {
    let dir = scratch("recovery-failed-scan");
    fs::write(dir.join("f.bin"), b"hello").unwrap();
    let db_dir = scratch("recovery-failed-db");
    let db = db_dir.join("index.sqlite3");

    // Force the writer's first entry insert to fail after the run and
    // snapshot rows exist.
    drop(diskscan::db::Store::open(&db).unwrap());
    let con = rusqlite::Connection::open(&db).unwrap();
    con.execute_batch(
        "create trigger fail_entries before insert on entries
         begin select raise(abort, 'forced write failure'); end;",
    )
    .unwrap();
    let failed = scan(&dir, &db);
    assert_eq!(failed.persisted, -1);
    assert!(failed.run_id > 0, "failed scan still exports its run id");

    let (status, snapshots, entries): (String, i64, i64) = con
        .query_row(
            "select r.status,
                    (select count(*) from snapshots),
                    (select count(*) from entries)
             from scan_runs r where r.id=?1",
            [failed.run_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(status, "failed");
    assert_eq!(snapshots, 0);
    assert_eq!(entries, 0);

    // The exported run id still resolves to this failed run, not another.
    let db_c = CString::new(db.to_str().unwrap()).unwrap();
    let mut store = std::ptr::null_mut();
    assert_eq!(unsafe { diskscan_store_open(db_c.as_ptr(), &mut store) }, 0);
    let mut buf = [0 as std::ffi::c_char; 256];
    assert_eq!(
        unsafe { diskscan_run_issues(store, failed.run_id, buf.as_mut_ptr(), buf.len()) },
        0
    );
    unsafe { diskscan_store_close(store) };

    con.execute_batch("drop trigger fail_entries").unwrap();
    let next = scan(&dir, &db);
    assert_eq!(next.persisted, 1);
    assert!(
        next.run_id > failed.run_id,
        "run id {} was reused after failure",
        failed.run_id
    );
    drop(con);
    fs::remove_dir_all(&dir).unwrap();
    fs::remove_dir_all(&db_dir).unwrap();
}
