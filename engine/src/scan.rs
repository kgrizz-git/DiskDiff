//! Parallel filesystem walker.
//!
//! Bounded parallel directory work: workers pull directories from a shared
//! queue, stream entries through one serialized emitter, and (optionally)
//! stop at real mount points. APFS firmlinks are not mount points and are
//! traversed. Hardlinked inodes are deduplicated for the physical total;
//! clone-ID dedup joins in the identity pass.

use std::collections::{HashSet, VecDeque};
use std::fs;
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
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ScanStats {
    pub entries: u64,
    pub files: u64,
    pub dirs: u64,
    pub symlinks: u64,
    pub other: u64,
    pub logical_bytes: u64,
    /// Sum over every path (comparable to `du`).
    pub ondisk_bytes: u64,
    /// Physical footprint: hardlinked inodes counted once (clones join later).
    pub ondisk_deduped: u64,
    pub hardlinks_deduped: u64,
    pub unreadable: u64,
    pub mount_boundaries: u64,
    pub cancelled: bool,
    pub complete: bool,
    pub duration_ms: u64,
    pub first_batch_ms: u64,
    pub entries_100k_ms: u64,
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
}

struct Queue {
    paths: VecDeque<PathBuf>,
    pending: u64,
}

#[derive(Default)]
struct Seen {
    hardlinks: HashSet<(u64, u64)>,
}

struct Emitter<F: FnMut(&Entry)> {
    cb: F,
    first_batch_ms: Option<u64>,
    streamed: u64,
    t100k_ms: Option<u64>,
    t0: Instant,
}

impl<F: FnMut(&Entry)> Emitter<F> {
    fn emit(&mut self, e: &Entry) {
        if self.first_batch_ms.is_none() {
            self.first_batch_ms = Some(self.t0.elapsed().as_millis() as u64);
        }
        (self.cb)(e);
        self.streamed += 1;
        if self.t100k_ms.is_none() && self.streamed >= 100_000 {
            self.t100k_ms = Some(self.t0.elapsed().as_millis() as u64);
        }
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

#[allow(clippy::too_many_arguments)]
fn worker<F: FnMut(&Entry) + Send>(
    shared: &Shared,
    counters: &Arc<Counters>,
    emitter: &Arc<Mutex<Emitter<F>>>,
    seen: &Arc<Mutex<Seen>>,
    cancel: &Arc<AtomicBool>,
    mounts: &Arc<HashSet<(u64, u64)>>,
    prune_mounts: bool,
) {
    loop {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let dir = {
            let (lock, cvar) = &**shared;
            let mut g = lock.lock().unwrap_or_else(|p| p.into_inner());
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                if let Some(p) = g.paths.pop_front() {
                    break p;
                }
                if g.pending == 0 {
                    cvar.notify_all();
                    return;
                }
                g = cvar.wait(g).unwrap_or_else(|p| p.into_inner());
            }
        };
        let _guard = DirGuard { shared };
        let rd = match fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(_) => {
                counters.unreadable.fetch_add(1, Ordering::Relaxed);
                continue;
            }
        };
        for dirent in rd {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let child = match dirent {
                Ok(d) => d.path(),
                Err(_) => {
                    counters.unreadable.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
            };
            // Never follow symlinks.
            let md = match fs::symlink_metadata(&child) {
                Ok(md) => md,
                Err(_) => {
                    counters.unreadable.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
            };
            let e = Entry::from_metadata(&child, &md);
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
            if e.kind == Kind::File && e.nlink > 1 {
                let mut s = lock(seen);
                if !s.hardlinks.insert((e.dev, e.ino)) {
                    count_physically = false;
                    counters.hardlinks_deduped.fetch_add(1, Ordering::Relaxed);
                }
            }
            if count_physically {
                counters
                    .ondisk_deduped
                    .fetch_add(e.size_ondisk, Ordering::Relaxed);
            }
            {
                let mut em = lock(emitter);
                em.emit(&e);
            }
            if e.kind == Kind::Dir {
                if prune_mounts && mounts.contains(&(e.dev, e.ino)) {
                    counters.mount_boundaries.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                let (lock, cvar) = &**shared;
                let mut g = lock.lock().unwrap_or_else(|p| p.into_inner());
                g.paths.push_back(child);
                g.pending += 1;
                cvar.notify_one();
            }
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
    let t0 = Instant::now();
    let mounts = Arc::new(if opts.prune_mounts {
        mounts::mount_roots()
    } else {
        HashSet::new()
    });
    let shared: Shared = Arc::new((
        Mutex::new(Queue {
            paths: VecDeque::from([opts.root.clone()]),
            pending: 1,
        }),
        Condvar::new(),
    ));
    let counters = Arc::new(Counters::default());
    let seen = Arc::new(Mutex::new(Seen::default()));
    let emitter = Arc::new(Mutex::new(Emitter {
        cb: emit,
        first_batch_ms: None,
        streamed: 0,
        t100k_ms: None,
        t0,
    }));
    let nthreads = opts.threads.clamp(1, 64);
    let mut handles = Vec::with_capacity(nthreads);
    for _ in 0..nthreads {
        let shared = Arc::clone(&shared);
        let counters = Arc::clone(&counters);
        let emitter = Arc::clone(&emitter);
        let seen = Arc::clone(&seen);
        let cancel = Arc::clone(&cancel);
        let mounts = Arc::clone(&mounts);
        let prune = opts.prune_mounts;
        handles.push(std::thread::spawn(move || {
            worker(&shared, &counters, &emitter, &seen, &cancel, &mounts, prune)
        }));
    }
    let mut panicked = false;
    for h in handles {
        if h.join().is_err() {
            panicked = true;
        }
    }
    let em = lock(&emitter);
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
        cancelled,
        complete: !cancelled && unreadable == 0 && !panicked,
        duration_ms: t0.elapsed().as_millis() as u64,
        first_batch_ms: em.first_batch_ms.unwrap_or(0),
        entries_100k_ms: em.t100k_ms.unwrap_or(0),
    }
}
