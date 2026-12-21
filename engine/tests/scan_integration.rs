//! Integration tests for the scan engine and its C ABI.

use std::ffi::{c_void, CString};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use diskscan::scan::{scan, ScanOptions};
use diskscan::{
    diskscan_acknowledge_baseline, diskscan_latest_snapshot, diskscan_log_trash,
    diskscan_recent_issues, diskscan_scan_cancel, diskscan_scan_free, diskscan_scan_start,
    diskscan_scan_wait, diskscan_store_close, diskscan_store_open, DiskEntry, DiskOptions,
    DiskStats,
};

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tmp/engine-tests")
        .join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn opts(root: &std::path::Path, threads: usize) -> ScanOptions {
    ScanOptions {
        root: root.to_path_buf(),
        threads,
        prune_mounts: true,
    }
}

#[test]
fn counts_tree_and_dedupes_hardlinks_exactly() {
    let dir = scratch("tree");
    fs::write(dir.join("a.bin"), vec![0u8; 1 << 20]).unwrap();
    fs::write(dir.join("b.bin"), vec![0u8; 8192]).unwrap();
    fs::create_dir(dir.join("sub")).unwrap();
    fs::write(dir.join("sub/c.bin"), vec![0u8; 1234]).unwrap();
    fs::hard_link(dir.join("a.bin"), dir.join("a-link.bin")).unwrap();
    std::os::unix::fs::symlink(dir.join("a.bin"), dir.join("a-sym")).unwrap();

    let stats = scan(&opts(&dir, 4), Arc::new(AtomicBool::new(false)), |_e| {});
    assert_eq!(stats.entries, 6); // a, b, sub, sub/c, a-link, a-sym
    assert_eq!(stats.files, 4);
    assert_eq!(stats.dirs, 1);
    assert_eq!(stats.symlinks, 1);
    assert_eq!(stats.hardlinks_deduped, 1);
    // The deduplicated total removes exactly the hardlinked 1 MiB file.
    assert_eq!(stats.ondisk_bytes - stats.ondisk_deduped, 1 << 20);
    assert!(stats.complete);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn does_not_follow_symlinked_directories() {
    let dir = scratch("symdir");
    let target = dir.join("target");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("inside"), b"x").unwrap();
    std::os::unix::fs::symlink(&target, dir.join("link")).unwrap();

    let stats = scan(&opts(&dir, 2), Arc::new(AtomicBool::new(false)), |_e| {});
    // target + inside + link = 3; following the symlink would double-count.
    assert_eq!(stats.entries, 3);
    assert_eq!(stats.symlinks, 1);
    assert_eq!(stats.dirs, 1);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn unreadable_directory_is_reported_and_incomplete() {
    let dir = scratch("unreadable");
    let locked = dir.join("locked");
    fs::create_dir(&locked).unwrap();
    fs::write(locked.join("hidden"), b"x").unwrap();
    let mut perms = fs::metadata(&locked).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o000);
    fs::set_permissions(&locked, perms).unwrap();

    let stats = scan(&opts(&dir, 2), Arc::new(AtomicBool::new(false)), |_e| {});
    assert!(stats.unreadable > 0);
    assert!(!stats.complete);
    assert!(
        stats
            .issues
            .iter()
            .any(|(path, _)| path.ends_with("locked")),
        "unreadable path must be recorded: {:?}",
        stats.issues
    );

    let mut perms = fs::metadata(&locked).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    fs::set_permissions(&locked, perms).unwrap();
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn cancels_from_callback_in_nested_tree() {
    let dir = scratch("cancel-nested");
    for d in 0..40 {
        let sub = dir.join(format!("d{d}"));
        fs::create_dir(&sub).unwrap();
        for f in 0..30 {
            fs::write(sub.join(format!("f{f}")), b"x").unwrap();
        }
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let c = Arc::clone(&cancel);
    let seen = Arc::new(AtomicU64::new(0));
    let s = Arc::clone(&seen);
    // 4 workers + nested dirs: exercises the condvar path the old code could deadlock on.
    let stats = scan(&opts(&dir, 4), cancel, move |_e| {
        if s.fetch_add(1, Ordering::Relaxed) + 1 >= 5 {
            c.store(true, Ordering::Relaxed);
        }
    });
    assert!(stats.cancelled);
    assert!(!stats.complete);
    assert!(seen.load(Ordering::Relaxed) < 40 * 30);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn panicking_callback_does_not_hang() {
    let dir = scratch("panic");
    for i in 0..50 {
        fs::write(dir.join(format!("f{i}")), b"x").unwrap();
    }
    // The panic unwinds through a worker; the scan must still return and
    // report itself as incomplete.
    let stats = scan(&opts(&dir, 4), Arc::new(AtomicBool::new(false)), |_e| {
        panic!("boom")
    });
    assert!(!stats.complete);
    fs::remove_dir_all(&dir).unwrap();
}

struct Ctx {
    batches: u64,
    entries: u64,
    bytes: u64,
    cancel_after: u64,
    paths_valid: bool,
}

extern "C" fn on_batch(entries: *const DiskEntry, n: usize, user: *mut c_void) -> i32 {
    let ctx = unsafe { &mut *(user as *mut Ctx) };
    ctx.batches += 1;
    for i in 0..n {
        let e = unsafe { &*entries.add(i) };
        if e.path.is_null() {
            ctx.paths_valid = false;
            continue;
        }
        // path_len must match the NUL-terminated string.
        let len = unsafe { std::ffi::CStr::from_ptr(e.path) }.to_bytes().len();
        if len as u32 != e.path_len {
            ctx.paths_valid = false;
        }
        ctx.entries += 1;
        ctx.bytes += e.size_ondisk;
    }
    if ctx.cancel_after > 0 && ctx.entries >= ctx.cancel_after {
        return 1;
    }
    0
}

fn new_ctx(cancel_after: u64) -> Ctx {
    Ctx {
        batches: 0,
        entries: 0,
        bytes: 0,
        cancel_after,
        paths_valid: true,
    }
}

fn run_abi(dir: &std::path::Path, ctx: &mut Ctx) -> DiskStats {
    let root = CString::new(dir.to_str().unwrap()).unwrap();
    let o = DiskOptions {
        root: root.as_ptr(),
        threads: 4,
        prune_mounts: 1,
        ..DiskOptions::default()
    };
    let mut handle = std::ptr::null_mut();
    let rc = unsafe {
        diskscan_scan_start(
            &o,
            Some(on_batch),
            ctx as *mut Ctx as *mut c_void,
            &mut handle,
        )
    };
    assert_eq!(rc, 0);
    let mut stats = DiskStats::default();
    assert_eq!(unsafe { diskscan_scan_wait(handle, &mut stats) }, 0);
    unsafe { diskscan_scan_free(handle) };
    stats
}

#[test]
fn c_abi_streams_multiple_batches_with_valid_paths() {
    let dir = scratch("abi-multi");
    for i in 0..1200 {
        fs::write(dir.join(format!("f{i}")), b"hello").unwrap();
    }
    let mut ctx = new_ctx(0);
    let stats = run_abi(&dir, &mut ctx);
    assert_eq!(stats.entries, 1200);
    assert_eq!(ctx.entries, 1200);
    assert!(ctx.batches >= 3, "expected multiple 512-entry batches");
    assert!(ctx.paths_valid);
    assert!(ctx.bytes > 0);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn c_abi_callback_can_cancel() {
    let dir = scratch("abi-cancel");
    for i in 0..600 {
        fs::write(dir.join(format!("f{i}")), b"x").unwrap();
    }
    let mut ctx = new_ctx(1);
    let stats = run_abi(&dir, &mut ctx);
    assert_eq!(stats.cancelled, 1);
    assert!(ctx.paths_valid);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn c_abi_rejects_null_callback() {
    let dir = scratch("abi-null");
    let root = CString::new(dir.to_str().unwrap()).unwrap();
    let o = DiskOptions {
        root: root.as_ptr(),
        threads: 1,
        prune_mounts: 1,
        ..DiskOptions::default()
    };
    let mut handle = std::ptr::null_mut();
    let rc = unsafe { diskscan_scan_start(&o, None, std::ptr::null_mut(), &mut handle) };
    assert_eq!(rc, -1);
    fs::remove_dir_all(&dir).unwrap();
}

#[derive(Default)]
struct GateCtx {
    reached: AtomicBool,
    cancel_done: AtomicBool,
}

extern "C" fn gated_batch(_entries: *const DiskEntry, _n: usize, user: *mut c_void) -> i32 {
    let gate = unsafe { &*(user as *const GateCtx) };
    gate.reached.store(true, Ordering::SeqCst);
    while !gate.cancel_done.load(Ordering::SeqCst) {
        std::thread::yield_now();
    }
    0
}

#[test]
fn c_abi_cancel_from_another_thread() {
    let dir = scratch("abi-cancel-thread");
    // > one 512-entry batch, so the gated callback runs while the scan is still going.
    for i in 0..1000 {
        fs::write(dir.join(format!("f{i}")), b"x").unwrap();
    }
    let root = CString::new(dir.to_str().unwrap()).unwrap();
    let o = DiskOptions {
        root: root.as_ptr(),
        threads: 2,
        prune_mounts: 1,
        ..DiskOptions::default()
    };
    let gate = Arc::new(GateCtx::default());
    let mut handle = std::ptr::null_mut();
    let rc = unsafe {
        diskscan_scan_start(
            &o,
            Some(gated_batch),
            Arc::as_ptr(&gate) as *mut c_void,
            &mut handle,
        )
    };
    assert_eq!(rc, 0);
    // The callback blocks until the cancel has been delivered, so the race is
    // deterministic: cancel always lands mid-scan.
    let h = handle as usize;
    let g = Arc::clone(&gate);
    let t = std::thread::spawn(move || {
        while !g.reached.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        unsafe { diskscan_scan_cancel(h as *mut _) };
        g.cancel_done.store(true, Ordering::SeqCst);
    });
    t.join().unwrap();
    let mut stats = DiskStats::default();
    assert_eq!(unsafe { diskscan_scan_wait(handle, &mut stats) }, 0);
    unsafe { diskscan_scan_free(handle) };
    assert_eq!(stats.cancelled, 1);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn c_abi_persists_and_seals_a_snapshot() {
    let dir = scratch("abi-persist");
    for i in 0..20 {
        fs::write(dir.join(format!("small{i}")), vec![0u8; 2048]).unwrap();
    }
    fs::write(dir.join("big"), vec![0u8; 20 << 20]).unwrap();
    let db_dir = scratch("abi-persist-db");
    let db = db_dir.join("index.sqlite3");
    let root = CString::new(dir.to_str().unwrap()).unwrap();
    let db_c = CString::new(db.to_str().unwrap()).unwrap();
    let container = CString::new("container-test").unwrap();
    let o = DiskOptions {
        root: root.as_ptr(),
        threads: 4,
        prune_mounts: 1,
        db_path: db_c.as_ptr(),
        container_id: container.as_ptr(),
        floor_bytes: 0, // defaults: 10 MiB / 2 / 3
        full_keep: 0,
        tail_cap: 0,
    };
    let mut ctx = new_ctx(0);
    let mut handle = std::ptr::null_mut();
    let rc = unsafe {
        diskscan_scan_start(
            &o,
            Some(on_batch),
            &mut ctx as *mut Ctx as *mut c_void,
            &mut handle,
        )
    };
    assert_eq!(rc, 0);
    let mut stats = DiskStats::default();
    assert_eq!(unsafe { diskscan_scan_wait(handle, &mut stats) }, 0);
    unsafe { diskscan_scan_free(handle) };
    assert_eq!(stats.persisted, 1);
    assert!(stats.snapshot_id > 0);

    let con = rusqlite::Connection::open(&db).unwrap();
    let (complete, entry_count): (i64, i64) = con
        .query_row(
            "select complete, entry_count from snapshots where id=?1",
            [stats.snapshot_id as i64],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(complete, 1);
    assert_eq!(entry_count, 21); // big + 20 rolled-up small files
    let entry_rows: i64 = con
        .query_row(
            "select count(*) from entries where snapshot_id=?1",
            [stats.snapshot_id as i64],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(entry_rows, 1);
    let rollup: (i64, i64) = con
        .query_row(
            "select file_count, total_ondisk from small_file_rollups where snapshot_id=?1",
            [stats.snapshot_id as i64],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(rollup.0, 20);
    assert!(rollup.1 > 0);
    let (status, finished, unreadable): (String, Option<i64>, i64) = con
        .query_row(
            "select r.status, r.finished_at, r.unreadable_count from scan_runs r
             join snapshots s on s.run_id = r.id where s.id=?1",
            [stats.snapshot_id as i64],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(status, "complete");
    assert!(finished.is_some());
    assert_eq!(unreadable, 0);
    fs::remove_dir_all(&dir).unwrap();
    fs::remove_dir_all(&db_dir).unwrap();
}

#[test]
fn c_abi_free_without_wait_joins() {
    let dir = scratch("abi-free");
    fs::write(dir.join("x"), b"hello").unwrap();
    let root = CString::new(dir.to_str().unwrap()).unwrap();
    let o = DiskOptions {
        root: root.as_ptr(),
        threads: 2,
        prune_mounts: 1,
        ..DiskOptions::default()
    };
    let mut handle = std::ptr::null_mut();
    let mut ctx = new_ctx(0);
    let rc = unsafe {
        diskscan_scan_start(
            &o,
            Some(on_batch),
            &mut ctx as *mut Ctx as *mut c_void,
            &mut handle,
        )
    };
    assert_eq!(rc, 0);
    unsafe { diskscan_scan_free(handle) }; // must join, not hang
    fs::remove_dir_all(&dir).unwrap();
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
    let mut ctx = new_ctx(0);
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
fn c_abi_cancelled_scan_discards_snapshot() {
    let dir = scratch("abi-discard");
    for i in 0..1000 {
        fs::write(dir.join(format!("f{i}")), b"x").unwrap();
    }
    let db_dir = scratch("abi-discard-db");
    let db = db_dir.join("index.sqlite3");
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
        full_keep: 0,
        tail_cap: 0,
    };
    let gate = Arc::new(GateCtx::default());
    let mut handle = std::ptr::null_mut();
    assert_eq!(
        unsafe {
            diskscan_scan_start(
                &o,
                Some(gated_batch),
                Arc::as_ptr(&gate) as *mut c_void,
                &mut handle,
            )
        },
        0
    );
    let h = handle as usize;
    let g = Arc::clone(&gate);
    std::thread::spawn(move || {
        while !g.reached.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        unsafe { diskscan_scan_cancel(h as *mut _) };
        g.cancel_done.store(true, Ordering::SeqCst);
    })
    .join()
    .unwrap();
    let mut stats = DiskStats::default();
    assert_eq!(unsafe { diskscan_scan_wait(handle, &mut stats) }, 0);
    unsafe { diskscan_scan_free(handle) };
    assert_eq!(stats.persisted, 0);
    assert_eq!(stats.snapshot_id, 0);

    let con = rusqlite::Connection::open(&db).unwrap();
    for table in ["snapshots", "entries", "small_file_rollups"] {
        let n: i64 = con
            .query_row(&format!("select count(*) from {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0, "{table} should be empty after a discarded scan");
    }
    // The run row survives (with its issues) so remediation stays possible.
    let status: String = con
        .query_row("select status from scan_runs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(status, "partial");
    fs::remove_dir_all(&dir).unwrap();
    fs::remove_dir_all(&db_dir).unwrap();
}

#[test]
fn c_abi_store_error_reports_failure() {
    let dir = scratch("abi-store-error");
    fs::write(dir.join("f"), b"x").unwrap();
    let db_dir = scratch("abi-store-error-db");
    // A directory is not a database file: Store::open fails.
    let stats = persisted_scan(&dir, &db_dir, 0, 0);
    assert_eq!(stats.persisted, -1);
    assert_eq!(stats.snapshot_id, 0);
    fs::remove_dir_all(&dir).unwrap();
    fs::remove_dir_all(&db_dir).unwrap();
}

#[test]
fn c_abi_rejects_bad_persistence_args() {
    let dir = scratch("abi-bad-args");
    let root = CString::new(dir.to_str().unwrap()).unwrap();
    let db_c = CString::new("/tmp/x.sqlite3").unwrap();
    let mut handle = std::ptr::null_mut();

    // db_path set, container_id NULL
    let o = DiskOptions {
        root: root.as_ptr(),
        db_path: db_c.as_ptr(),
        ..DiskOptions::default()
    };
    assert_eq!(
        unsafe { diskscan_scan_start(&o, Some(on_batch), std::ptr::null_mut(), &mut handle) },
        -1
    );

    // empty db_path / container_id
    let empty = CString::new("").unwrap();
    let o = DiskOptions {
        root: root.as_ptr(),
        db_path: empty.as_ptr(),
        ..DiskOptions::default()
    };
    assert_eq!(
        unsafe { diskscan_scan_start(&o, Some(on_batch), std::ptr::null_mut(), &mut handle) },
        -1
    );
    let o = DiskOptions {
        root: root.as_ptr(),
        db_path: db_c.as_ptr(),
        container_id: empty.as_ptr(),
        ..DiskOptions::default()
    };
    assert_eq!(
        unsafe { diskscan_scan_start(&o, Some(on_batch), std::ptr::null_mut(), &mut handle) },
        -1
    );

    // non-UTF-8 db_path
    let bad = CString::new(vec![0x66u8, 0xff]).unwrap();
    let o = DiskOptions {
        root: root.as_ptr(),
        db_path: bad.as_ptr(),
        ..DiskOptions::default()
    };
    assert_eq!(
        unsafe { diskscan_scan_start(&o, Some(on_batch), std::ptr::null_mut(), &mut handle) },
        -2
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn c_abi_applies_retention() {
    let dir = scratch("abi-retention");
    for i in 0..30 {
        fs::write(dir.join(format!("f{i}")), vec![0u8; 2048]).unwrap();
    }
    fs::write(dir.join("big"), vec![0u8; 12 << 20]).unwrap();
    let db_dir = scratch("abi-retention-db");
    let db = db_dir.join("index.sqlite3");
    for _ in 0..3 {
        let last = persisted_scan(&dir, &db, 1, 1);
        assert_eq!(last.persisted, 1);
    }
    let con = rusqlite::Connection::open(&db).unwrap();
    let snapshots: i64 = con
        .query_row("select count(*) from snapshots", [], |r| r.get(0))
        .unwrap();
    assert_eq!(snapshots, 2); // 1 full + 1 tail
    let snap_entry_snaps: i64 = con
        .query_row("select count(distinct snapshot_id) from entries", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(snap_entry_snaps, 1); // only the full one keeps entries
    fs::remove_dir_all(&dir).unwrap();
    fs::remove_dir_all(&db_dir).unwrap();
}

#[test]
fn store_abi_logs_trash_and_acknowledges() {
    let dir = scratch("store-abi");
    fs::write(dir.join("f"), b"hello").unwrap();
    let db_dir = scratch("store-abi-db");
    let db = db_dir.join("index.sqlite3");
    let stats = persisted_scan(&dir, &db, 2, 3);
    assert_eq!(stats.persisted, 1);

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
    let mut issue_buf = [0 as std::ffi::c_char; 256];
    assert_eq!(
        unsafe { diskscan_recent_issues(store, issue_buf.as_mut_ptr(), issue_buf.len()) },
        0
    );
    unsafe { diskscan_store_close(store) };

    let con = rusqlite::Connection::open(&db).unwrap();
    let (logged_path, bytes): (String, i64) = con
        .query_row("select path, bytes from trash_log", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(logged_path, "/x/y.zip");
    assert_eq!(bytes, 123);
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

#[test]
fn c_abi_unreadable_scan_discards_snapshot() {
    let dir = scratch("abi-unreadable-persist");
    let locked = dir.join("locked");
    fs::create_dir(&locked).unwrap();
    fs::write(locked.join("hidden"), b"x").unwrap();
    let mut perms = fs::metadata(&locked).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o000);
    fs::set_permissions(&locked, perms).unwrap();
    let db_dir = scratch("abi-unreadable-persist-db");
    let db = db_dir.join("index.sqlite3");
    let stats = persisted_scan(&dir, &db, 0, 0);
    assert_eq!(stats.persisted, 0, "partial scans are not sealed");
    let con = rusqlite::Connection::open(&db).unwrap();
    let snapshots: i64 = con
        .query_row("select count(*) from snapshots", [], |r| r.get(0))
        .unwrap();
    assert_eq!(snapshots, 0);
    let issues: i64 = con
        .query_row("select count(*) from scan_issues", [], |r| r.get(0))
        .unwrap();
    assert!(issues > 0, "unreadable paths must be persisted");
    let mut perms = fs::metadata(&locked).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    fs::set_permissions(&locked, perms).unwrap();
    fs::remove_dir_all(&dir).unwrap();
    fs::remove_dir_all(&db_dir).unwrap();
}
