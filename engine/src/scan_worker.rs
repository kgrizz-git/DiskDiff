//! Directory workers for one scan.
//!
//! Workers pull directories from a shared queue and stream entries, and
//! checkpoint notes, through one serialized emitter.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Instant;

use crate::checkpoint_note::CheckpointNote;
use crate::checkpoint_scan::{CheckpointScan, ScanMsg};
use crate::entry::{Entry, Kind};
use crate::folder_totals::{DirSums, FolderTree, Seen};
use crate::issues::{record_issue, ScanIssue};
use crate::privacy::PrivacyMap;
use crate::resume_walk::ResumeWalk;

#[derive(Default)]
pub(crate) struct Counters {
    pub entries: AtomicU64,
    pub files: AtomicU64,
    pub dirs: AtomicU64,
    pub symlinks: AtomicU64,
    pub other: AtomicU64,
    pub logical: AtomicU64,
    pub ondisk: AtomicU64,
    pub ondisk_deduped: AtomicU64,
    pub hardlinks_deduped: AtomicU64,
    pub unreadable: AtomicU64,
    pub mount_boundaries: AtomicU64,
    pub slow_dirs: AtomicU64,
    pub skipped_dirs: AtomicU64,
}

impl Counters {
    /// Seed counters rebuilt from a checkpoint before a resumed walk.
    pub(crate) fn seed(&self, stats: &crate::scan::ScanStats) {
        self.entries.store(stats.entries, Ordering::Relaxed);
        self.files.store(stats.files, Ordering::Relaxed);
        self.dirs.store(stats.dirs, Ordering::Relaxed);
        self.symlinks.store(stats.symlinks, Ordering::Relaxed);
        self.other.store(stats.other, Ordering::Relaxed);
        self.logical.store(stats.logical_bytes, Ordering::Relaxed);
        self.ondisk.store(stats.ondisk_bytes, Ordering::Relaxed);
        self.ondisk_deduped
            .store(stats.ondisk_deduped, Ordering::Relaxed);
        self.hardlinks_deduped
            .store(stats.hardlinks_deduped, Ordering::Relaxed);
        self.unreadable.store(stats.unreadable, Ordering::Relaxed);
        self.mount_boundaries
            .store(stats.mount_boundaries, Ordering::Relaxed);
        self.slow_dirs.store(stats.slow_dirs, Ordering::Relaxed);
        self.skipped_dirs
            .store(stats.skipped_dirs, Ordering::Relaxed);
    }
}

pub(crate) struct Queue {
    /// Each queued directory with its own device, so mount pruning compares a
    /// child against its containing directory, and its folder-tree id.
    pub paths: std::collections::VecDeque<(PathBuf, u64, u32)>,
    pub pending: u64,
}

/// Owns the consumer callbacks. Runs on its own thread so no scan lock is
/// held across foreign code or channel backpressure.
pub(crate) struct Emitter<F, N>
where
    F: FnMut(&Entry),
    N: FnMut(CheckpointNote),
{
    pub cb: F,
    pub note: N,
    pub cancel: Arc<AtomicBool>,
    pub first_batch_ms: Option<u64>,
    pub streamed: u64,
    pub t100k_ms: Option<u64>,
    pub t0: Instant,
    /// Checkpoint scans keep draining after cancel so produced rows can flush.
    pub drain_after_cancel: bool,
}

impl<F, N> Emitter<F, N>
where
    F: FnMut(&Entry),
    N: FnMut(CheckpointNote),
{
    pub(crate) fn run(mut self, rx: std::sync::mpsc::Receiver<ScanMsg>) -> (u64, u64) {
        for msg in rx {
            let e = match msg {
                ScanMsg::Note(note) => {
                    (self.note)(note);
                    continue;
                }
                ScanMsg::Entry(e) => e,
            };
            let cancelled = self.cancel.load(Ordering::Relaxed);
            if cancelled && !self.drain_after_cancel {
                break;
            }
            // A checkpoint scan still delivers entries after cancel. The
            // matching directory completion is queued behind them.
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
pub(crate) fn should_prune(
    prune: bool,
    mount_point: bool,
    dev: u64,
    parent_dev: u64,
    ino: u64,
    mounts: &HashSet<(u64, u64)>,
) -> bool {
    prune && (mount_point || dev != parent_dev || mounts.contains(&(dev, ino)))
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panicked worker must not poison the rest of the scan.
    m.lock().unwrap_or_else(|p| p.into_inner())
}

pub(crate) type Shared = Arc<(Mutex<Queue>, Condvar)>;

fn finish_dir(shared: &Shared) {
    let (lock, cvar) = &**shared;
    let mut g = lock.lock().unwrap_or_else(|p| p.into_inner());
    g.pending -= 1;
    // Always wake waiters: on cancellation the queue may be non-empty and the
    // old "only when fully done" condition would lose the wakeup forever.
    cvar.notify_all();
}

/// Decrements the in-flight directory count even if the worker unwinds.
struct DirGuard<'a> {
    shared: &'a Shared,
}

impl Drop for DirGuard<'_> {
    fn drop(&mut self) {
        finish_dir(self.shared);
    }
}

pub(crate) struct Worker<'a> {
    pub shared: &'a Shared,
    pub counters: &'a Arc<Counters>,
    pub tx: &'a std::sync::mpsc::SyncSender<ScanMsg>,
    pub seen: &'a Arc<Mutex<Seen>>,
    pub tree: &'a Arc<Mutex<FolderTree>>,
    pub cancel: &'a Arc<AtomicBool>,
    pub mounts: &'a Arc<HashSet<(u64, u64)>>,
    pub issues: &'a Arc<Mutex<Vec<ScanIssue>>>,
    /// Subtrees the user asked to skip while the scan runs (FR-006).
    pub skip: &'a Arc<Mutex<HashSet<PathBuf>>>,
    pub slow_threshold_ms: u64,
    pub prune_mounts: bool,
    pub root: PathBuf,
    pub home: &'static [u8],
    /// Alias-aware FR-013 map resolved once for this scan root.
    pub privacy: Arc<PrivacyMap>,
    pub checkpoint: Option<Arc<CheckpointScan>>,
    /// Resume keeps completed and skipped directories and does not recount them.
    pub resume: Option<Arc<ResumeWalk>>,
}

impl Worker<'_> {
    fn record_issue(&self, path: &Path, detail: String) {
        if !self
            .privacy
            .hide_details(path.as_os_str().as_bytes(), self.home)
        {
            if let Some(issue) = record_issue(self.issues, path, detail) {
                if let Some(scan) = &self.checkpoint {
                    scan.issue(issue);
                }
            }
        }
    }

    fn listing_event(&self, dir: &Path, unreadable: bool, slow: bool) {
        if let Some(scan) = &self.checkpoint {
            scan.listing_event(dir.as_os_str().as_bytes(), unreadable, slow);
        }
    }

    fn handle(&self, e: Entry, parent_dev: u64, sums: &mut DirSums<'_>) {
        let hidden = self.privacy.hide_details(&e.path, self.home);
        // A restored completed or skipped child stays as stored. Do not count
        // it again, stream it again, or descend into it.
        if e.kind == Kind::Dir {
            if let Some(resume) = &self.resume {
                if resume.keep_child(&e.path) {
                    return;
                }
            }
        }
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
        // The du-comparable total dedupes hardlinks but counts clone paths
        // separately; the physical total dedupes both.
        let mut count_du = true;
        let mut count_physically = true;
        let mut scan_first = (true, true);
        if e.kind == Kind::File && (e.nlink > 1 || e.clone_id != 0) {
            let folder = (!hidden).then_some(sums.id);
            let (new_link, new_clone) = lock(self.seen).record(&e, folder);
            scan_first = (new_link, new_clone);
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
        // Stream the visible entry before its checkpoint notes so a later
        // completion cannot overtake the row.
        if !hidden {
            let _ = self.tx.send(ScanMsg::Entry(e.clone()));
        }
        if let Some(scan) = &self.checkpoint {
            if e.kind == Kind::File && (e.nlink > 1 || e.clone_id != 0) {
                // A withheld sighting stores only its nearest visible ancestor.
                let folder = (!hidden).then(|| lock(self.tree).path_of(sums.id));
                scan.identity(&e, hidden, folder.as_deref(), scan_first.0, scan_first.1);
            }
            if hidden {
                let du = if count_du { e.size_ondisk } else { 0 };
                let dedup = if count_physically { e.size_ondisk } else { 0 };
                scan.hidden_entry(&e, du, dedup);
            } else {
                let folder = lock(self.tree).path_of(sums.id);
                scan.subfloor(&folder, &e);
            }
        }
        if e.kind == Kind::Dir {
            let pruned = should_prune(
                self.prune_mounts,
                e.mount_point,
                e.dev,
                parent_dev,
                e.ino,
                self.mounts,
            );
            let id = lock(self.tree).add_or_reuse(sums.id, &e, hidden, pruned);
            if let Some(scan) = &self.checkpoint {
                let parent = lock(self.tree).path_of(sums.id);
                if pruned {
                    scan.mount_child(&parent, &e, hidden);
                } else {
                    scan.discover_dir(&parent, &e.path, e.dev, e.ino, hidden);
                }
            }
            if pruned {
                counters.mount_boundaries.fetch_add(1, Ordering::Relaxed);
                return;
            }
            let path = PathBuf::from(OsStr::from_bytes(&e.path));
            let (lock, cvar) = &**self.shared;
            let mut q = lock.lock().unwrap_or_else(|p| p.into_inner());
            q.paths.push_back((path, e.dev, id));
            q.pending += 1;
            cvar.notify_one();
        }
    }

    /// Record a user skip after some of the directory was already listed.
    fn note_skip(&self, dir: &Path) {
        if let Some(scan) = &self.checkpoint {
            let hidden = self
                .privacy
                .hide_details(dir.as_os_str().as_bytes(), self.home);
            let (dev, ino) = dir_identity(dir);
            scan.skipped(dir.as_os_str().as_bytes(), dev, ino, hidden);
        }
    }

    fn note_slow(&self, dir: &Path, started: Instant) {
        let elapsed = started.elapsed().as_millis() as u64;
        if elapsed >= self.slow_threshold_ms {
            self.counters.slow_dirs.fetch_add(1, Ordering::Relaxed);
            self.listing_event(dir, false, true);
            self.record_issue(dir, format!("slow directory: {elapsed} ms"));
        }
    }

    pub(crate) fn run(&self) {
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
                    // A skip restored from the checkpoint was counted already.
                    let restored = self
                        .resume
                        .as_ref()
                        .is_some_and(|r| r.kept_skip(dir.as_os_str().as_bytes()));
                    if !restored {
                        self.counters.skipped_dirs.fetch_add(1, Ordering::Relaxed);
                    }
                    drop(skipped);
                    if !restored {
                        self.record_issue(&dir, "skipped by user".to_string());
                    }
                    if let Some(scan) = &self.checkpoint {
                        let hidden = self
                            .privacy
                            .hide_details(dir.as_os_str().as_bytes(), self.home);
                        let (dev, ino) = dir_identity(&dir);
                        scan.skipped(dir.as_os_str().as_bytes(), dev, ino, hidden);
                    }
                    continue;
                }
            }
            // Integration tests can hold one directory closed until a withheld
            // sighting is checkpointed. Unset variables leave the walk unchanged.
            hold_listing(&dir, self.cancel);
            let dir_started = Instant::now();

            #[cfg(target_os = "macos")]
            {
                let mut any = false;
                let skip_now = || {
                    lock(self.skip)
                        .iter()
                        .any(|skipped| dir.starts_with(skipped))
                };
                // The selected root may itself be a symlink; only discovered
                // children are opened without following.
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
                            for _ in 0..out.malformed {
                                self.listing_event(&dir, true, false);
                            }
                        }
                        if out.stopped {
                            let restored = self
                                .resume
                                .as_ref()
                                .is_some_and(|r| r.kept_skip(dir.as_os_str().as_bytes()));
                            if !restored {
                                self.counters.skipped_dirs.fetch_add(1, Ordering::Relaxed);
                                self.record_issue(&dir, "skipped by user".to_string());
                            }
                            // Keep the partial listing. Resume must not drop
                            // entries that were already counted before the skip.
                            self.note_skip(&dir);
                        }
                        // A cancelled read also ends in Ok, so check the flag.
                        sums.complete = out.malformed == 0
                            && !out.stopped
                            && !self.cancel.load(Ordering::Relaxed);
                        self.note_slow(&dir, dir_started);
                        if let Some(scan) = &self.checkpoint {
                            scan.listing_finished(dir.as_os_str().as_bytes(), sums.complete);
                        }
                        continue;
                    }
                    Err((out, _)) if out.entries == 0 && out.malformed == 0 && !any => {
                        // Nothing usable: fall back to readdir+lstat below.
                    }
                    Err((out, err)) => {
                        self.counters
                            .unreadable
                            .fetch_add(1 + out.malformed, Ordering::Relaxed);
                        self.listing_event(&dir, true, false);
                        self.record_issue(&dir, format!("bulk: {err}"));
                        continue;
                    }
                }
            }

            // A queued directory can be replaced before we get to it; never
            // follow a symlink planted in its place.
            if dir != self.root
                && !fs::symlink_metadata(&dir)
                    .map(|m| m.is_dir())
                    .unwrap_or(false)
            {
                self.counters.unreadable.fetch_add(1, Ordering::Relaxed);
                self.listing_event(&dir, true, false);
                self.record_issue(&dir, "not a directory when opened".to_string());
                continue;
            }
            let rd = match fs::read_dir(&dir) {
                Ok(rd) => rd,
                Err(e) => {
                    self.counters.unreadable.fetch_add(1, Ordering::Relaxed);
                    self.listing_event(&dir, true, false);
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
                    let restored = self
                        .resume
                        .as_ref()
                        .is_some_and(|r| r.kept_skip(dir.as_os_str().as_bytes()));
                    if !restored {
                        self.counters.skipped_dirs.fetch_add(1, Ordering::Relaxed);
                        self.record_issue(&dir, "skipped by user".to_string());
                    }
                    self.note_skip(&dir);
                    complete = false;
                    break;
                }
                let child = match dirent {
                    Ok(d) => d.path(),
                    Err(e) => {
                        self.counters.unreadable.fetch_add(1, Ordering::Relaxed);
                        self.listing_event(&dir, true, false);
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
                        self.listing_event(&dir, true, false);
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
            if let Some(scan) = &self.checkpoint {
                scan.listing_finished(dir.as_os_str().as_bytes(), complete);
            }
        }
    }
}

/// Hold `dir` while the test gate file exists. Cancel releases the wait.
fn hold_listing(dir: &Path, cancel: &AtomicBool) {
    let Some(gate) = std::env::var_os("DISKSCAN_LIST_GATE") else {
        return;
    };
    if dir.as_os_str() != gate.as_os_str() {
        return;
    }
    let Some(flag) = std::env::var_os("DISKSCAN_LIST_HOLD") else {
        return;
    };
    while Path::new(&flag).exists() && !cancel.load(Ordering::Relaxed) {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Device and inode of a directory, without following a final symlink.
fn dir_identity(dir: &Path) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(dir)
        .map(|m| (m.dev(), m.ino()))
        .unwrap_or((0, 0))
}
