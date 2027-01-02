//! Checkpoint ABI: lookup, incomplete reads, skip refusal, resume, and discard.

use std::ffi::{c_void, CString};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use diskscan::{
    diskscan_checkpoint_discard, diskscan_checkpoint_entries, diskscan_checkpoint_folders,
    diskscan_checkpoint_lookup, diskscan_query_entries, diskscan_resume_start,
    diskscan_scan_cancel, diskscan_scan_free, diskscan_scan_skip, diskscan_scan_start,
    diskscan_scan_wait, DiskCheckpoint, DiskEntry, DiskOptions, DiskQueryOptions, DiskStats,
};

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tmp/engine-tests")
        .join(format!("ckpt-abi-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

extern "C" fn count_batch(entries: *const DiskEntry, n: usize, user: *mut c_void) -> i32 {
    let total = unsafe { &mut *(user as *mut u64) };
    *total += n as u64;
    let _ = entries;
    0
}

/// Count folder rows and note whether any restored directory kept its birth time.
extern "C" fn count_folder_birth(entries: *const DiskEntry, n: usize, user: *mut c_void) -> i32 {
    let state = unsafe { &mut *(user as *mut (u64, bool)) };
    state.0 += n as u64;
    for i in 0..n {
        if unsafe { (*entries.add(i)).birth_unix_ns } > 0 {
            state.1 = true;
        }
    }
    0
}

/// Hold the first UI batch until the test has seen a durable checkpoint.
extern "C" fn hold_batch(_entries: *const DiskEntry, _n: usize, user: *mut c_void) -> i32 {
    let release = unsafe { &*(user as *const AtomicBool) };
    while !release.load(Ordering::SeqCst) {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    0
}

/// Own the held callback and handle until the engine has stopped, including
/// when a fixture assertion panics before the normal wait/free.
struct HeldScan {
    handle: *mut diskscan::ScanHandle,
    release: Arc<AtomicBool>,
}

impl Drop for HeldScan {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { diskscan_scan_cancel(self.handle) };
            self.release.store(true, Ordering::SeqCst);
            unsafe { diskscan_scan_free(self.handle) };
        }
    }
}

fn persist_cancel(root: &std::path::Path, db: &std::path::Path) -> DiskStats {
    let root_c = CString::new(root.to_str().unwrap()).unwrap();
    let db_c = CString::new(db.to_str().unwrap()).unwrap();
    let container = CString::new("ckpt").unwrap();
    let opts = DiskOptions {
        root: root_c.as_ptr(),
        threads: 2,
        prune_mounts: 1,
        db_path: db_c.as_ptr(),
        container_id: container.as_ptr(),
        floor_bytes: 0,
        full_keep: 0,
        tail_cap: 0,
    };
    let release = Arc::new(AtomicBool::new(false));
    let mut handle = std::ptr::null_mut();
    assert_eq!(
        unsafe {
            diskscan_scan_start(
                &opts,
                Some(hold_batch),
                Arc::as_ptr(&release) as *mut c_void,
                &mut handle,
            )
        },
        0
    );
    let held = HeldScan { handle, release };
    // A withheld skip is refused and is not recorded.
    let shared = CString::new("/Users/Shared").unwrap();
    assert_eq!(unsafe { diskscan_scan_skip(handle, shared.as_ptr()) }, -5);
    // Wait until the checkpoint is durable, then cancel so the snapshot stays.
    let started = std::time::Instant::now();
    let mut ready = false;
    while started.elapsed() < std::time::Duration::from_secs(5) {
        if db.exists() {
            if let Ok(conn) = rusqlite::Connection::open(db) {
                let n: i64 = conn
                    .query_row(
                        "select count(*) from scan_runs where resume_json is not null",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap_or(0);
                if n > 0 {
                    ready = true;
                    break;
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(ready, "checkpoint was not written before cancel");
    unsafe { diskscan_scan_cancel(handle) };
    held.release.store(true, Ordering::SeqCst);
    let mut stats = DiskStats::default();
    assert_eq!(unsafe { diskscan_scan_wait(handle, &mut stats) }, 0);
    drop(held);
    stats
}

#[test]
fn cancelled_checkpoint_is_readable_and_not_queryable() {
    let dir = scratch("cancel");
    let root = dir.join("tree");
    fs::create_dir(&root).unwrap();
    fs::create_dir(root.join("keep")).unwrap();
    fs::write(root.join("keep/a.txt"), b"abcd").unwrap();
    for i in 0..800 {
        fs::write(root.join(format!("f{i}")), b"x").unwrap();
    }
    let db = dir.join("index.sqlite3");
    let stats = persist_cancel(&root, &db);
    assert_eq!(stats.persisted, 0);
    assert_eq!(stats.snapshot_id, 0);
    assert_eq!(stats.complete, 0);

    let db_c = CString::new(db.to_str().unwrap()).unwrap();
    let root_c = CString::new(root.to_str().unwrap()).unwrap();
    let mut found = DiskCheckpoint::default();
    let mut root_buf = [0 as std::ffi::c_char; 1024];
    assert_eq!(
        unsafe {
            diskscan_checkpoint_lookup(
                db_c.as_ptr(),
                root_c.as_ptr(),
                &mut found,
                root_buf.as_mut_ptr(),
                root_buf.len(),
            )
        },
        0
    );
    assert_eq!(found.incomplete, 1);
    assert_eq!(found.blocked, 0);
    assert!(found.run_id > 0);
    assert!(found.snapshot_id > 0);

    let query = DiskQueryOptions {
        db_path: db_c.as_ptr(),
        root: root_c.as_ptr(),
        snapshot_id: found.snapshot_id,
        ..DiskQueryOptions::default()
    };
    let mut total = 0u64;
    let mut seen = 0u64;
    assert_eq!(
        unsafe {
            diskscan_query_entries(
                &query,
                Some(count_batch),
                &mut seen as *mut u64 as *mut c_void,
                &mut total,
            )
        },
        -1
    );

    let mut rows = 0u64;
    let mut incomplete = 0i32;
    let mut delivered = 0u64;
    assert_eq!(
        unsafe {
            diskscan_checkpoint_entries(
                db_c.as_ptr(),
                found.run_id,
                0,
                Some(count_batch),
                &mut delivered as *mut u64 as *mut c_void,
                &mut rows,
                &mut incomplete,
            )
        },
        0
    );
    assert_eq!(incomplete, 1);
    assert!(rows > 0);
    assert_eq!(delivered, rows);

    let mut folders = (0u64, false);
    let mut folder_incomplete = 0i32;
    let mut visible = 0u32;
    assert_eq!(
        unsafe {
            diskscan_checkpoint_folders(
                db_c.as_ptr(),
                found.run_id,
                0,
                Some(count_folder_birth),
                &mut folders as *mut (u64, bool) as *mut c_void,
                &mut visible,
                &mut folder_incomplete,
            )
        },
        0
    );
    assert_eq!(folder_incomplete, 1);
    assert!(visible > 0);
    assert!(folders.0 > 0);
    assert!(
        folders.1,
        "incomplete folder rows must keep directory birth times"
    );

    // Discard is refused once the run has finished.
    assert_eq!(
        unsafe { diskscan_checkpoint_discard(db_c.as_ptr(), found.run_id) },
        -4
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn resume_seals_and_cli_db_stores_folder_totals() {
    let dir = scratch("resume");
    let root = dir.join("tree");
    fs::create_dir(&root).unwrap();
    fs::create_dir(root.join("keep")).unwrap();
    fs::write(root.join("keep/a.txt"), b"abcd").unwrap();
    for i in 0..800 {
        fs::write(root.join(format!("f{i}")), b"x").unwrap();
    }
    let db = dir.join("index.sqlite3");
    let stats = persist_cancel(&root, &db);
    assert_eq!(stats.persisted, 0);

    let db_c = CString::new(db.to_str().unwrap()).unwrap();
    let root_c = CString::new(root.to_str().unwrap()).unwrap();
    let mut found = DiskCheckpoint::default();
    let mut root_buf = [0 as std::ffi::c_char; 1024];
    assert_eq!(
        unsafe {
            diskscan_checkpoint_lookup(
                db_c.as_ptr(),
                std::ptr::null(),
                &mut found,
                root_buf.as_mut_ptr(),
                root_buf.len(),
            )
        },
        0
    );
    let container = CString::new("ckpt").unwrap();
    let opts = DiskOptions {
        root: root_c.as_ptr(),
        threads: 2,
        prune_mounts: 1,
        db_path: db_c.as_ptr(),
        container_id: container.as_ptr(),
        floor_bytes: 0,
        full_keep: 1,
        tail_cap: 1,
    };
    let wrong = DiskOptions {
        floor_bytes: 2048,
        ..opts
    };
    let mut refused = std::ptr::null_mut();
    assert_eq!(
        unsafe {
            diskscan_resume_start(
                &wrong,
                found.run_id,
                Some(count_batch),
                std::ptr::null_mut(),
                &mut refused,
            )
        },
        -5
    );
    assert!(refused.is_null());
    let wrong_container = std::process::Command::new(env!("CARGO_BIN_EXE_diskscan-cli"))
        .args([
            root.to_str().unwrap(),
            "--quiet",
            "--db",
            db.to_str().unwrap(),
            "--container",
            "other",
            "--resume",
        ])
        .status()
        .unwrap();
    assert!(!wrong_container.success());
    let mut seen = 0u64;
    let mut handle = std::ptr::null_mut();
    assert_eq!(
        unsafe {
            diskscan_resume_start(
                &opts,
                found.run_id,
                Some(count_batch),
                &mut seen as *mut u64 as *mut c_void,
                &mut handle,
            )
        },
        0
    );
    let mut resumed = DiskStats::default();
    assert_eq!(unsafe { diskscan_scan_wait(handle, &mut resumed) }, 0);
    unsafe { diskscan_scan_free(handle) };
    assert_eq!(resumed.complete, 1);
    assert_eq!(resumed.persisted, 1);

    let cli_db = dir.join("cli.sqlite3");
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_diskscan-cli"))
        .args([
            root.to_str().unwrap(),
            "--threads",
            "2",
            "--quiet",
            "--db",
            cli_db.to_str().unwrap(),
            "--container",
            "cli",
        ])
        .status()
        .unwrap();
    assert!(status.success());
    let conn = rusqlite::Connection::open(&cli_db).unwrap();
    let keep: i64 = conn
        .query_row(
            "select folder_logical from entries where kind='dir' and raw_path=?1",
            [root.join("keep").as_os_str().as_encoded_bytes()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(keep, 4, "CLI --db seal must store folder totals");
    let payload: String = conn
        .query_row("select payload_json from rollup_cache", [], |r| r.get(0))
        .unwrap();
    assert!(
        payload.contains(root.to_str().unwrap()),
        "CLI --db seal must store root_total: {payload}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_cli_resumes_a_cancelled_scan_and_seals_it() {
    let dir = scratch("cli-resume");
    let root = dir.join("tree");
    fs::create_dir_all(root.join("keep")).unwrap();
    fs::write(root.join("keep/a.txt"), b"abcd").unwrap();
    for i in 0..800 {
        fs::write(root.join(format!("f{i}")), b"x").unwrap();
    }
    let db = dir.join("index.sqlite3");
    assert_eq!(persist_cancel(&root, &db).persisted, 0);

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_diskscan-cli"))
        .args([
            root.to_str().unwrap(),
            "--quiet",
            "--db",
            db.to_str().unwrap(),
            "--container",
            "ckpt",
            "--resume",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let conn = rusqlite::Connection::open(&db).unwrap();
    let (runs, status, complete): (i64, String, i64) = conn
        .query_row(
            "select (select count(*) from scan_runs), r.status, s.complete
             from scan_runs r join snapshots s on s.run_id = r.id",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!((runs, status.as_str(), complete), (1, "complete", 1));
    let keep: i64 = conn
        .query_row(
            "select folder_logical from entries where kind='dir' and raw_path=?1",
            [root.join("keep").as_os_str().as_encoded_bytes()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(keep, 4);
    let _ = fs::remove_dir_all(&dir);
}

extern "C" fn keep_paths(entries: *const DiskEntry, n: usize, user: *mut c_void) -> i32 {
    let paths = unsafe { &mut *(user as *mut Vec<String>) };
    for i in 0..n {
        let entry = unsafe { &*entries.add(i) };
        let bytes =
            unsafe { std::slice::from_raw_parts(entry.path as *const u8, entry.path_len as usize) };
        paths.push(String::from_utf8_lossy(bytes).into_owned());
    }
    0
}

/// The stored row count and every path both incomplete reads stream.
fn read_incomplete(db: &std::path::Path, run: i64) -> (u64, Vec<String>) {
    let db_c = CString::new(db.to_str().unwrap()).unwrap();
    let (mut total, mut visible, mut incomplete) = (0u64, 0u32, 0i32);
    let mut paths: Vec<String> = Vec::new();
    let user = &mut paths as *mut Vec<String> as *mut c_void;
    let entries = unsafe {
        diskscan_checkpoint_entries(
            db_c.as_ptr(),
            run,
            0,
            Some(keep_paths),
            user,
            &mut total,
            &mut incomplete,
        )
    };
    let folders = unsafe {
        diskscan_checkpoint_folders(
            db_c.as_ptr(),
            run,
            0,
            Some(keep_paths),
            user,
            &mut visible,
            &mut incomplete,
        )
    };
    assert_eq!((entries, folders, incomplete), (0, 0, 1));
    paths.sort();
    (total, paths)
}

#[test]
fn incomplete_reads_omit_another_users_rows() {
    let dir = scratch("hidden-read");
    let root = dir.join("tree");
    fs::create_dir_all(root.join("keep")).unwrap();
    for i in 0..800 {
        fs::write(root.join(format!("f{i}")), b"x").unwrap();
    }
    let db = dir.join("index.sqlite3");
    persist_cancel(&root, &db);
    let conn = rusqlite::Connection::open(&db).unwrap();
    let run: i64 = conn
        .query_row("select id from scan_runs", [], |r| r.get(0))
        .unwrap();
    let before = read_incomplete(&db, run);
    assert!(
        before.0 > 0 && !before.1.is_empty(),
        "nothing to read: {before:?}"
    );

    // Rows the scan never writes, to check the reads filter on their own.
    conn.execute_batch(
        "create temp table other as select * from entries where kind='dir' limit 1;
         update other set path='/Users/diskdiff-other/private',
                          raw_path=cast('/Users/diskdiff-other/private' as blob);
         insert into entries select * from other;
         update other set path='/Users/diskdiff-other/private.bin', kind='file',
                          raw_path=cast('/Users/diskdiff-other/private.bin' as blob);
         insert into entries select * from other;",
    )
    .unwrap();
    conn.execute(
        "insert into cp_dir(run_id, path, state)
         values(?1, cast('/Users/diskdiff-other/private' as blob), 'open')",
        [run],
    )
    .unwrap();
    let (total, paths) = read_incomplete(&db, run);
    assert_eq!(total, before.0, "another user's row was counted");
    assert!(
        paths.iter().all(|path| !path.contains("diskdiff-other")),
        "{paths:?}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cli_without_db_stays_in_memory() {
    let dir = scratch("plain");
    fs::write(dir.join("f"), b"hello").unwrap();
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_diskscan-cli"))
        .args([dir.to_str().unwrap(), "--quiet"])
        .status()
        .unwrap();
    assert!(status.success());
    assert!(!dir.join("index.sqlite3").exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_second_start_of_a_running_container_is_refused() {
    let dir = scratch("second");
    let root = dir.join("tree");
    fs::create_dir(&root).unwrap();
    for i in 0..800 {
        fs::write(root.join(format!("f{i}")), b"x").unwrap();
    }
    let db = dir.join("index.sqlite3");
    let root_c = CString::new(root.to_str().unwrap()).unwrap();
    let db_c = CString::new(db.to_str().unwrap()).unwrap();
    let container = CString::new("ckpt").unwrap();
    let opts = DiskOptions {
        root: root_c.as_ptr(),
        threads: 2,
        prune_mounts: 1,
        db_path: db_c.as_ptr(),
        container_id: container.as_ptr(),
        floor_bytes: 0,
        full_keep: 0,
        tail_cap: 0,
    };
    let release = Arc::new(AtomicBool::new(false));
    let user = Arc::as_ptr(&release) as *mut c_void;
    let mut first = std::ptr::null_mut();
    assert_eq!(
        unsafe { diskscan_scan_start(&opts, Some(hold_batch), user, &mut first) },
        0
    );
    let started = std::time::Instant::now();
    while started.elapsed() < std::time::Duration::from_secs(5) {
        let running: i64 = rusqlite::Connection::open(&db)
            .and_then(|c| {
                c.query_row(
                    "select count(*) from scan_runs where status='running'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap_or(0);
        if running == 1 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let mut second = std::ptr::null_mut();
    let refused = unsafe { diskscan_scan_start(&opts, Some(hold_batch), user, &mut second) };
    release.store(true, Ordering::SeqCst);
    let mut stats = DiskStats::default();
    assert_eq!(unsafe { diskscan_scan_wait(first, &mut stats) }, 0);
    unsafe { diskscan_scan_free(first) };
    assert_eq!(refused, -5);
    assert!(second.is_null());
}
