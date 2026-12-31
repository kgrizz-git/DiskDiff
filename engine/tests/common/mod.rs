//! Helpers for end-to-end resume tests: interrupt a real scan at a chosen
//! directory, then compare the stored result with an uninterrupted scan.

#![allow(dead_code)]

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use diskscan::resume::{persist_checkpointed, resume_scan, ResumeError};
use diskscan::scan::{ScanOptions, ScanStats};

/// Small-file floor used by these tests. Larger files are stored as rows.
pub const FLOOR: u64 = 16 * 1024;

/// The listing gate is process environment, so gated tests take turns.
static GATE: Mutex<()> = Mutex::new(());

/// A scratch directory that is removed when the test ends.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../tmp/engine-tests")
            .join(format!("{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir.canonicalize().unwrap())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn opts(root: &Path) -> ScanOptions {
    ScanOptions {
        root: root.to_path_buf(),
        threads: 4,
        prune_mounts: true,
        slow_threshold_ms: 0,
    }
}

pub fn no_skip() -> Arc<Mutex<HashSet<PathBuf>>> {
    Arc::new(Mutex::new(HashSet::new()))
}

pub fn write(path: &Path, len: usize) {
    fs::write(path, vec![b'x'; len]).unwrap();
}

pub fn count(db: &Path, sql: &str) -> i64 {
    rusqlite::Connection::open(db)
        .and_then(|c| {
            c.busy_timeout(Duration::from_secs(2))?;
            c.query_row(sql, [], |r| r.get(0))
        })
        .unwrap_or(0)
}

/// Condition that is true once `name` has a completion mark.
pub fn completed(name: &str) -> String {
    format!("select count(*) from cp_dir where state='completed' and path like cast('%/{name}' as blob)")
}

/// Condition that is true once `name` has a stored directory row.
pub fn discovered(name: &str) -> String {
    format!("select count(*) from cp_dir where path like cast('%/{name}' as blob)")
}

fn gate() -> MutexGuard<'static, ()> {
    GATE.lock().unwrap_or_else(|p| p.into_inner())
}

/// Scan `root` while the listing of `held` is blocked, cancel once every
/// `ready` query returns a row, and return the cancelled run.
pub fn interrupt(root: &Path, db: &Path, held: &Path, ready: &[String]) -> i64 {
    interrupt_with(4, root, db, held, ready)
}

/// `interrupt` with a chosen thread count. One thread lists directories in the
/// order they were found.
pub fn interrupt_with(
    threads: usize,
    root: &Path,
    db: &Path,
    held: &Path,
    ready: &[String],
) -> i64 {
    let _turn = gate();
    let hold = db.with_extension("hold");
    fs::write(&hold, b"1").unwrap();
    std::env::set_var("DISKSCAN_LIST_GATE", held);
    std::env::set_var("DISKSCAN_LIST_HOLD", &hold);
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&cancel);
    let (tree, out) = (root.to_path_buf(), db.to_path_buf());
    let join = thread::spawn(move || {
        let scan = ScanOptions {
            threads,
            ..opts(&tree)
        };
        persist_checkpointed(&scan, &out, "c", FLOOR, flag, no_skip(), |_| {})
    });
    let started = Instant::now();
    let is_ready = || ready.iter().all(|sql| count(db, sql) > 0);
    while !is_ready() && started.elapsed() < Duration::from_secs(20) {
        thread::sleep(Duration::from_millis(10));
    }
    let reached = is_ready();
    cancel.store(true, Ordering::SeqCst);
    let (_, _, run) = join.join().unwrap().expect("interrupted scan");
    std::env::remove_var("DISKSCAN_LIST_GATE");
    std::env::remove_var("DISKSCAN_LIST_HOLD");
    let _ = fs::remove_file(&hold);
    assert!(reached, "checkpoint never reached the expected state");
    run
}

pub fn full_scan(root: &Path, db: &Path) -> (ScanStats, i64) {
    let _turn = gate();
    let (stats, _, run) = persist_checkpointed(
        &opts(root),
        db,
        "c",
        FLOOR,
        Arc::new(AtomicBool::new(false)),
        no_skip(),
        |_| {},
    )
    .expect("full scan");
    (stats, run)
}

pub fn resume(root: &Path, db: &Path, run: i64) -> Result<ScanStats, ResumeError> {
    let _turn = gate();
    resume_scan(
        db,
        run,
        &opts(root),
        FLOOR,
        Arc::new(AtomicBool::new(false)),
        no_skip(),
        |_| {},
    )
    .map(|(stats, _)| stats)
}

fn lines(db: &Path, sql: &str, run: i64) -> Vec<String> {
    let conn = rusqlite::Connection::open(db).unwrap();
    let mut stmt = conn.prepare(sql).unwrap();
    let rows = stmt.query_map([run], |r| r.get(0)).unwrap();
    rows.map(Result::unwrap).collect()
}

/// Every stored row of a run's snapshot, including sealed folder totals. The
/// link count and the folder's shared-content flag are left out: a finished
/// directory is not read again, so both keep what they were before another
/// link was removed. The lower-bound flag is compared.
pub fn entry_rows(db: &Path, run: i64) -> Vec<String> {
    lines(
        db,
        "select printf('%s|%s|%lld|%lld|folder %s %s %s',
                path, kind, size_logical, size_ondisk,
                quote(folder_logical), quote(folder_ondisk), quote(folder_partial & 1))
         from entries e join snapshots s on s.id = e.snapshot_id
         where s.run_id = ?1 order by path",
        run,
    )
}

/// The sealed flags of every folder, including the shared-content bit.
pub fn folder_flags(db: &Path, run: i64) -> Vec<String> {
    lines(
        db,
        "select printf('%s|%lld', path, folder_partial)
         from entries e join snapshots s on s.id = e.snapshot_id
         where s.run_id = ?1 and kind = 'dir' order by path",
        run,
    )
}

/// Small-file counts and logical bytes per folder. On-disk bytes of a shared
/// file go to whichever folder the writer saw first, so compare them in total.
pub fn rollup_rows(db: &Path, run: i64) -> Vec<String> {
    lines(
        db,
        "select printf('%s|%lld|%lld', parent_path, sum(r.file_count), sum(r.total_logical))
         from small_file_rollups r join snapshots s on s.id = r.snapshot_id
         where s.run_id = ?1 group by parent_path order by parent_path",
        run,
    )
}

pub fn rollup_ondisk(db: &Path, run: i64) -> Vec<String> {
    lines(
        db,
        "select printf('%lld', coalesce(sum(r.total_ondisk), 0))
         from small_file_rollups r join snapshots s on s.id = r.snapshot_id
         where s.run_id = ?1",
        run,
    )
}

/// Assert that a resumed run and an uninterrupted run stored the same result.
pub fn assert_same_scan(
    resumed: &ScanStats,
    db: &Path,
    run: i64,
    full: &ScanStats,
    full_db: &Path,
    full_run: i64,
) {
    assert!(resumed.complete, "resume did not seal");
    assert_eq!(resumed.entries, full.entries, "entries");
    assert_eq!(resumed.files, full.files, "files");
    assert_eq!(resumed.dirs, full.dirs, "dirs");
    assert_eq!(resumed.logical_bytes, full.logical_bytes, "logical");
    assert_eq!(resumed.ondisk_bytes, full.ondisk_bytes, "on disk");
    assert_eq!(resumed.ondisk_deduped, full.ondisk_deduped, "deduped");
    assert_eq!(
        resumed.hardlinks_deduped, full.hardlinks_deduped,
        "hardlinks"
    );
    assert_eq!(entry_rows(db, run), entry_rows(full_db, full_run));
    assert_eq!(rollup_rows(db, run), rollup_rows(full_db, full_run));
    assert_eq!(rollup_ondisk(db, run), rollup_ondisk(full_db, full_run));
}
