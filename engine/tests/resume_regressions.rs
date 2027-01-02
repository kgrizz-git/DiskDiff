//! Regressions found in review: repeated interrupts, root spelling, lost
//! skips, competing resumes, and store failures.

mod common;

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use common::Scratch;
use diskscan::resume::{persist_checkpointed, resume_scan, ResumeError};
use diskscan::scan::{ScanOptions, ScanStats};

/// The listing gate is process environment, so gated tests take turns.
static GATE: Mutex<()> = Mutex::new(());

fn scratch(name: &str) -> Scratch {
    Scratch::new(&format!("regress-{name}"))
}

/// A directory holding two names for one file.
fn pair(dir: &Path, byte: u8) {
    fs::create_dir(dir).unwrap();
    fs::write(dir.join("a"), vec![byte; 10_000]).unwrap();
    fs::hard_link(dir.join("a"), dir.join("b")).unwrap();
}

fn opts(root: &Path) -> ScanOptions {
    ScanOptions {
        root: root.to_path_buf(),
        threads: 4,
        prune_mounts: true,
        slow_threshold_ms: 0,
    }
}

fn skip_of(paths: &[PathBuf]) -> Arc<Mutex<HashSet<PathBuf>>> {
    Arc::new(Mutex::new(paths.iter().cloned().collect()))
}

fn scan(root: &Path, db: &Path, skipped: &[PathBuf]) -> (ScanStats, i64) {
    let (stats, _, run) = persist_checkpointed(
        &opts(root),
        db,
        "c",
        1024,
        Arc::new(AtomicBool::new(false)),
        skip_of(skipped),
        |_| {},
    )
    .expect("scan");
    (stats, run)
}

fn resume(root: &Path, db: &Path, run: i64) -> Result<ScanStats, ResumeError> {
    resume_scan(
        db,
        run,
        &opts(root),
        1024,
        Arc::new(AtomicBool::new(false)),
        skip_of(&[]),
        |_| {},
    )
    .map(|(stats, _)| stats)
}

fn count(db: &Path, sql: &str) -> i64 {
    rusqlite::Connection::open(db)
        .and_then(|c| c.query_row(sql, [], |r| r.get(0)))
        .unwrap_or(0)
}

/// Run `work` while `held` cannot finish listing, cancel it once `ready`
/// rows exist, and return its result.
fn interrupted<T: Send + 'static>(
    db: &Path,
    held: &Path,
    ready: &str,
    work: impl FnOnce(Arc<AtomicBool>) -> T + Send + 'static,
) -> T {
    let hold = db.with_extension("hold");
    fs::write(&hold, b"1").unwrap();
    std::env::set_var("DISKSCAN_LIST_GATE", held);
    std::env::set_var("DISKSCAN_LIST_HOLD", &hold);
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&cancel);
    let join = thread::spawn(move || work(flag));
    let started = Instant::now();
    while count(db, ready) == 0 && started.elapsed() < Duration::from_secs(20) {
        thread::sleep(Duration::from_millis(10));
    }
    let reached = count(db, ready) > 0;
    cancel.store(true, Ordering::SeqCst);
    let out = join.join().unwrap();
    std::env::remove_var("DISKSCAN_LIST_GATE");
    std::env::remove_var("DISKSCAN_LIST_HOLD");
    assert!(reached, "checkpoint never reached the expected state");
    out
}

#[test]
fn a_second_interrupt_keeps_every_shared_file() {
    let _gate = GATE.lock().unwrap_or_else(|p| p.into_inner());
    let dir = scratch("twice");
    let root = dir.0.join("tree");
    fs::create_dir(&root).unwrap();
    pair(&root.join("done"), b'd');
    pair(&root.join("h1"), b'1');
    let db = dir.0.join("index.db");
    let (tree, db_scan) = (root.clone(), db.clone());
    let run = interrupted(
        &db,
        &root.join("h1"),
        "select count(*) from cp_dir where state='completed'",
        move |cancel| {
            persist_checkpointed(
                &opts(&tree),
                &db_scan,
                "c",
                1024,
                cancel,
                skip_of(&[]),
                |_| {},
            )
            .expect("scan")
            .2
        },
    );
    pair(&root.join("h2"), b'2');
    let (tree, db_scan) = (root.clone(), db.clone());
    let second = interrupted(
        &db,
        &root.join("h2"),
        "select count(*) from cp_dir where state='completed' and path like cast('%h1' as blob)",
        move |cancel| {
            resume_scan(
                &db_scan,
                run,
                &opts(&tree),
                1024,
                cancel,
                skip_of(&[]),
                |_| {},
            )
            .map(|(stats, _)| stats.complete)
        },
    );
    assert_eq!(second, Ok(false));

    let resumed = resume(&root, &db, run).expect("final resume");
    let (full, _) = scan(&root, &dir.0.join("full.db"), &[]);
    assert!(resumed.complete);
    assert_eq!(resumed.files, full.files);
    assert_eq!(resumed.logical_bytes, full.logical_bytes);
    assert_eq!(resumed.ondisk_deduped, full.ondisk_deduped);
}

#[test]
fn a_trailing_slash_resumes_the_same_root() {
    let dir = scratch("slash");
    let root = dir.0.join("tree");
    fs::create_dir(&root).unwrap();
    pair(&root.join("sub"), b's');
    let blocked = root.join("skipped");
    fs::create_dir(&blocked).unwrap();
    let db = dir.0.join("index.db");
    let (_, run) = scan(&root, &db, &[blocked]);
    let spelled = PathBuf::from(format!("{}/", root.display()));
    let stats = resume(&spelled, &db, run).expect("resume");
    assert_eq!(stats.skipped_dirs, 1);
}

#[test]
fn a_stale_manifest_cannot_forget_a_skip() {
    let dir = scratch("skip");
    let root = dir.0.join("tree");
    fs::create_dir(&root).unwrap();
    pair(&root.join("sub"), b's');
    let blocked = root.join("skipped");
    pair(&blocked, b'k');
    let db = dir.0.join("index.db");
    let (first, run) = scan(&root, &db, &[blocked]);
    assert_eq!(first.skipped_dirs, 1);
    // What a crash leaves behind when the manifest was not rewritten.
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute(
            "update scan_runs set resume_json =
             replace(resume_json, '\"skipped\":1', '\"skipped\":0') where id=?1",
            [run],
        )
        .unwrap();
    let stats = resume(&root, &db, run).expect("resume");
    assert_eq!(stats.skipped_dirs, 1);
    assert!(!stats.complete);
}

#[test]
fn only_one_of_two_resumes_walks() {
    let dir = scratch("race");
    let root = dir.0.join("tree");
    fs::create_dir(&root).unwrap();
    for i in 0..40 {
        pair(&root.join(format!("d{i}")), b'x');
    }
    let blocked = root.join("skipped");
    fs::create_dir(&blocked).unwrap();
    let db = dir.0.join("index.db");
    let (_, run) = scan(&root, &db, &[blocked]);
    let barrier = Arc::new(Barrier::new(2));
    let joins: Vec<_> = (0..2)
        .map(|_| {
            let (root, db, barrier) = (root.clone(), db.clone(), Arc::clone(&barrier));
            thread::spawn(move || {
                barrier.wait();
                resume(&root, &db, run)
            })
        })
        .collect();
    let results: Vec<_> = joins.into_iter().map(|j| j.join().unwrap()).collect();
    // The second may also run after the first finished. Either way every
    // completed directory row survives.
    assert!(results.iter().any(Result::is_ok));
    assert_eq!(
        count(&db, "select count(*) from entries where kind='dir'"),
        41
    );
}

#[test]
fn a_failed_store_write_fails_the_resume() {
    let dir = scratch("store");
    let root = dir.0.join("tree");
    fs::create_dir(&root).unwrap();
    pair(&root.join("sub"), b's');
    let blocked = root.join("skipped");
    fs::create_dir(&blocked).unwrap();
    let db = dir.0.join("index.db");
    let (_, run) = scan(&root, &db, std::slice::from_ref(&blocked));
    fs::remove_dir(&blocked).unwrap();
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch(
            "create trigger fail_seal before update of complete on snapshots
             begin select raise(abort, 'injected'); end;",
        )
        .unwrap();
    assert_eq!(resume(&root, &db, run).err(), Some(ResumeError::Store));
}

#[test]
fn the_default_floor_can_be_resumed_as_zero() {
    let _gate = GATE.lock().unwrap_or_else(|p| p.into_inner());
    let dir = scratch("floor");
    let root = dir.0.join("tree");
    let blocked = root.join("blocked");
    fs::create_dir_all(&blocked).unwrap();
    pair(&root.join("done"), b'd');
    let db = dir.0.join("index.db");
    let (tree, db_scan) = (root.clone(), db.clone());
    let run = interrupted(
        &db,
        &blocked,
        "select count(*) from cp_dir where state='completed'",
        move |cancel| {
            persist_checkpointed(&opts(&tree), &db_scan, "c", 0, cancel, skip_of(&[]), |_| {})
                .expect("scan")
                .2
        },
    );
    let (stats, _) = resume_scan(
        &db,
        run,
        &opts(&root),
        0,
        Arc::new(AtomicBool::new(false)),
        skip_of(&[]),
        |_| {},
    )
    .expect("resume");
    assert!(stats.complete);
}
