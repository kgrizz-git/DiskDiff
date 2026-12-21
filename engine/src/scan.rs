//! Parallel filesystem walker.
//!
//! Bounded parallel directory work: workers pull directories from a shared
//! queue, stream entries through one serialized emitter, and (optionally)
//! stop at real mount points. APFS firmlinks are not mount points and are
//! traversed. On macOS each directory is read with `getattrlistbulk` (falling
//! back to `readdir`+`lstat` if bulk yields nothing); hardlinked inodes and
//! APFS clone groups are deduplicated for the physical total.

use std::collections::{HashSet, VecDeque};
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Instant;

use crate::entry::{Entry, Kind};
use crate::mounts;

#[derive(Clone, Debug)]
pub struct ScanOptions {
    pub root: PathBuf,
    pub threads: usize,
    /// Do not descend into mount points (other filesystems). Firmlinks are
    /// still traversed.
    pub prune_mounts: bool,
    /// A directory taking longer than this is reported as slow (0 = 1 s).
    pub slow_threshold_ms: u64,
}

#[derive(Clone, Debug, Default)]
pub struct ScanStats {
    pub entries: u64,
    pub files: u64,
    pub dirs: u64,
    pub symlinks: u64,
    pub other: u64,
    pub logical_bytes: u64,
    /// Sum over every path (comparable to `du`).
    pub ondisk_bytes: u64,
    /// Physical footprint: hardlinked inodes and clone groups counted once.
    pub ondisk_deduped: u64,
    pub hardlinks_deduped: u64,
    pub unreadable: u64,
    pub mount_boundaries: u64,
    pub slow_dirs: u64,
    pub skipped_dirs: u64,
    pub cancelled: bool,
    pub complete: bool,
    pub duration_ms: u64,
    pub first_batch_ms: u64,
    pub entries_100k_ms: u64,
    /// Representative unreadable paths (capped) with their error detail.
    pub issues: Vec<(String, String)>,
}

#[derive(Default)]
struct Counters {
    entries: AtomicU64,
    files: AtomicU64,
    dirs: AtomicU64,
    symlinks: AtomicU64,
    other: AtomicU64,
    logical: AtomicU64,
    ondisk: AtomicU64,
    ondisk_deduped: AtomicU64,
    hardlinks_deduped: AtomicU64,
    unreadable: AtomicU64,
    mount_boundaries: AtomicU64,
    slow_dirs: AtomicU64,
    skipped_dirs: AtomicU64,
}

struct Queue {
    /// Each queued directory with its own device, so mount pruning compares a
    /// child against its containing directory (firmlinks keep the same device;
    /// mount points change it).
    paths: VecDeque<(PathBuf, u64)>,
    pending: u64,
}

#[derive(Default)]
struct Seen {
    hardlinks: HashSet<(u64, u64)>,
    clones: HashSet<(u64, u64)>,
}

/// Owns the consumer callback. Runs on its own thread so no scan lock is
/// ever held across foreign code (or across channel backpressure).
struct Emitter<F: FnMut(&Entry)> {
    cb: F,
    cancel: Arc<AtomicBool>,
    first_batch_ms: Option<u64>,
    streamed: u64,
    t100k_ms: Option<u64>,
    t0: Instant,
}

impl<F: FnMut(&Entry)> Emitter<F> {
    fn run(mut self, rx: std::sync::mpsc::Receiver<Entry>) -> (u64, u64) {
        for e in rx {
            if self.cancel.load(Ordering::Relaxed) {
                break;
            }
            if self.first_batch_ms.is_none() {
                self.first_batch_ms = Some(self.t0.elapsed().as_millis() as u64);
            }
            (self.cb)(&e);
            self.streamed += 1;
            if self.t100k_ms.is_none() && self.streamed >= 100_000 {
                self.t100k_ms = Some(self.t0.elapsed().as_millis() as u64);
            }
        }
        (self.first_batch_ms.unwrap_or(0), self.t100k_ms.unwrap_or(0))
    }
}

/// Whether a directory entry is a mount point to skip. The mount-status flag
/// is authoritative; the device change and mount-root identity are backstops.
fn should_prune(
    prune: bool,
    mount_point: bool,
    dev: u64,
    parent_dev: u64,
    ino: u64,
    mounts: &HashSet<(u64, u64)>,
) -> bool {
    prune && (mount_point || dev != parent_dev || mounts.contains(&(dev, ino)))
}

/// Issue category from its detail prefix (the UI splits on the same labels).
fn issue_kind(detail: &str) -> &'static str {
    if detail.starts_with("slow directory") {
        "slow"
    } else if detail.starts_with("skipped") {
        "skipped"
    } else {
        "unreadable"
    }
}

/// Record an issue with a per-category cap, so slow/skipped entries can
/// neither evict unreadable paths nor starve each other.
fn record_issue(issues: &Mutex<Vec<(String, String)>>, path: &std::path::Path, detail: String) {
    let kind = issue_kind(&detail);
    let cap = if kind == "unreadable" { 1000 } else { 100 };
    let mut v = issues.lock().unwrap_or_else(|p| p.into_inner());
    let same_kind = v.iter().filter(|(_, d)| issue_kind(d) == kind).count();
    if same_kind < cap {
        v.push((path.to_string_lossy().into_owned(), detail));
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panicked worker must not poison the rest of the scan.
    m.lock().unwrap_or_else(|p| p.into_inner())
}

type Shared = Arc<(Mutex<Queue>, Condvar)>;

fn finish_dir(shared: &Shared) {
    let (lock, cvar) = &**shared;
    let mut g = lock.lock().unwrap_or_else(|p| p.into_inner());
    g.pending -= 1;
    // Always wake waiters: on cancellation the queue may be non-empty and the
    // old "only when fully done" condition would lose the wakeup forever.
    cvar.notify_all();
}

/// Decrements the in-flight directory count even if the worker unwinds
/// (a panicking consumer callback must not hang the joins).
struct DirGuard<'a> {
    shared: &'a Shared,
}

impl Drop for DirGuard<'_> {
    fn drop(&mut self) {
        finish_dir(self.shared);
    }
}

struct Worker<'a> {
    shared: &'a Shared,
    counters: &'a Arc<Counters>,
    tx: &'a std::sync::mpsc::SyncSender<Entry>,
    seen: &'a Arc<Mutex<Seen>>,
    cancel: &'a Arc<AtomicBool>,
    mounts: &'a Arc<HashSet<(u64, u64)>>,
    issues: &'a Arc<Mutex<Vec<(String, String)>>>,
    /// Subtrees the user asked to skip while the scan runs (FR-006).
    skip: &'a Arc<Mutex<HashSet<PathBuf>>>,
    slow_threshold_ms: u64,
    prune_mounts: bool,
}

impl Worker<'_> {
    fn handle(&self, e: Entry, parent_dev: u64) {
        let counters = self.counters;
        counters.entries.fetch_add(1, Ordering::Relaxed);
        counters
            .logical
            .fetch_add(e.size_logical, Ordering::Relaxed);
        counters.ondisk.fetch_add(e.size_ondisk, Ordering::Relaxed);
        match e.kind {
            Kind::File => counters.files.fetch_add(1, Ordering::Relaxed),
            Kind::Dir => counters.dirs.fetch_add(1, Ordering::Relaxed),
            Kind::Symlink => counters.symlinks.fetch_add(1, Ordering::Relaxed),
            Kind::Other => counters.other.fetch_add(1, Ordering::Relaxed),
        };
        let mut count_physically = true;
        if e.kind == Kind::File && (e.nlink > 1 || e.clone_id != 0) {
            let mut s = lock(self.seen);
            if e.nlink > 1 && !s.hardlinks.insert((e.dev, e.ino)) {
                count_physically = false;
                counters.hardlinks_deduped.fetch_add(1, Ordering::Relaxed);
            }
            // Clone IDs are only unique within a volume.
            if e.clone_id != 0 && !s.clones.insert((e.dev, e.clone_id)) {
                count_physically = false;
            }
        }
        if count_physically {
            counters
                .ondisk_deduped
                .fetch_add(e.size_ondisk, Ordering::Relaxed);
        }
        if e.kind == Kind::Dir {
            // Authoritative mount-point flag from ATTR_DIR_MOUNTSTATUS (a
            // mount point's bulk record describes the underlying filesystem,
            // so dev/ino cannot identify it). The device and mount-root checks
            // stay as backstops. APFS firmlinks report the same device and are
            // walked.
            if should_prune(
                self.prune_mounts,
                e.mount_point,
                e.dev,
                parent_dev,
                e.ino,
                self.mounts,
            ) {
                counters.mount_boundaries.fetch_add(1, Ordering::Relaxed);
                return;
            }
            let path = PathBuf::from(OsStr::from_bytes(&e.path));
            let (lock, cvar) = &**self.shared;
            let mut q = lock.lock().unwrap_or_else(|p| p.into_inner());
            q.paths.push_back((path, e.dev));
            q.pending += 1;
            cvar.notify_one();
        }
        // The consumer callback runs on the emitter thread; this only blocks
        // on channel backpressure, never while holding an engine lock.
        let _ = self.tx.send(e);
    }

    fn note_slow(&self, dir: &std::path::Path, started: Instant) {
        let elapsed = started.elapsed().as_millis() as u64;
        if elapsed >= self.slow_threshold_ms {
            self.counters.slow_dirs.fetch_add(1, Ordering::Relaxed);
            record_issue(self.issues, dir, format!("slow directory: {elapsed} ms"));
        }
    }

    fn run(&self) {
        let mut bulk_buf: Vec<u8> = Vec::new();
        loop {
            if self.cancel.load(Ordering::Relaxed) {
                return;
            }
            let (dir, dir_dev) = {
                let (lock, cvar) = &**self.shared;
                let mut q = lock.lock().unwrap_or_else(|p| p.into_inner());
                loop {
                    if self.cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    if let Some(item) = q.paths.pop_front() {
                        break item;
                    }
                    if q.pending == 0 {
                        cvar.notify_all();
                        return;
                    }
                    q = cvar.wait(q).unwrap_or_else(|p| p.into_inner());
                }
            };
            let _guard = DirGuard {
                shared: self.shared,
            };
            {
                let skipped = lock(self.skip);
                if skipped.iter().any(|s| dir.starts_with(s)) {
                    self.counters.skipped_dirs.fetch_add(1, Ordering::Relaxed);
                    drop(skipped);
                    record_issue(self.issues, &dir, "skipped by user".to_string());
                    continue;
                }
            }
            let dir_started = Instant::now();

            #[cfg(target_os = "macos")]
            {
                let mut any = false;
                let skip_now = || {
                    lock(self.skip)
                        .iter()
                        .any(|skipped| dir.starts_with(skipped))
                };
                let bulk =
                    crate::bulk::read_dir(&dir, &mut bulk_buf, self.cancel, &skip_now, |e| {
                        any = true;
                        self.handle(e, dir_dev);
                    });
                match bulk {
                    Ok(out) => {
                        if out.malformed > 0 {
                            self.counters
                                .unreadable
                                .fetch_add(out.malformed, Ordering::Relaxed);
                        }
                        if out.stopped {
                            self.counters.skipped_dirs.fetch_add(1, Ordering::Relaxed);
                            record_issue(self.issues, &dir, "skipped by user".to_string());
                        }
                        self.note_slow(&dir, dir_started);
                        continue;
                    }
                    Err((out, _)) if out.entries == 0 && out.malformed == 0 && !any => {
                        // Nothing usable: fall back to readdir+lstat below.
                    }
                    Err((out, err)) => {
                        self.counters
                            .unreadable
                            .fetch_add(1 + out.malformed, Ordering::Relaxed);
                        record_issue(self.issues, &dir, format!("bulk: {err}"));
                        continue;
                    }
                }
            }

            let rd = match fs::read_dir(&dir) {
                Ok(rd) => rd,
                Err(e) => {
                    self.counters.unreadable.fetch_add(1, Ordering::Relaxed);
                    record_issue(self.issues, &dir, e.to_string());
                    continue;
                }
            };
            for dirent in rd {
                if self.cancel.load(Ordering::Relaxed) {
                    return;
                }
                if lock(self.skip)
                    .iter()
                    .any(|skipped| dir.starts_with(skipped))
                {
                    self.counters.skipped_dirs.fetch_add(1, Ordering::Relaxed);
                    record_issue(self.issues, &dir, "skipped by user".to_string());
                    break;
                }
                let child = match dirent {
                    Ok(d) => d.path(),
                    Err(e) => {
                        self.counters.unreadable.fetch_add(1, Ordering::Relaxed);
                        record_issue(self.issues, &dir, e.to_string());
                        continue;
                    }
                };
                // Never follow symlinks.
                let md = match fs::symlink_metadata(&child) {
                    Ok(md) => md,
                    Err(e) => {
                        self.counters.unreadable.fetch_add(1, Ordering::Relaxed);
                        record_issue(self.issues, &child, e.to_string());
                        continue;
                    }
                };
                self.handle(Entry::from_metadata(&child, &md), dir_dev);
            }
            self.note_slow(&dir, dir_started);
        }
    }
}

/// Walk `opts.root` with bounded parallelism, streaming every entry to
/// `emit`. Returns aggregate statistics. Cooperative cancellation via
/// `cancel`.
pub fn scan<F>(opts: &ScanOptions, cancel: Arc<AtomicBool>, emit: F) -> ScanStats
where
    F: FnMut(&Entry) + Send + 'static,
{
    scan_with_skip(opts, cancel, Arc::new(Mutex::new(HashSet::new())), emit)
}

/// `scan` with a shared skip set: paths added while the scan runs are not
/// descended (the UI's Skip control, FR-006).
pub fn scan_with_skip<F>(
    opts: &ScanOptions,
    cancel: Arc<AtomicBool>,
    skip: Arc<Mutex<HashSet<PathBuf>>>,
    emit: F,
) -> ScanStats
where
    F: FnMut(&Entry) + Send + 'static,
{
    let t0 = Instant::now();
    let mounts = Arc::new(if opts.prune_mounts {
        mounts::mount_roots()
    } else {
        HashSet::new()
    });
    // metadata() follows a symlinked root: its children live on the target's
    // device and would otherwise all look like mount boundaries.
    let root_dev = fs::metadata(&opts.root)
        .map(|m| std::os::unix::fs::MetadataExt::dev(&m))
        .unwrap_or(0);
    let shared: Shared = Arc::new((
        Mutex::new(Queue {
            paths: VecDeque::from([(opts.root.clone(), root_dev)]),
            pending: 1,
        }),
        Condvar::new(),
    ));
    let counters = Arc::new(Counters::default());
    let seen = Arc::new(Mutex::new(Seen::default()));
    let issues: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let (tx, rx) = std::sync::mpsc::sync_channel::<Entry>(1024);
    let emitter_cancel = Arc::clone(&cancel);
    let emitter = std::thread::spawn(move || {
        Emitter {
            cb: emit,
            cancel: emitter_cancel,
            first_batch_ms: None,
            streamed: 0,
            t100k_ms: None,
            t0,
        }
        .run(rx)
    });
    let nthreads = opts.threads.clamp(1, 64);
    let mut handles = Vec::with_capacity(nthreads);
    for _ in 0..nthreads {
        let shared = Arc::clone(&shared);
        let counters = Arc::clone(&counters);
        let tx = tx.clone();
        let seen = Arc::clone(&seen);
        let cancel = Arc::clone(&cancel);
        let mounts = Arc::clone(&mounts);
        let issues = Arc::clone(&issues);
        let skip = Arc::clone(&skip);
        let prune = opts.prune_mounts;
        let slow_threshold_ms = if opts.slow_threshold_ms == 0 {
            1000
        } else {
            opts.slow_threshold_ms
        };
        handles.push(std::thread::spawn(move || {
            let worker = Worker {
                shared: &shared,
                counters: &counters,
                tx: &tx,
                seen: &seen,
                cancel: &cancel,
                mounts: &mounts,
                issues: &issues,
                skip: &skip,
                slow_threshold_ms,
                prune_mounts: prune,
            };
            worker.run();
        }));
    }
    let mut panicked = false;
    for h in handles {
        if h.join().is_err() {
            panicked = true;
        }
    }
    drop(tx);
    let (first_batch_ms, entries_100k_ms, emitter_panicked) = match emitter.join() {
        Ok((first, hundred_k)) => (first, hundred_k, false),
        Err(_) => (0, 0, true),
    };
    let issues_out = issues.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let cancelled = cancel.load(Ordering::Relaxed);
    let unreadable = counters.unreadable.load(Ordering::Relaxed);
    ScanStats {
        entries: counters.entries.load(Ordering::Relaxed),
        files: counters.files.load(Ordering::Relaxed),
        dirs: counters.dirs.load(Ordering::Relaxed),
        symlinks: counters.symlinks.load(Ordering::Relaxed),
        other: counters.other.load(Ordering::Relaxed),
        logical_bytes: counters.logical.load(Ordering::Relaxed),
        ondisk_bytes: counters.ondisk.load(Ordering::Relaxed),
        ondisk_deduped: counters.ondisk_deduped.load(Ordering::Relaxed),
        hardlinks_deduped: counters.hardlinks_deduped.load(Ordering::Relaxed),
        unreadable,
        mount_boundaries: counters.mount_boundaries.load(Ordering::Relaxed),
        slow_dirs: counters.slow_dirs.load(Ordering::Relaxed),
        skipped_dirs: counters.skipped_dirs.load(Ordering::Relaxed),
        cancelled,
        complete: !cancelled
            && unreadable == 0
            && !panicked
            && !emitter_panicked
            && counters.skipped_dirs.load(Ordering::Relaxed) == 0,
        duration_ms: t0.elapsed().as_millis() as u64,
        first_batch_ms,
        entries_100k_ms,
        issues: issues_out,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_pruning_decision() {
        let mut mounts = HashSet::new();
        mounts.insert((7u64, 42u64));
        // The authoritative mount-status flag prunes even when dev matches.
        assert!(should_prune(true, true, 1, 1, 2, &mounts));
        // Device change (firmlink-free mount) prunes.
        assert!(should_prune(true, false, 2, 1, 3, &mounts));
        // Same-device mount root identity prunes.
        assert!(should_prune(true, false, 7, 7, 42, &mounts));
        // A firmlink (same device, unknown identity) is walked.
        assert!(!should_prune(true, false, 1, 1, 9, &mounts));
        // Disabled pruning crosses everything.
        assert!(!should_prune(false, true, 2, 1, 3, &mounts));
    }

    #[test]
    fn skip_set_prunes_a_subtree() {
        use std::sync::atomic::AtomicBool;
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../tmp/engine-tests")
            .join("skip");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("keep")).unwrap();
        fs::create_dir_all(dir.join("drop")).unwrap();
        fs::write(dir.join("keep/a"), b"x").unwrap();
        fs::write(dir.join("drop/b"), b"x").unwrap();
        let skip = Arc::new(Mutex::new(HashSet::from([dir.join("drop")])));
        let opts = ScanOptions {
            root: dir.clone(),
            threads: 2,
            prune_mounts: true,
            slow_threshold_ms: 0,
        };
        let stats = scan_with_skip(&opts, Arc::new(AtomicBool::new(false)), skip, |_e| {});
        assert!(stats.skipped_dirs >= 1);
        // keep, keep/a and the drop directory itself; nothing below drop.
        assert_eq!(stats.entries, 3);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn skipping_an_active_directory_counts_once() {
        use std::sync::atomic::AtomicBool;
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../tmp/engine-tests")
            .join("skip-active");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for i in 0..4000 {
            fs::write(dir.join(format!("f{i}")), b"x").unwrap();
        }
        let skip = Arc::new(Mutex::new(HashSet::new()));
        let skip_in_cb = Arc::clone(&skip);
        let root = dir.clone();
        let mut seen = 0u64;
        let opts = ScanOptions {
            root: dir.clone(),
            threads: 2,
            prune_mounts: true,
            slow_threshold_ms: 0,
        };
        let stats = scan_with_skip(&opts, Arc::new(AtomicBool::new(false)), skip, move |_e| {
            seen += 1;
            if seen == 1 {
                skip_in_cb.lock().unwrap().insert(root.clone());
            }
        });
        assert_eq!(stats.skipped_dirs, 1, "one skip, counted once");
        assert!(stats.entries < 4000, "the rest of the directory is skipped");
        fs::remove_dir_all(&dir).unwrap();
    }
}
