//! Resume refusal, replacement, symlink roots, and withheld trees.

use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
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
        .join(format!("resume-case-{name}-{}", std::process::id()));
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
        assert!(Command::new("hdiutil")
            .args(["create", "-size", "32m", "-fs", "HFS+", "-volname", "DDCase", "-ov"])
            .arg(&image)
            .status()
            .unwrap()
            .success());
        assert!(Command::new("hdiutil")
            .args(["attach", "-nobrowse", "-mountpoint"])
            .arg(&mount)
            .arg(&image)
            .status()
            .unwrap()
            .success());
        let volume = Self { image, mount };
        assert_mounted(&volume.mount);
        freeze_events(&volume.mount);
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

// HFS+ adds `.fseventsd` files after mount, so a later full scan would not match.
fn freeze_events(mount: &Path) {
    let dir = mount.join(".fseventsd");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("no_log"), b"").unwrap();
    fs::write(mount.join(".metadata_never_index"), b"").unwrap();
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

fn fill(root: &Path) {
    fs::create_dir(root.join("keep")).unwrap();
    fs::create_dir(root.join("later")).unwrap();
    fs::write(root.join("keep/a.txt"), b"aaaa").unwrap();
    for i in 0..2500 {
        fs::write(root.join(format!("later/f{i}")), b"x").unwrap();
    }
}

fn opts(root: &Path, prune: bool) -> ScanOptions {
    ScanOptions {
        root: root.to_path_buf(),
        threads: 1,
        prune_mounts: prune,
        slow_threshold_ms: 0,
    }
}

fn skip() -> Arc<Mutex<std::collections::HashSet<PathBuf>>> {
    Arc::new(Mutex::new(std::collections::HashSet::new()))
}

fn wait_completed(db: &Path) -> i64 {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(20) {
        if db.exists() {
            let run_id = rusqlite::Connection::open(db)
                .ok()
                .and_then(|conn| {
                    conn.query_row(
                        "select id from scan_runs order by id desc limit 1",
                        [],
                        |r| r.get(0),
                    )
                    .ok()
                })
                .unwrap_or(0);
            let done: i64 = rusqlite::Connection::open(db)
                .ok()
                .and_then(|conn| {
                    conn.query_row(
                        "select count(*) from cp_dir where run_id=?1 and state='completed'",
                        [run_id],
                        |r| r.get(0),
                    )
                    .ok()
                })
                .unwrap_or(0);
            if run_id != 0 && done > 0 {
                return run_id;
            }
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!("no completed directory");
}

fn cancel_when_checkpointed(root: &Path, db: &Path) -> i64 {
    let cancel = Arc::new(AtomicBool::new(false));
    let scan_cancel = Arc::clone(&cancel);
    let root_scan = root.to_path_buf();
    let db_scan = db.to_path_buf();
    let join = thread::spawn(move || {
        persist_checkpointed(
            &opts(&root_scan, true),
            &db_scan,
            "case",
            1024,
            scan_cancel,
            skip(),
            |_| {},
        )
    });
    let started = Instant::now();
    let mut run_id = 0;
    let mut usable = false;
    while started.elapsed() < Duration::from_secs(20) && !join.is_finished() {
        if db.exists() {
            run_id = rusqlite::Connection::open(db)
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
            usable = run_id != 0
                && Store::open(db)
                    .ok()
                    .and_then(|store| store.checkpoint_usable(run_id).ok())
                    .unwrap_or(false);
            if usable {
                break;
            }
        }
        thread::sleep(Duration::from_millis(1));
    }
    if !usable || join.is_finished() {
        cancel.store(true, Ordering::SeqCst);
        let joined = join.join().unwrap();
        panic!(
            "withheld scan finished before a checkpoint: run={} usable={} elapsed_ms={} result={:?}",
            run_id,
            usable,
            started.elapsed().as_millis(),
            joined.as_ref().map(|r| (r.0.entries, r.0.complete, r.2))
        );
    }
    cancel.store(true, Ordering::SeqCst);
    let (stats, _, finished_run) = join.join().unwrap().expect("scan");
    assert_eq!(finished_run, run_id);
    assert!(!stats.complete);
    assert_eq!(status(db, run_id), "cancelled");
    assert!(Store::open(db).unwrap().checkpoint_usable(run_id).unwrap());
    run_id
}

fn cancel_after_checkpoint(root: &Path, db: &Path, prune: bool) -> i64 {
    let cancel = Arc::new(AtomicBool::new(false));
    let scan_cancel = Arc::clone(&cancel);
    let root_scan = root.to_path_buf();
    let db_scan = db.to_path_buf();
    let join = thread::spawn(move || {
        persist_checkpointed(
            &opts(&root_scan, prune),
            &db_scan,
            "case",
            1024,
            scan_cancel,
            skip(),
            |_| thread::sleep(Duration::from_millis(1)),
        )
    });
    let run_id = wait_completed(db);
    cancel.store(true, Ordering::SeqCst);
    let _ = join.join().unwrap().expect("scan");
    run_id
}

fn wait_dir_state(db: &Path, suffix: &[u8], state: &str) -> i64 {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(20) {
        if db.exists() {
            let run_id = rusqlite::Connection::open(db)
                .ok()
                .and_then(|conn| {
                    conn.query_row(
                        "select id from scan_runs order by id desc limit 1",
                        [],
                        |r| r.get(0),
                    )
                    .ok()
                })
                .unwrap_or(0);
            let found = run_id != 0
                && rusqlite::Connection::open(db)
                    .ok()
                    .map(|conn| {
                        let mut stmt = conn
                            .prepare("select path from cp_dir where run_id=?1 and state=?2")
                            .unwrap();
                        let paths: Vec<Vec<u8>> = stmt
                            .query_map(rusqlite::params![run_id, state], |r| r.get::<_, Vec<u8>>(0))
                            .unwrap()
                            .flatten()
                            .collect();
                        paths.iter().any(|path| path.ends_with(suffix))
                    })
                    .unwrap_or(false);
            if found {
                return run_id;
            }
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!("directory state {state} was not stored");
}

fn status(db: &Path, run_id: i64) -> String {
    rusqlite::Connection::open(db)
        .unwrap()
        .query_row("select status from scan_runs where id=?1", [run_id], |r| {
            r.get(0)
        })
        .unwrap()
}

#[test]
fn identity_mismatch_leaves_the_checkpoint() {
    let vol = Hfs::mount("mismatch");
    fill(&vol.mount);
    let db = vol.image.parent().unwrap().join("index.sqlite3");
    let run_id = cancel_after_checkpoint(&vol.mount, &db, true);
    let err = match resume_scan(
        &db,
        run_id,
        &opts(&vol.mount, true),
        2048,
        Arc::new(AtomicBool::new(false)),
        skip(),
        |_| {},
    ) {
        Err(err) => err,
        Ok(_) => panic!("floor mismatch must refuse resume"),
    };
    assert_eq!(err, ResumeError::Refused);
    assert_eq!(status(&db, run_id), "cancelled");
    assert!(Store::open(&db).unwrap().checkpoint_usable(run_id).unwrap());
}

#[test]
fn replaced_completed_directory_is_counted_once() {
    let vol = Hfs::mount("replace");
    fill(&vol.mount);
    let db = vol.image.parent().unwrap().join("index.sqlite3");
    let full_db = vol.image.parent().unwrap().join("full.sqlite3");
    let run_id = cancel_after_checkpoint(&vol.mount, &db, true);
    let completed: Vec<u8> = rusqlite::Connection::open(&db)
        .unwrap()
        .query_row(
            "select path from cp_dir where run_id=?1 and state='completed' limit 1",
            [run_id],
            |r| r.get(0),
        )
        .unwrap();
    let path = PathBuf::from(std::ffi::OsStr::from_bytes(&completed));
    fs::rename(&path, vol.mount.join("keep-old")).unwrap();
    fs::create_dir(&path).unwrap();
    fs::write(path.join("new.txt"), b"new").unwrap();
    let (resumed, _) = resume_scan(
        &db,
        run_id,
        &opts(&vol.mount, true),
        1024,
        Arc::new(AtomicBool::new(false)),
        skip(),
        |_| {},
    )
    .expect("resume");
    assert!(resumed.complete);
    let (full, _, _) = persist_checkpointed(
        &opts(&vol.mount, true),
        &full_db,
        "full",
        1024,
        Arc::new(AtomicBool::new(false)),
        skip(),
        |_| {},
    )
    .unwrap();
    assert_eq!(resumed.entries, full.entries);
    assert_eq!(resumed.logical_bytes, full.logical_bytes);
    assert_eq!(resumed.ondisk_deduped, full.ondisk_deduped);
}

#[test]
fn symlink_root_resumes_like_a_fresh_scan() {
    let vol = Hfs::mount("symlink");
    fill(&vol.mount);
    let link = vol.image.parent().unwrap().join("root-link");
    std::os::unix::fs::symlink(&vol.mount, &link).unwrap();
    let db = vol.image.parent().unwrap().join("index.sqlite3");
    let full_db = vol.image.parent().unwrap().join("full.sqlite3");
    let run_id = cancel_after_checkpoint(&link, &db, true);
    let (resumed, _) = resume_scan(
        &db,
        run_id,
        &opts(&link, true),
        1024,
        Arc::new(AtomicBool::new(false)),
        skip(),
        |_| {},
    )
    .expect("resume");
    let (full, _, _) = persist_checkpointed(
        &opts(&link, true),
        &full_db,
        "full",
        1024,
        Arc::new(AtomicBool::new(false)),
        skip(),
        |_| {},
    )
    .unwrap();
    assert!(resumed.complete);
    assert_eq!(resumed.entries, full.entries);
    assert_eq!(resumed.logical_bytes, full.logical_bytes);
}

struct SharedFixture(PathBuf);

impl Drop for SharedFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn withheld_fill(root: &Path) {
    fs::create_dir(root.join("hidden")).unwrap();
    for i in 0..4000 {
        let first = root.join(format!("hidden/a{i}"));
        let second = root.join(format!("hidden/b{i}"));
        fs::write(&first, b"h").unwrap();
        fs::hard_link(&first, &second).unwrap();
    }
}

#[test]
fn withheld_tree_resumes_with_the_same_hidden_counts() {
    let shared = SharedFixture(PathBuf::from(format!(
        "/Users/Shared/diskdiff-resume-{}",
        std::process::id()
    )));
    let _ = fs::remove_dir_all(&shared.0);
    fs::create_dir_all(&shared.0).unwrap();
    withheld_fill(&shared.0);
    let link_dir = scratch("withheld");
    let link = link_dir.join("root");
    std::os::unix::fs::symlink(&shared.0, &link).unwrap();
    let db = link_dir.join("index.sqlite3");
    let full_db = link_dir.join("full.sqlite3");
    let run_id = cancel_when_checkpointed(&link, &db);
    let (resumed, _) = resume_scan(
        &db,
        run_id,
        &opts(&link, true),
        1024,
        Arc::new(AtomicBool::new(false)),
        skip(),
        |_| {},
    )
    .expect("resume");
    let (full, _, _) = persist_checkpointed(
        &opts(&link, true),
        &full_db,
        "full",
        1024,
        Arc::new(AtomicBool::new(false)),
        skip(),
        |_| {},
    )
    .unwrap();
    let _ = fs::remove_dir_all(&link_dir);
    assert!(resumed.complete);
    assert_eq!(resumed.entries, full.entries);
    assert_eq!(resumed.files, full.files);
    assert_eq!(resumed.dirs, full.dirs);
    assert_eq!(resumed.logical_bytes, full.logical_bytes);
    assert_eq!(resumed.ondisk_bytes, full.ondisk_bytes);
    assert_eq!(resumed.ondisk_deduped, full.ondisk_deduped);
    assert_eq!(resumed.hardlinks_deduped, full.hardlinks_deduped);
}

#[test]
fn restored_skip_is_not_counted_again() {
    let vol = Hfs::mount("skip");
    fill(&vol.mount);
    let db = vol.image.parent().unwrap().join("index.sqlite3");
    let skips = skip();
    skips.lock().unwrap().insert(vol.mount.join("later"));
    let cancel = Arc::new(AtomicBool::new(false));
    let scan_cancel = Arc::clone(&cancel);
    let root = vol.mount.clone();
    let db_scan = db.clone();
    let scan_skips = Arc::clone(&skips);
    let join = thread::spawn(move || {
        persist_checkpointed(
            &opts(&root, true),
            &db_scan,
            "case",
            1024,
            scan_cancel,
            scan_skips,
            |_| thread::sleep(Duration::from_millis(1)),
        )
    });
    let run_id = wait_dir_state(&db, b"/later", "skipped");
    cancel.store(true, Ordering::SeqCst);
    let (partial, _, _) = join.join().unwrap().expect("scan");
    assert_eq!(partial.skipped_dirs, 1);
    let (resumed, _) = resume_scan(
        &db,
        run_id,
        &opts(&vol.mount, true),
        1024,
        Arc::new(AtomicBool::new(false)),
        skip(),
        |_| {},
    )
    .expect("resume");
    assert!(!resumed.complete);
    assert_eq!(resumed.skipped_dirs, 1);
    assert_eq!(resumed.files, partial.files);
}

#[test]
fn resume_of_an_unreadable_tree_stays_incomplete() {
    let vol = Hfs::mount("unreadable");
    fill(&vol.mount);
    let locked = vol.mount.join("locked");
    fs::create_dir(&locked).unwrap();
    fs::write(locked.join("x"), b"x").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let db = vol.image.parent().unwrap().join("index.sqlite3");
    let run_id = cancel_after_checkpoint(&vol.mount, &db, true);
    let (resumed, _) = resume_scan(
        &db,
        run_id,
        &opts(&vol.mount, true),
        1024,
        Arc::new(AtomicBool::new(false)),
        skip(),
        |_| {},
    )
    .expect("resume");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!resumed.complete);
    assert!(resumed.unreadable > 0);
}
