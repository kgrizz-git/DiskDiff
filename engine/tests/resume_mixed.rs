//! Cancel-then-resume when a withheld hardlink is seen before its visible sibling.
//!
//! `/Users` lists the current home before `Shared`, so the visible fixture
//! directory stays gated until the withheld sighting is checkpointed.

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use diskscan::db::Store;
use diskscan::resume::{persist_checkpointed, resume_scan};
use diskscan::scan::ScanOptions;

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tmp/engine-tests")
        .join(format!("resume-mixed-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

fn opts(root: &Path, threads: usize) -> ScanOptions {
    ScanOptions {
        root: root.to_path_buf(),
        threads,
        prune_mounts: true,
        slow_threshold_ms: 0,
    }
}

/// Skip every child of `dir` except the paths this scan still has to enter.
fn skip_except(dir: &Path, keep: &[&Path], skips: &mut HashSet<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !keep.iter().any(|kept| *kept == path) {
            skips.insert(path);
        }
    }
}

/// Skip siblings along the path from `root` down to `keep`.
fn skip_chain(root: &Path, keep: &Path, skips: &mut HashSet<PathBuf>) {
    let mut cursor = keep.to_path_buf();
    let mut chain = Vec::new();
    while cursor != root {
        chain.push(cursor.clone());
        let Some(parent) = cursor.parent() else {
            break;
        };
        cursor = parent.to_path_buf();
    }
    chain.push(root.to_path_buf());
    chain.reverse();
    for pair in chain.windows(2) {
        skip_except(&pair[0], &[&pair[1]], skips);
    }
}

#[test]
fn withheld_first_hardlink_keeps_visible_rollup_bytes() {
    let root = PathBuf::from("/Users");
    let home = PathBuf::from(std::env::var("HOME").expect("HOME"))
        .canonicalize()
        .unwrap();
    let visible_dir = TempDir(scratch("visible"));
    let shared = TempDir(PathBuf::from(format!(
        "/Users/Shared/diskdiff-mixed-{}",
        std::process::id()
    )));
    let _ = fs::remove_dir_all(&shared.0);
    fs::create_dir_all(visible_dir.0.join("keep")).unwrap();
    fs::create_dir_all(shared.0.join("hidden")).unwrap();

    let visible = visible_dir.0.join("keep/pair.bin");
    let withheld = shared.0.join("hidden/pair.bin");
    fs::write(&visible, b"pair").unwrap();
    fs::hard_link(&visible, &withheld).unwrap();
    for i in 0..4000 {
        let first = shared.0.join(format!("hidden/a{i}"));
        let second = shared.0.join(format!("hidden/b{i}"));
        fs::write(&first, b"h").unwrap();
        fs::hard_link(&first, &second).unwrap();
        fs::write(visible_dir.0.join(format!("keep/f{i}")), b"x").unwrap();
    }

    let db_dir = TempDir(scratch("db"));
    let mut skips = HashSet::new();
    skip_except(&root, &[&root.join("Shared"), &home], &mut skips);
    skip_except(&root.join("Shared"), &[&shared.0], &mut skips);
    skip_chain(&home, &visible_dir.0, &mut skips);
    let skips = Arc::new(Mutex::new(skips));

    let hold = db_dir.0.join("hold");
    fs::write(&hold, b"1").unwrap();
    std::env::set_var("DISKSCAN_LIST_GATE", visible_dir.0.join("keep"));
    std::env::set_var("DISKSCAN_LIST_HOLD", &hold);
    let db = db_dir.0.join("index.sqlite3");
    let full_db = db_dir.0.join("full.sqlite3");
    let run_id = cancel_after_both_sightings(&root, &db, Arc::clone(&skips), &visible, &hold);
    std::env::remove_var("DISKSCAN_LIST_GATE");
    std::env::remove_var("DISKSCAN_LIST_HOLD");

    let (resumed, resumed_tree) = resume_scan(
        &db,
        run_id,
        &opts(&root, 1),
        1024,
        Arc::new(AtomicBool::new(false)),
        Arc::clone(&skips),
        |_| {},
    )
    .expect("resume");
    let (full, full_tree, _) = persist_checkpointed(
        &opts(&root, 1),
        &full_db,
        "full",
        1024,
        Arc::new(AtomicBool::new(false)),
        skips,
        |_| {},
    )
    .expect("full");

    // User skips keep the walk inside the two fixtures. A skipped scan is
    // not sealed, and the rollup comparison is the acceptance check.
    assert_eq!(resumed.unreadable, 0);
    assert_eq!(resumed.entries, full.entries);
    assert_eq!(resumed.files, full.files);
    assert_eq!(resumed.dirs, full.dirs);
    assert_eq!(resumed.logical_bytes, full.logical_bytes);
    assert_eq!(resumed.ondisk_bytes, full.ondisk_bytes);
    assert_eq!(resumed.ondisk_deduped, full.ondisk_deduped);
    assert_eq!(
        resumed_tree.root_total().entry.size_ondisk,
        full_tree.root_total().entry.size_ondisk
    );
    assert_eq!(
        rollup_ondisk(&db, run_id),
        rollup_ondisk(&full_db, latest_run(&full_db))
    );
}

fn cancel_after_both_sightings(
    root: &Path,
    db: &Path,
    skips: Arc<Mutex<HashSet<PathBuf>>>,
    visible: &Path,
    hold: &Path,
) -> i64 {
    let cancel = Arc::new(AtomicBool::new(false));
    let scan_cancel = Arc::clone(&cancel);
    let root_scan = root.to_path_buf();
    let db_scan = db.to_path_buf();
    let scan_skips = Arc::clone(&skips);
    let join = thread::spawn(move || {
        persist_checkpointed(
            &opts(&root_scan, 2),
            &db_scan,
            "mixed",
            1024,
            scan_cancel,
            scan_skips,
            |_| {},
        )
    });
    let visible_ino = fs::metadata(visible).unwrap().ino() as i64;
    let started = Instant::now();
    let mut released = false;
    while started.elapsed() < Duration::from_secs(40) && !join.is_finished() {
        if db.exists() {
            let run_id = rusqlite::Connection::open(db)
                .ok()
                .and_then(|conn| {
                    conn.query_row(
                        "select id from scan_runs where status='running' order by id desc limit 1",
                        [],
                        |r| r.get(0),
                    )
                    .ok()
                })
                .unwrap_or(0);
            if !released && run_id != 0 && withheld_sighting(db, run_id, visible_ino) {
                let _ = fs::remove_file(hold);
                released = true;
            }
            let ready = released
                && Store::open(db)
                    .ok()
                    .and_then(|store| store.checkpoint_usable(run_id).ok())
                    .unwrap_or(false)
                && both_sightings(db, run_id, visible_ino);
            if ready {
                break;
            }
        }
        thread::sleep(Duration::from_millis(5));
    }
    let _ = fs::remove_file(hold);
    cancel.store(true, Ordering::Relaxed);
    join.join().unwrap().expect("scan");
    // The walk can end before it is seen running. A skipped scan never seals,
    // so its checkpoint is kept either way.
    let run_id = latest_run(db);
    assert!(
        both_sightings(db, run_id, visible_ino),
        "checkpoint missed a hardlink sighting"
    );
    let first_withheld: i64 = rusqlite::Connection::open(db)
        .unwrap()
        .query_row(
            "select scan_first_inode from cp_identity
             where run_id=?1 and ino=?2 and withheld=1",
            [run_id, visible_ino],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(first_withheld, 1, "withheld sighting was not first");
    run_id
}

fn withheld_sighting(db: &Path, run_id: i64, ino: i64) -> bool {
    rusqlite::Connection::open(db)
        .ok()
        .and_then(|conn| {
            conn.query_row(
                "select count(*) from cp_identity where run_id=?1 and ino=?2 and withheld=1",
                [run_id, ino],
                |r| r.get::<_, i64>(0),
            )
            .ok()
        })
        .unwrap_or(0)
        >= 1
}

fn both_sightings(db: &Path, run_id: i64, ino: i64) -> bool {
    rusqlite::Connection::open(db)
        .ok()
        .and_then(|conn| {
            conn.query_row(
                "select count(*) from cp_identity where run_id=?1 and ino=?2",
                [run_id, ino],
                |r| r.get::<_, i64>(0),
            )
            .ok()
        })
        .unwrap_or(0)
        >= 2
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

fn rollup_ondisk(db: &Path, run_id: i64) -> i64 {
    let snap: i64 = rusqlite::Connection::open(db)
        .unwrap()
        .query_row("select id from snapshots where run_id=?1", [run_id], |r| {
            r.get(0)
        })
        .unwrap();
    rusqlite::Connection::open(db)
        .unwrap()
        .query_row(
            "select coalesce(sum(total_ondisk), 0) from small_file_rollups where snapshot_id=?1",
            [snap],
            |r| r.get(0),
        )
        .unwrap()
}
