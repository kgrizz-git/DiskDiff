//! Scan orchestration: queue, workers, emitter, and aggregate statistics.
//!
//! A checkpointed scan shares the entry channel with checkpoint notes so a
//! directory completion cannot overtake that directory's child entries.

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use crate::checkpoint_note::CheckpointNote;
use crate::checkpoint_scan::{CheckpointScan, ScanMsg};
use crate::entry::Entry;
use crate::folder_totals::{FolderTree, Seen};
use crate::issues::ScanIssue;
use crate::mounts;
use crate::privacy::PrivacyMap;
use crate::resume_walk::ResumeWalk;
use crate::scan::{ScanOptions, ScanStats};
use crate::scan_worker::{lock, Counters, Emitter, Queue, Shared, Worker};
use crate::util::home_dir;

/// Walk `opts.root` with bounded parallelism, streaming every entry to `emit`.
pub fn scan<F>(opts: &ScanOptions, cancel: Arc<AtomicBool>, emit: F) -> ScanStats
where
    F: FnMut(&Entry) + Send + 'static,
{
    scan_with_skip(opts, cancel, Arc::new(Mutex::new(HashSet::new())), emit)
}

/// `scan` with a shared skip set (FR-006).
pub fn scan_with_skip<F>(
    opts: &ScanOptions,
    cancel: Arc<AtomicBool>,
    skip: Arc<Mutex<HashSet<PathBuf>>>,
    emit: F,
) -> ScanStats
where
    F: FnMut(&Entry) + Send + 'static,
{
    scan_with_folders(opts, cancel, skip, emit).0
}

/// `scan_with_skip` that also returns every folder's descendant totals.
pub fn scan_with_folders<F>(
    opts: &ScanOptions,
    cancel: Arc<AtomicBool>,
    skip: Arc<Mutex<HashSet<PathBuf>>>,
    emit: F,
) -> (ScanStats, FolderTree)
where
    F: FnMut(&Entry) + Send + 'static,
{
    drive(opts, cancel, skip, None, None, None, emit, |_| {})
}

/// Checkpointed walk. `note` receives checkpoint events in entry order.
pub(crate) fn scan_checkpointed<F, N>(
    opts: &ScanOptions,
    cancel: Arc<AtomicBool>,
    skip: Arc<Mutex<HashSet<PathBuf>>>,
    floor: u64,
    resume: Option<Arc<ResumeWalk>>,
    emit: F,
    note: N,
) -> (ScanStats, FolderTree)
where
    F: FnMut(&Entry) + Send + 'static,
    N: FnMut(CheckpointNote) + Send + 'static,
{
    drive(opts, cancel, skip, Some(floor), resume, None, emit, note)
}

/// Shared walk. `seed` restores counters, seen-set, and folder tree on resume.
#[allow(clippy::too_many_arguments)]
pub(crate) fn drive<F, N>(
    opts: &ScanOptions,
    cancel: Arc<AtomicBool>,
    skip: Arc<Mutex<HashSet<PathBuf>>>,
    floor: Option<u64>,
    resume: Option<Arc<ResumeWalk>>,
    seed: Option<ResumeSeed>,
    emit: F,
    note: N,
) -> (ScanStats, FolderTree)
where
    F: FnMut(&Entry) + Send + 'static,
    N: FnMut(CheckpointNote) + Send + 'static,
{
    let t0 = Instant::now();
    let mounts = Arc::new(if opts.prune_mounts {
        mounts::mount_roots()
    } else {
        HashSet::new()
    });
    // metadata() follows a symlinked root.
    let root_meta = fs::metadata(&opts.root).ok();
    let root_dev = root_meta.as_ref().map(|m| m.dev()).unwrap_or(0);
    let root_ino = root_meta.as_ref().map(|m| m.ino()).unwrap_or(0);
    let (tree0, seen0, stats0, queued, seed_issues, seed_hidden) = match seed {
        Some(seed) => (
            seed.tree,
            seed.seen,
            Some(seed.stats),
            seed.queued,
            seed.issues,
            seed.hidden_logical,
        ),
        None => (
            FolderTree::new(opts.root.as_os_str().as_bytes().to_vec()),
            Seen::default(),
            None,
            vec![(opts.root.clone(), root_dev, FolderTree::ROOT)],
            Vec::new(),
            0,
        ),
    };
    let pending = queued.len() as u64;
    let shared: Shared = Arc::new((
        Mutex::new(Queue {
            paths: VecDeque::from(queued),
            pending,
        }),
        Condvar::new(),
    ));
    let counters = Arc::new(Counters::default());
    if let Some(stats) = &stats0 {
        counters.seed(stats);
    }
    let seen = Arc::new(Mutex::new(seen0));
    let tree = Arc::new(Mutex::new(tree0));
    let issues: Arc<Mutex<Vec<ScanIssue>>> = Arc::new(Mutex::new(seed_issues.clone()));
    let (tx, rx) = std::sync::mpsc::sync_channel::<ScanMsg>(1024);
    let checkpoint = floor.map(|floor| {
        CheckpointScan::new(opts.root.as_os_str().as_bytes().to_vec(), floor, tx.clone())
    });
    if let Some(scan) = &checkpoint {
        scan.root_ids(root_dev, root_ino);
        scan.seed_hidden(seed_hidden);
        if let Some(resume) = &resume {
            scan.restore_kept(resume);
        }
    }
    let emitter_cancel = Arc::clone(&cancel);
    let checkpointed = checkpoint.is_some();
    let emitter = std::thread::spawn(move || {
        Emitter {
            cb: emit,
            note,
            cancel: emitter_cancel,
            first_batch_ms: None,
            streamed: 0,
            t100k_ms: None,
            t0,
            drain_after_cancel: checkpointed,
        }
        .run(rx)
    });
    let nthreads = opts.threads.clamp(1, 64);
    let privacy = Arc::new(PrivacyMap::resolve(&opts.root));
    let mut handles = Vec::with_capacity(nthreads);
    for _ in 0..nthreads {
        let worker_bits = WorkerBits {
            shared: Arc::clone(&shared),
            counters: Arc::clone(&counters),
            tx: tx.clone(),
            seen: Arc::clone(&seen),
            tree: Arc::clone(&tree),
            cancel: Arc::clone(&cancel),
            mounts: Arc::clone(&mounts),
            issues: Arc::clone(&issues),
            skip: Arc::clone(&skip),
            privacy: Arc::clone(&privacy),
            checkpoint: checkpoint.clone(),
            resume: resume.clone(),
            root: opts.root.clone(),
            prune: opts.prune_mounts,
            slow: if opts.slow_threshold_ms == 0 {
                1000
            } else {
                opts.slow_threshold_ms
            },
        };
        handles.push(std::thread::spawn(move || worker_bits.run()));
    }
    let mut panicked = false;
    for h in handles {
        if h.join().is_err() {
            panicked = true;
        }
    }
    drop(tx);
    drop(checkpoint);
    let (first_batch_ms, entries_100k_ms, emitter_panicked) = match emitter.join() {
        Ok((first, hundred_k)) => (first, hundred_k, false),
        Err(_) => (0, 0, true),
    };
    let mut folders = std::mem::replace(&mut *lock(&tree), FolderTree::new(Vec::new()));
    folders.finish(&mut lock(&seen));
    let issues_out = lock(&issues).clone();
    let cancelled = cancel.load(Ordering::Relaxed);
    if !cancelled {
        // Only a resumed walk restores sightings, so a fresh scan adds nothing.
        let orphaned = lock(&seen).claim_orphans();
        counters
            .ondisk
            .fetch_add(orphaned.ondisk, Ordering::Relaxed);
        counters
            .ondisk_deduped
            .fetch_add(orphaned.deduped, Ordering::Relaxed);
        counters
            .hardlinks_deduped
            .fetch_sub(orphaned.links, Ordering::Relaxed);
    }
    let unreadable = counters.unreadable.load(Ordering::Relaxed);
    let stats = ScanStats {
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
    };
    (stats, folders)
}

/// Resume walk with restored counters, seen-set, folder tree, and queue.
#[allow(clippy::too_many_arguments)]
pub(crate) fn resume_drive<F, N>(
    opts: &ScanOptions,
    cancel: Arc<AtomicBool>,
    skip: Arc<Mutex<HashSet<PathBuf>>>,
    floor: u64,
    resume: Arc<ResumeWalk>,
    seed: ResumeSeed,
    emit: F,
    note: N,
) -> (ScanStats, FolderTree)
where
    F: FnMut(&Entry) + Send + 'static,
    N: FnMut(CheckpointNote) + Send + 'static,
{
    drive(
        opts,
        cancel,
        skip,
        Some(floor),
        Some(resume),
        Some(seed),
        emit,
        note,
    )
}

/// State restored before a resumed walk.
pub(crate) struct ResumeSeed {
    pub tree: FolderTree,
    pub seen: Seen,
    pub stats: ScanStats,
    pub queued: Vec<(PathBuf, u64, u32)>,
    /// Issue samples already stored, so resumed caps stay honest.
    pub issues: Vec<crate::issues::ScanIssue>,
    /// Hidden logical bytes from deltas that survived payload deletion.
    pub hidden_logical: i64,
}

struct WorkerBits {
    shared: Shared,
    counters: Arc<Counters>,
    tx: std::sync::mpsc::SyncSender<ScanMsg>,
    seen: Arc<Mutex<Seen>>,
    tree: Arc<Mutex<FolderTree>>,
    cancel: Arc<AtomicBool>,
    mounts: Arc<HashSet<(u64, u64)>>,
    issues: Arc<Mutex<Vec<ScanIssue>>>,
    skip: Arc<Mutex<HashSet<PathBuf>>>,
    privacy: Arc<PrivacyMap>,
    checkpoint: Option<Arc<CheckpointScan>>,
    resume: Option<Arc<ResumeWalk>>,
    root: PathBuf,
    prune: bool,
    slow: u64,
}

impl WorkerBits {
    fn run(self) {
        let home = home_dir().as_bytes();
        let worker = Worker {
            shared: &self.shared,
            counters: &self.counters,
            tx: &self.tx,
            seen: &self.seen,
            tree: &self.tree,
            cancel: &self.cancel,
            mounts: &self.mounts,
            issues: &self.issues,
            skip: &self.skip,
            slow_threshold_ms: self.slow,
            prune_mounts: self.prune,
            root: self.root,
            home,
            privacy: self.privacy,
            checkpoint: self.checkpoint,
            resume: self.resume,
        };
        worker.run();
    }
}
