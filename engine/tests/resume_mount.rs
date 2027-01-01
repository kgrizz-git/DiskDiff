//! Mount pruning across cancel and resume.

use std::fs;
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
        .join(format!("resume-mount-{name}-{}", std::process::id()));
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
            .args(["create", "-size", "32m", "-fs", "HFS+", "-volname", "DDMount", "-ov"])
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
    // Spotlight would otherwise add files while the test compares scans.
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

fn cancel_after_checkpoint(root: &Path, db: &Path) -> i64 {
    let cancel = Arc::new(AtomicBool::new(false));
    let scan_cancel = Arc::clone(&cancel);
    let root_scan = root.to_path_buf();
    let db_scan = db.to_path_buf();
    let join = thread::spawn(move || {
        persist_checkpointed(
            &opts(&root_scan),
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

/// Move an image to another mount point and keep its guard pointed at it.
fn remount(volume: &mut Hfs, to: &Path) {
    detach_fixture(&volume.mount).expect("detach fixture before moving mount");
    assert!(Command::new("hdiutil")
        .args(["attach", "-nobrowse", "-mountpoint"])
        .arg(to)
        .arg(&volume.image)
        .status()
        .unwrap()
        .success());
    // Recorded first, so the volume is detached even if the next step panics.
    volume.mount = to.to_path_buf();
    assert_mounted(to);
    freeze_events(to);
}

fn detach(path: &Path) {
    detach_fixture(path).expect("detach nested fixture");
}

#[test]
fn mount_under_the_scan_root_survives_resume() {
    let vol = Hfs::mount("root");
    fill(&vol.mount);
    let mut nested = Hfs::mount("root-nested");
    fs::write(nested.mount.join("inside.txt"), b"mounted").unwrap();
    let point = vol.mount.join("mnt");
    fs::create_dir(&point).unwrap();
    remount(&mut nested, &point);
    let db = vol.image.parent().unwrap().join("index.sqlite3");
    let full_db = vol.image.parent().unwrap().join("full.sqlite3");
    let run_id = cancel_after_checkpoint(&vol.mount, &db);
    let (resumed, _) = resume_scan(
        &db,
        run_id,
        &opts(&vol.mount),
        1024,
        Arc::new(AtomicBool::new(false)),
        skip(),
        |_| {},
    )
    .expect("resume");
    let (full, _, _) = persist_checkpointed(
        &opts(&vol.mount),
        &full_db,
        "full",
        1024,
        Arc::new(AtomicBool::new(false)),
        skip(),
        |_| {},
    )
    .unwrap();
    detach(&point);
    assert!(resumed.complete);
    assert_eq!(resumed.mount_boundaries, full.mount_boundaries);
    assert_eq!(resumed.entries, full.entries);
    assert_eq!(resumed.ondisk_deduped, full.ondisk_deduped);
}

#[test]
fn mount_under_a_completed_directory_survives_resume() {
    let vol = Hfs::mount("kept");
    fill(&vol.mount);
    let mut nested = Hfs::mount("kept-nested");
    fs::write(nested.mount.join("inside.txt"), b"mounted").unwrap();
    let point = vol.mount.join("keep/mnt");
    fs::create_dir(&point).unwrap();
    remount(&mut nested, &point);
    let db = vol.image.parent().unwrap().join("index.sqlite3");
    let full_db = vol.image.parent().unwrap().join("full.sqlite3");
    let cancel = Arc::new(AtomicBool::new(false));
    let scan_cancel = Arc::clone(&cancel);
    let root = vol.mount.clone();
    let db_scan = db.clone();
    let join = thread::spawn(move || {
        persist_checkpointed(
            &opts(&root),
            &db_scan,
            "case",
            1024,
            scan_cancel,
            skip(),
            |_| thread::sleep(Duration::from_millis(1)),
        )
    });
    let run_id = wait_dir_state(&db, b"/keep", "completed");
    cancel.store(true, Ordering::SeqCst);
    let _ = join.join().unwrap().expect("scan");
    let (resumed, _) = resume_scan(
        &db,
        run_id,
        &opts(&vol.mount),
        1024,
        Arc::new(AtomicBool::new(false)),
        skip(),
        |_| {},
    )
    .expect("resume");
    let (full, _, _) = persist_checkpointed(
        &opts(&vol.mount),
        &full_db,
        "full",
        1024,
        Arc::new(AtomicBool::new(false)),
        skip(),
        |_| {},
    )
    .unwrap();
    detach(&point);
    assert!(resumed.complete);
    assert_eq!(resumed.mount_boundaries, full.mount_boundaries);
    assert_eq!(resumed.dirs, full.dirs);
    assert_eq!(resumed.entries, full.entries);
    assert_eq!(resumed.ondisk_deduped, full.ondisk_deduped);
}

#[test]
fn new_mount_under_a_completed_directory_refuses_resume() {
    let vol = Hfs::mount("new");
    fill(&vol.mount);
    let db = vol.image.parent().unwrap().join("index.sqlite3");
    let cancel = Arc::new(AtomicBool::new(false));
    let scan_cancel = Arc::clone(&cancel);
    let root = vol.mount.clone();
    let db_scan = db.clone();
    let join = thread::spawn(move || {
        persist_checkpointed(
            &opts(&root),
            &db_scan,
            "case",
            1024,
            scan_cancel,
            skip(),
            |_| thread::sleep(Duration::from_millis(1)),
        )
    });
    let run_id = wait_dir_state(&db, b"/keep", "completed");
    cancel.store(true, Ordering::SeqCst);
    let _ = join.join().unwrap().expect("scan");
    let mut nested = Hfs::mount("new-nested");
    let point = vol.mount.join("keep/mnt");
    fs::create_dir(&point).unwrap();
    remount(&mut nested, &point);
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
        Ok(_) => panic!("new mount under a completed directory must refuse resume"),
    };
    detach(&point);
    assert_eq!(err, ResumeError::Refused);
    assert!(Store::open(&db).unwrap().checkpoint_usable(run_id).unwrap());
}

#[test]
fn an_ejected_mount_under_a_completed_directory_refuses_resume() {
    let vol = Hfs::mount("eject");
    fill(&vol.mount);
    let mut nested = Hfs::mount("eject-nested");
    let point = vol.mount.join("keep/mnt");
    fs::create_dir(&point).unwrap();
    remount(&mut nested, &point);
    let db = vol.image.parent().unwrap().join("index.sqlite3");
    let cancel = Arc::new(AtomicBool::new(false));
    let scan_cancel = Arc::clone(&cancel);
    let root = vol.mount.clone();
    let db_scan = db.clone();
    let join = thread::spawn(move || {
        persist_checkpointed(
            &opts(&root),
            &db_scan,
            "case",
            1024,
            scan_cancel,
            skip(),
            |_| thread::sleep(Duration::from_millis(1)),
        )
    });
    let run_id = wait_dir_state(&db, b"/keep", "completed");
    cancel.store(true, Ordering::SeqCst);
    let _ = join.join().unwrap().expect("scan");
    detach(&point);
    let err = resume_scan(
        &db,
        run_id,
        &opts(&vol.mount),
        1024,
        Arc::new(AtomicBool::new(false)),
        skip(),
        |_| {},
    )
    .err();
    assert_eq!(err, Some(ResumeError::Refused));
    assert!(Store::open(&db).unwrap().checkpoint_usable(run_id).unwrap());
}
