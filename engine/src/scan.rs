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
use crate::folder_totals::{DirSums, FolderTree, Seen};
use crate::issues::record_issue;
use crate::mounts;
use crate::privacy::PrivacyMap;
use crate::util::home_dir;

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
    /// mount points change it), and its folder-tree id.
    paths: VecDeque<(PathBuf, u64, u32)>,
    pending: u64,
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
    tree: &'a Arc<Mutex<FolderTree>>,
    cancel: &'a Arc<AtomicBool>,
    mounts: &'a Arc<HashSet<(u64, u64)>>,
    issues: &'a Arc<Mutex<Vec<(String, String)>>>,
    /// Subtrees the user asked to skip while the scan runs (FR-006).
    skip: &'a Arc<Mutex<HashSet<PathBuf>>>,
    slow_threshold_ms: u64,
    prune_mounts: bool,
    root: PathBuf,
    home: &'static [u8],
    /// Alias-aware FR-013 map resolved once for this scan root.
    privacy: Arc<PrivacyMap>,
}

impl Worker<'_> {
    fn record_issue(&self, path: &std::path::Path, detail: String) {
        if !self
            .privacy
            .hide_details(path.as_os_str().as_bytes(), self.home)
        {
            record_issue(self.issues, path, detail);
        }
    }

    fn handle(&self, e: Entry, parent_dev: u64, sums: &mut DirSums<'_>) {
        let hidden = self.privacy.hide_details(&e.path, self.home);
        let counters = self.counters;
        counters.entries.fetch_add(1, Ordering::Relaxed);
        counters
            .logical
            .fetch_add(e.size_logical, Ordering::Relaxed);
        match e.kind {
            Kind::File => counters.files.fetch_add(1, Ordering::Relaxed),
            Kind::Dir => counters.dirs.fetch_add(1, Ordering::Relaxed),
            Kind::Symlink => counters.symlinks.fetch_add(1, Ordering::Relaxed),
            Kind::Other => counters.other.fetch_add(1, Ordering::Relaxed),
        };
        // The du-comparable total dedupes hardlinks (du counts an inode once)
        // but counts clone paths separately; the physical total dedupes both.
        let mut count_du = true;
        let mut count_physically = true;
        if e.kind == Kind::File && (e.nlink > 1 || e.clone_id != 0) {
            let folder = (!hidden).then_some(sums.id);
            let (new_link, new_clone) = lock(self.seen).record(&e, folder);
            if !new_link {
                count_du = false;
                counters.hardlinks_deduped.fetch_add(1, Ordering::Relaxed);
            }
            count_physically = new_link && new_clone;
        } else if e.kind != Kind::Dir && !hidden {
            sums.add(&e);
        }
        sums.withheld |= hidden && e.kind != Kind::Dir;
        if count_du {
            counters.ondisk.fetch_add(e.size_ondisk, Ordering::Relaxed);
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
            let pruned = should_prune(
                self.prune_mounts,
                e.mount_point,
                e.dev,
                parent_dev,
                e.ino,
                self.mounts,
            );
            let id = lock(self.tree).add(sums.id, &e, hidden, pruned);
            if pruned {
                counters.mount_boundaries.fetch_add(1, Ordering::Relaxed);
                // Still stream the mount point itself: the counters above
                // include it, so the streamed rows must too.
                if !hidden {
                    let _ = self.tx.send(e);
                }
                return;
            }
            let path = PathBuf::from(OsStr::from_bytes(&e.path));
            let (lock, cvar) = &**self.shared;
            let mut q = lock.lock().unwrap_or_else(|p| p.into_inner());
            q.paths.push_back((path, e.dev, id));
            q.pending += 1;
            cvar.notify_one();
        }
        // The consumer callback runs on the emitter thread; this only blocks
        // on channel backpressure, never while holding an engine lock.
        if !hidden {
            let _ = self.tx.send(e);
        }
    }

    fn note_slow(&self, dir: &std::path::Path, started: Instant) {
        let elapsed = started.elapsed().as_millis() as u64;
        if elapsed >= self.slow_threshold_ms {
            self.counters.slow_dirs.fetch_add(1, Ordering::Relaxed);
            self.record_issue(dir, format!("slow directory: {elapsed} ms"));
        }
    }

    fn run(&self) {
        let mut bulk_buf: Vec<u8> = Vec::new();
        loop {
            if self.cancel.load(Ordering::Relaxed) {
                return;
            }
            let (dir, dir_dev, dir_id) = {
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
            let mut sums = DirSums::new(self.tree, dir_id);
            {
                let skipped = lock(self.skip);
                if skipped.iter().any(|s| dir.starts_with(s)) {
                    self.counters.skipped_dirs.fetch_add(1, Ordering::Relaxed);
                    drop(skipped);
                    self.record_issue(&dir, "skipped by user".to_string());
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
                // The selected root may itself be a symlink (supported); only
                // discovered children are opened without following.
                let no_follow = dir != self.root;
                let bulk = crate::bulk::read_dir(
                    &dir,
                    &mut bulk_buf,
                    self.cancel,
                    &skip_now,
                    no_follow,
                    |e| {
                        any = true;
                        self.handle(e, dir_dev, &mut sums);
                    },
                );
                match bulk {
                    Ok(out) => {
                        if out.malformed > 0 {
                            self.counters
                                .unreadable
                                .fetch_add(out.malformed, Ordering::Relaxed);
                        }
                        if out.stopped {
                            self.counters.skipped_dirs.fetch_add(1, Ordering::Relaxed);
                            self.record_issue(&dir, "skipped by user".to_string());
                        }
                        // A cancelled read also ends in Ok, so check the flag.
                        sums.complete = out.malformed == 0
                            && !out.stopped
                            && !self.cancel.load(Ordering::Relaxed);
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
                        self.record_issue(&dir, format!("bulk: {err}"));
                        continue;
                    }
                }
            }

            // A queued directory can be replaced before we get to it; never
            // follow a symlink planted in its place (the bulk path opens with
            // O_NOFOLLOW).
            if dir != self.root
                && !fs::symlink_metadata(&dir)
                    .map(|m| m.is_dir())
                    .unwrap_or(false)
            {
                self.counters.unreadable.fetch_add(1, Ordering::Relaxed);
                self.record_issue(&dir, "not a directory when opened".to_string());
                continue;
            }
            let rd = match fs::read_dir(&dir) {
                Ok(rd) => rd,
                Err(e) => {
                    self.counters.unreadable.fetch_add(1, Ordering::Relaxed);
                    self.record_issue(&dir, e.to_string());
                    continue;
                }
            };
            let mut complete = true;
            for dirent in rd {
                if self.cancel.load(Ordering::Relaxed) {
                    return;
                }
                if lock(self.skip)
                    .iter()
                    .any(|skipped| dir.starts_with(skipped))
                {
                    self.counters.skipped_dirs.fetch_add(1, Ordering::Relaxed);
                    self.record_issue(&dir, "skipped by user".to_string());
                    complete = false;
                    break;
                }
                let child = match dirent {
                    Ok(d) => d.path(),
                    Err(e) => {
                        self.counters.unreadable.fetch_add(1, Ordering::Relaxed);
                        self.record_issue(&dir, e.to_string());
                        complete = false;
                        continue;
                    }
                };
                // Never follow symlinks.
                let md = match fs::symlink_metadata(&child) {
                    Ok(md) => md,
                    Err(e) => {
                        self.counters.unreadable.fetch_add(1, Ordering::Relaxed);
                        self.record_issue(&child, e.to_string());
                        complete = false;
                        continue;
                    }
                };
                #[allow(unused_mut)]
                let mut entry = Entry::from_metadata(&child, &md);
                #[cfg(target_os = "macos")]
                crate::bulk::add_clone_id(&mut entry, &child);
                self.handle(entry, dir_dev, &mut sums);
            }
            sums.complete = complete;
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
            paths: VecDeque::from([(opts.root.clone(), root_dev, FolderTree::ROOT)]),
            pending: 1,
        }),
        Condvar::new(),
    ));
    let counters = Arc::new(Counters::default());
    let seen = Arc::new(Mutex::new(Seen::default()));
    let root_bytes = opts.root.as_os_str().as_bytes().to_vec();
    let tree = Arc::new(Mutex::new(FolderTree::new(root_bytes)));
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
    let root_path = opts.root.clone();
    // Resolve the scan root once so every worker shares the same alias map.
    let privacy = Arc::new(PrivacyMap::resolve(&opts.root));
    let mut handles = Vec::with_capacity(nthreads);
    for _ in 0..nthreads {
        let shared = Arc::clone(&shared);
        let counters = Arc::clone(&counters);
        let tx = tx.clone();
        let seen = Arc::clone(&seen);
        let tree = Arc::clone(&tree);
        let cancel = Arc::clone(&cancel);
        let mounts = Arc::clone(&mounts);
        let issues = Arc::clone(&issues);
        let skip = Arc::clone(&skip);
        let prune = opts.prune_mounts;
        let root = root_path.clone();
        let home = home_dir().as_bytes();
        let privacy = Arc::clone(&privacy);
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
                tree: &tree,
                cancel: &cancel,
                mounts: &mounts,
                issues: &issues,
                skip: &skip,
                slow_threshold_ms,
                prune_mounts: prune,
                root,
                home,
                privacy,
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
    // Every worker has been joined, so the tree is ours alone.
    let mut folders = std::mem::replace(&mut *lock(&tree), FolderTree::new(Vec::new()));
    folders.finish(&mut lock(&seen));
    let issues_out = issues.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let cancelled = cancel.load(Ordering::Relaxed);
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

#[cfg(test)]
#[path = "scan_tests.rs"]
mod tests;
