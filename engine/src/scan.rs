//! Parallel filesystem walker.
//!
//! Bounded parallel directory work: workers pull directories from a shared
//! queue, stream entries through one serialized emitter, and (optionally)
//! stop at real mount points. APFS firmlinks are not mount points and are
//! traversed. On macOS each directory is read with `getattrlistbulk` (falling
//! back to `readdir`+`lstat` if bulk yields nothing); hardlinked inodes and
//! APFS clone groups are deduplicated for the physical total.
//!
//! The worker loop lives in `scan_worker` and `scan_drive` so this module
//! stays under the source cap. Checkpoint notes, when enabled, travel on the
//! same channel as entries.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use crate::entry::Entry;
use crate::folder_totals::FolderTree;
use crate::issues::ScanIssue;

pub use crate::scan_drive::{scan, scan_with_folders, scan_with_skip};
#[cfg(test)]
pub(crate) use crate::scan_worker::should_prune;
#[cfg(test)]
use std::fs;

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
    pub issues: Vec<ScanIssue>,
}

/// Walk used by a checkpointed persist scan. Notes are delivered in channel
/// order with the entries they describe.
pub(crate) fn scan_checkpointed<F, N>(
    opts: &ScanOptions,
    cancel: Arc<AtomicBool>,
    skip: Arc<Mutex<HashSet<PathBuf>>>,
    floor: u64,
    resume: Option<Arc<crate::resume_walk::ResumeWalk>>,
    emit: F,
    note: N,
) -> (ScanStats, FolderTree)
where
    F: FnMut(&Entry) + Send + 'static,
    N: FnMut(crate::checkpoint_note::CheckpointNote) + Send + 'static,
{
    crate::scan_drive::scan_checkpointed(opts, cancel, skip, floor, resume, emit, note)
}

#[cfg(test)]
#[path = "scan_tests.rs"]
mod tests;
