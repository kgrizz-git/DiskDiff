//! Parallel filesystem walker.
//!
//! Bounded parallel directory work: workers pull directories from a shared
//! queue, stream entries through one serialized emitter, and stop at mount
//! points when `stay_on_device` is set (a container scan must not wander into
//! other filesystems). Hardlinked inodes are deduplicated for the physical
//! total; clone-ID dedup joins in the identity pass.

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use crate::entry::{Entry, Kind};

#[derive(Clone, Debug)]
pub struct ScanOptions {
    pub root: PathBuf,
    pub threads: usize,
    /// Do not cross mount points (`st_dev` changes).
    pub stay_on_device: bool,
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
    first_batch_ms: u64,
    streamed: u64,
    t100k_ms: u64,
    t0: Instant,
}

impl<F: FnMut(&Entry)> Emitter<F> {
    fn emit(&mut self, e: &Entry) {
        if self.first_batch_ms == 0 {
            self.first_batch_ms = self.t0.elapsed().as_millis() as u64;
        }
        (self.cb)(e);
        self.streamed += 1;
        if self.t100k_ms == 0 && self.streamed >= 100_000 {
            self.t100k_ms = self.t0.elapsed().as_millis() as u64;
        }
    }
}

type Shared = Arc<(Mutex<Queue>, Condvar)>;

fn finish_dir(shared: &Shared) {
    let (lock, cvar) = &**shared;
    let mut g = lock.lock().unwrap();
    g.pending -= 1;
    if g.pending == 0 && g.paths.is_empty() {
        cvar.notify_all();
    }
}

#[allow(clippy::too_many_arguments)]
fn worker<F: FnMut(&Entry) + Send>(
    shared: &Shared,
    counters: &Arc<Counters>,
    emitter: &Arc<Mutex<Emitter<F>>>,
    seen: &Arc<Mutex<Seen>>,
    cancel: &Arc<AtomicBool>,
    root_dev: u64,
    stay_on_device: bool,
) {
    loop {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let dir = {
            let (lock, cvar) = &**shared;
            let mut g = lock.lock().unwrap();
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
                g = cvar.wait(g).unwrap();
            }
        };
        let rd = match fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(_) => {
                counters.unreadable.fetch_add(1, Ordering::Relaxed);
                finish_dir(shared);
                continue;
            }
        };
        for dirent in rd {
            if cancel.load(Ordering::Relaxed) {
                finish_dir(shared);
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
                let mut s = seen.lock().unwrap();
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
                let mut em = emitter.lock().unwrap();
                em.emit(&e);
            }
            if e.kind == Kind::Dir {
                if stay_on_device && e.dev != root_dev {
                    counters.mount_boundaries.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                let (lock, cvar) = &**shared;
                let mut g = lock.lock().unwrap();
                g.paths.push_back(child);
                g.pending += 1;
                cvar.notify_one();
            }
        }
        finish_dir(shared);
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
    let root = opts.root.clone();
    let root_dev = fs::symlink_metadata(&root)
        .map(|m| std::os::unix::fs::MetadataExt::dev(&m))
        .unwrap_or(0);
    let shared: Shared = Arc::new((
        Mutex::new(Queue {
            paths: VecDeque::from([root]),
            pending: 1,
        }),
        Condvar::new(),
    ));
    let counters = Arc::new(Counters::default());
    let seen = Arc::new(Mutex::new(Seen::default()));
    let emitter = Arc::new(Mutex::new(Emitter {
        cb: emit,
        first_batch_ms: 0,
        streamed: 0,
        t100k_ms: 0,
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
        let stay = opts.stay_on_device;
        handles.push(std::thread::spawn(move || {
            worker(&shared, &counters, &emitter, &seen, &cancel, root_dev, stay)
        }));
    }
    for h in handles {
        let _ = h.join();
    }
    let em = emitter.lock().unwrap();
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
        complete: !cancelled && unreadable == 0,
        duration_ms: t0.elapsed().as_millis() as u64,
        first_batch_ms: em.first_batch_ms,
        entries_100k_ms: em.t100k_ms,
    }
}
