//! Cancel, then resume, must match an uninterrupted scan of the same fixture.

use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use diskscan::db::Store;
use diskscan::resume::{persist_checkpointed, resume_scan, ResumeError};
use diskscan::scan::ScanOptions;

#[path = "common/hfs_mount.rs"]
mod hfs_mount;
use hfs_mount::{assert_mounted, detach_fixture};

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tmp/engine-tests")
        .join(format!("resume-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

struct Hfs {
    image: PathBuf,
    mount: PathBuf,
}

impl Hfs {
    fn mount(name: &str) -> Self {
        let dir = scratch(name);
        let image = dir.join("vol.dmg");
        let mount = dir.join("mnt");
        fs::create_dir_all(&mount).unwrap();
        let status = Command::new("hdiutil")
            .args([
                "create", "-size", "32m", "-fs", "HFS+", "-volname", "DDResume", "-ov",
            ])
            .arg(&image)
            .status()
            .unwrap();
        assert!(status.success(), "hdiutil create");
        let status = Command::new("hdiutil")
            .args(["attach", "-nobrowse", "-mountpoint"])
            .arg(&mount)
            .arg(&image)
            .status()
            .unwrap();
        assert!(status.success(), "hdiutil attach");
        let volume = Self { image, mount };
        assert_mounted(&volume.mount);
        // HFS+ writes `.fseventsd` files after mount. Those files would make a
        // later uninterrupted scan disagree with the resumed scan.
        let events = volume.mount.join(".fseventsd");
        fs::create_dir_all(&events).unwrap();
        fs::write(events.join("no_log"), b"").unwrap();
        // Spotlight would otherwise add files while the test compares scans.
        fs::write(volume.mount.join(".metadata_never_index"), b"").unwrap();
        // fseventsd reads `no_log` when a volume mounts, so mount it again. Any log
        // from the first mount is then on disk before either scan.
        detach_fixture(&volume.mount).expect("detach fixture before remount");
        fs::create_dir_all(&volume.mount).unwrap();
        assert!(Command::new("hdiutil")
            .args(["attach", "-nobrowse", "-mountpoint"])
            .arg(&volume.mount)
            .arg(&volume.image)
            .status()
            .unwrap()
            .success());
        assert_mounted(&volume.mount);
        volume
    }
}

impl Drop for Hfs {
    fn drop(&mut self) {
        // Do not recursively remove a fixture directory if eject failed.
        match detach_fixture(&self.mount) {
            Ok(()) => {
                let _ = fs::remove_dir_all(self.image.parent().unwrap());
            }
            Err(err) => eprintln!("fixture cleanup: {err}"),
        }
    }
}

fn fixture(root: &Path) {
    fs::create_dir(root.join("keep")).unwrap();
    fs::create_dir(root.join("later")).unwrap();
    fs::write(root.join("top.txt"), b"top").unwrap();
    // Root listing sees this path before any child directory is walked.
    fs::write(root.join("early.bin"), b"early").unwrap();
    fs::hard_link(root.join("early.bin"), root.join("keep/early.bin")).unwrap();
    fs::write(root.join("keep/big.bin"), vec![b'z'; 2048]).unwrap();
    fs::hard_link(root.join("keep/big.bin"), root.join("later/big.bin")).unwrap();
    fs::write(root.join("keep/a.txt"), b"aaaa").unwrap();
    fs::write(root.join("later/b.txt"), b"bbbb").unwrap();
    fs::hard_link(root.join("keep/a.txt"), root.join("later/a-link.txt")).unwrap();
    fs::write(root.join("keep/._meta"), b"apple").unwrap();
    fs::hard_link(root.join("keep/._meta"), root.join("later/._meta")).unwrap();
    let odd = root.join(std::ffi::OsStr::from_bytes(b"odd-\xff"));
    fs::write(&odd, b"raw").unwrap();
    for i in 0..4000 {
        fs::write(root.join(format!("later/f{i}")), b"x").unwrap();
    }
}

fn opts(root: &Path) -> ScanOptions {
    ScanOptions {
        root: root.to_path_buf(),
        threads: 1,
        prune_mounts: true,
        slow_threshold_ms: 0,
    }
}

fn skip() -> Arc<Mutex<std::collections::HashSet<PathBuf>>> {
    Arc::new(Mutex::new(std::collections::HashSet::new()))
}

fn status(db: &Path, run_id: i64) -> String {
    rusqlite::Connection::open(db)
        .unwrap()
        .query_row("select status from scan_runs where id=?1", [run_id], |r| {
            r.get(0)
        })
        .unwrap()
}

fn completed_dirs(db: &Path, run_id: i64) -> i64 {
    rusqlite::Connection::open(db)
        .unwrap()
        .query_row(
            "select count(*) from cp_dir where run_id=?1 and state='completed'",
            [run_id],
            |r| r.get(0),
        )
        .unwrap_or(0)
}

#[test]
fn resume_while_running_is_refused() {
    let vol = Hfs::mount("running");
    fixture(&vol.mount);
    let db = vol.image.parent().unwrap().join("index.sqlite3");
    // Hold one directory, so the scan cannot finish before the refusal check.
    let hold = db.with_extension("hold");
    fs::write(&hold, b"1").unwrap();
    std::env::set_var("DISKSCAN_LIST_GATE", vol.mount.join("later"));
    std::env::set_var("DISKSCAN_LIST_HOLD", &hold);
    let cancel = Arc::new(AtomicBool::new(false));
    let scan_cancel = Arc::clone(&cancel);
    let root = vol.mount.clone();
    let db_scan = db.clone();
    let join = thread::spawn(move || {
        persist_checkpointed(
            &opts(&root),
            &db_scan,
            "c1",
            1024,
            scan_cancel,
            skip(),
            |_| {},
        )
    });
    let started = Instant::now();
    let mut run_id = 0;
    while started.elapsed() < Duration::from_secs(20) {
        if db.exists() {
            run_id = rusqlite::Connection::open(&db)
                .ok()
                .and_then(|conn| {
                    let _ = conn.busy_timeout(Duration::from_secs(2));
                    conn.query_row(
                        "select id from scan_runs where status='running' order by id desc limit 1",
                        [],
                        |r| r.get(0),
                    )
                    .ok()
                })
                .unwrap_or(0);
            if run_id != 0 {
                break;
            }
        }
        thread::sleep(Duration::from_millis(5));
    }
    if run_id == 0 {
        cancel.store(true, Ordering::SeqCst);
        let joined = join.join().unwrap();
        panic!(
            "scan never became running: db exists {} result {:?}",
            db.exists(),
            joined.as_ref().map(|r| (r.0.entries, r.2))
        );
    }
    let err = match resume_scan(
        &db,
        run_id,
        &opts(&vol.mount),
        1024,
        Arc::new(AtomicBool::new(false)),
        skip(),
        |_| {},
    ) {
        Err(err) => err,
        Ok(_) => panic!("running run must not resume"),
    };
    assert_eq!(err, ResumeError::StillRunning);
    cancel.store(true, Ordering::SeqCst);
    let _ = join.join().unwrap();
    std::env::remove_var("DISKSCAN_LIST_GATE");
    std::env::remove_var("DISKSCAN_LIST_HOLD");
}

#[test]
fn cancel_then_resume_matches_uninterrupted_scan() {
    let vol = Hfs::mount("match");
    fixture(&vol.mount);
    let db = vol.image.parent().unwrap().join("cancel.sqlite3");
    let full_db = vol.image.parent().unwrap().join("full.sqlite3");
    let cancel = Arc::new(AtomicBool::new(false));
    let scan_cancel = Arc::clone(&cancel);
    let root = vol.mount.clone();
    let db_scan = db.clone();
    let join = thread::spawn(move || {
        persist_checkpointed(
            &opts(&root),
            &db_scan,
            "resume",
            1024,
            scan_cancel,
            skip(),
            |_| thread::sleep(Duration::from_millis(1)),
        )
    });
    let started = Instant::now();
    let mut run_id = 0;
    while started.elapsed() < Duration::from_secs(20) {
        if db.exists() {
            run_id = rusqlite::Connection::open(&db)
                .ok()
                .and_then(|conn| {
                    let _ = conn.busy_timeout(Duration::from_secs(2));
                    conn.query_row(
                        "select id from scan_runs order by id desc limit 1",
                        [],
                        |r| r.get(0),
                    )
                    .ok()
                })
                .unwrap_or(0);
            if run_id != 0 && completed_dirs(&db, run_id) > 0 {
                break;
            }
        }
        thread::sleep(Duration::from_millis(5));
    }
    let saw_completed = run_id != 0 && completed_dirs(&db, run_id) > 0;
    cancel.store(true, Ordering::SeqCst);
    let (partial, _, run_id) = join.join().unwrap().expect("scan");
    if !saw_completed {
        panic!(
            "no directory completed before cancel; status={} usable={:?} complete={} entries={}",
            status(&db, run_id),
            Store::open(&db).unwrap().checkpoint_usable(run_id),
            partial.complete,
            partial.entries
        );
    }
    let _ = partial;
    assert_eq!(status(&db, run_id), "cancelled");
    let store = Store::open(&db).unwrap();
    assert!(store.checkpoint_usable(run_id).unwrap());

    let (resumed, resumed_tree) = resume_scan(
        &db,
        run_id,
        &opts(&vol.mount),
        1024,
        Arc::new(AtomicBool::new(false)),
        skip(),
        |_| {},
    )
    .expect("resume");
    assert!(resumed.complete, "clean resume should seal");

    let (full, full_tree, _) = persist_checkpointed(
        &opts(&vol.mount),
        &full_db,
        "full",
        1024,
        Arc::new(AtomicBool::new(false)),
        skip(),
        |_| {},
    )
    .expect("full");
    // Compared before the totals, so that a difference names its folder.
    assert_eq!(
        entry_paths(&db, run_id),
        entry_paths(&full_db, latest_run(&full_db))
    );
    assert_eq!(
        files_per_folder(&db, run_id),
        files_per_folder(&full_db, latest_run(&full_db))
    );
    assert_eq!(resumed.entries, full.entries);
    assert_eq!(resumed.files, full.files);
    assert_eq!(resumed.dirs, full.dirs);
    assert_eq!(resumed.logical_bytes, full.logical_bytes);
    assert_eq!(resumed.ondisk_bytes, full.ondisk_bytes);
    assert_eq!(resumed.ondisk_deduped, full.ondisk_deduped);
    assert_eq!(resumed.hardlinks_deduped, full.hardlinks_deduped);
    assert_eq!(
        resumed_tree.root_total().entry.size_logical,
        full_tree.root_total().entry.size_logical
    );
    assert_eq!(
        resumed_tree.root_total().entry.size_ondisk,
        full_tree.root_total().entry.size_ondisk
    );
    assert_eq!(
        rollup_ondisk(&db, run_id),
        rollup_ondisk(&full_db, latest_run(&full_db))
    );
}

fn latest_run(db: &Path) -> i64 {
    rusqlite::Connection::open(db)
        .unwrap()
        .query_row(
            "select id from scan_runs order by id desc limit 1",
            [],
            |r| r.get(0),
        )
        .unwrap()
}

fn snapshot_of(db: &Path, run_id: i64) -> i64 {
    rusqlite::Connection::open(db)
        .unwrap()
        .query_row("select id from snapshots where run_id=?1", [run_id], |r| {
            r.get(0)
        })
        .unwrap()
}

fn entry_paths(db: &Path, run_id: i64) -> Vec<Vec<u8>> {
    let snap = snapshot_of(db, run_id);
    let conn = rusqlite::Connection::open(db).unwrap();
    let mut stmt = conn
        .prepare("select raw_path from entries where snapshot_id=?1 and raw_path is not null order by raw_path")
        .unwrap();
    let rows = stmt.query_map([snap], |r| r.get(0)).unwrap();
    rows.map(|r| r.unwrap()).collect()
}

fn files_per_folder(db: &Path, run_id: i64) -> Vec<(String, i64)> {
    let snap = snapshot_of(db, run_id);
    let conn = rusqlite::Connection::open(db).unwrap();
    let mut stmt = conn
        .prepare(
            "select cast(parent_path as text), sum(file_count) from small_file_rollups
             where snapshot_id=?1 group by parent_path order by parent_path",
        )
        .unwrap();
    let rows = stmt
        .query_map([snap], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    rows.map(Result::unwrap).collect()
}

fn rollup_ondisk(db: &Path, run_id: i64) -> i64 {
    let snap = snapshot_of(db, run_id);
    rusqlite::Connection::open(db)
        .unwrap()
        .query_row(
            "select coalesce(sum(total_ondisk), 0) from small_file_rollups where snapshot_id=?1",
            [snap],
            |r| r.get(0),
        )
        .unwrap()
}
