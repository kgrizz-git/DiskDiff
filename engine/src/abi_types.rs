//! C ABI data types shared by the header and the Rust side.

use std::ffi::{c_char, c_int, c_uint, c_void};

use crate::scan::ScanStats;

/// One streamed entry. `path` is valid only during the callback.
#[repr(C)]
pub struct DiskEntry {
    pub path: *const c_char,
    pub path_len: u32,
    pub kind: u8,
    /// For folders: 0 = size unknown, 1 = descendant total, 2 = the total is a
    /// lower bound. Always 0 for other kinds.
    pub folder_size: u8,
    pub dev: u64,
    pub ino: u64,
    pub clone_id: u64,
    pub nlink: u64,
    pub size_logical: u64,
    pub size_ondisk: u64,
    pub birth_unix_ns: u64,
    pub mtime_unix_ns: u64,
}

/// Aggregate scan statistics. Live counters are raw progress (they include
/// metadata files such as AppleDouble); a sealed snapshot's `entry_count` is
/// the content count, which excludes AppleDouble (FR-008).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DiskStats {
    pub entries: u64,
    pub files: u64,
    pub dirs: u64,
    pub symlinks: u64,
    pub other: u64,
    pub logical_bytes: u64,
    pub ondisk_bytes: u64,
    pub ondisk_deduped: u64,
    pub hardlinks_deduped: u64,
    pub unreadable: u64,
    pub mount_boundaries: u64,
    pub cancelled: c_int,
    pub complete: c_int,
    pub duration_ms: u64,
    pub first_batch_ms: u64,
    pub entries_100k_ms: u64,
    /// 1 = snapshot sealed, 0 = not persisted/discarded, -1 = store error.
    pub persisted: i64,
    pub snapshot_id: u64,
    pub slow_dirs: u64,
    pub skipped_dirs: u64,
    /// Scan run row for the issues/finalization recorded by this scan.
    pub run_id: i64,
}

/// Set in `DiskEntry::folder_size` when the total includes shared content.
pub(crate) const FOLDER_SHARED: u8 = 4;

/// `DiskEntry::folder_size` for a computed total.
pub(crate) fn folder_size_state(partial: bool, shared: bool) -> u8 {
    let state = if partial { 2 } else { 1 };
    if shared {
        state | FOLDER_SHARED
    } else {
        state
    }
}

/// Measured size of Trash candidates (see `diskscan_measure`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiskMeasure {
    pub logical: u64,
    pub ondisk: u64,
    /// On-disk bytes this item adds to the selection beyond the items before
    /// it, so these add up to the selection total. In `out_total`: `ondisk`.
    pub added_ondisk: u64,
    /// Non-zero: some content could not be read, so the sizes are lower bounds.
    pub partial: c_int,
    /// Non-zero: contains hardlinked or cloned files.
    pub shared: c_int,
}

impl From<ScanStats> for DiskStats {
    fn from(s: ScanStats) -> Self {
        DiskStats {
            entries: s.entries,
            files: s.files,
            dirs: s.dirs,
            symlinks: s.symlinks,
            other: s.other,
            logical_bytes: s.logical_bytes,
            ondisk_bytes: s.ondisk_bytes,
            ondisk_deduped: s.ondisk_deduped,
            hardlinks_deduped: s.hardlinks_deduped,
            unreadable: s.unreadable,
            mount_boundaries: s.mount_boundaries,
            cancelled: s.cancelled as c_int,
            complete: s.complete as c_int,
            duration_ms: s.duration_ms,
            first_batch_ms: s.first_batch_ms,
            entries_100k_ms: s.entries_100k_ms,
            persisted: 0,
            snapshot_id: 0,
            slow_dirs: s.slow_dirs,
            skipped_dirs: s.skipped_dirs,
            run_id: 0,
        }
    }
}

#[derive(Clone, Copy)]
#[repr(C)]
pub struct DiskQueryOptions {
    pub db_path: *const c_char,
    pub root: *const c_char,
    pub extension: *const c_char,
    pub name: *const c_char,
    pub snapshot_id: u64,
    pub size_floor: u64,
    pub created_cutoff_ns: i64,
    pub modified_cutoff_ns: i64,
    pub kind_filter: i32,
    pub show_metadata: i32,
    pub show_likely_junk: i32,
    pub size_basis: i32,
    pub sort_order: i32,
    pub max_depth: i32,
    pub limit: u32,
    pub sort_ascending: u32,
    pub exclude_hex: *const c_char,
}

impl Default for DiskQueryOptions {
    fn default() -> Self {
        DiskQueryOptions {
            db_path: std::ptr::null(),
            root: std::ptr::null(),
            extension: std::ptr::null(),
            name: std::ptr::null(),
            snapshot_id: 0,
            size_floor: 0,
            created_cutoff_ns: 0,
            modified_cutoff_ns: 0,
            kind_filter: 0,
            show_metadata: 0,
            show_likely_junk: 1,
            size_basis: 0,
            sort_order: 0,
            max_depth: 0,
            limit: 0,
            sort_ascending: 0,
            exclude_hex: std::ptr::null(),
        }
    }
}

#[repr(C)]
pub struct DiskOptions {
    /// NUL-terminated UTF-8 root path.
    pub root: *const c_char,
    pub threads: c_uint,
    /// Non-zero: do not descend into mount points (other filesystems).
    /// APFS firmlinks are still traversed.
    pub prune_mounts: c_int,
    /// Optional SQLite database path (NULL = no persistence).
    pub db_path: *const c_char,
    /// Container id for the stored snapshot (required with `db_path`).
    pub container_id: *const c_char,
    /// Sub-floor threshold (0 = 10 MiB).
    pub floor_bytes: u64,
    /// Full snapshots retained (0 = 2).
    pub full_keep: c_uint,
    /// Rollup-only tail snapshots retained (0 = 3).
    pub tail_cap: c_uint,
}

impl Default for DiskOptions {
    fn default() -> Self {
        DiskOptions {
            root: std::ptr::null(),
            threads: 1,
            prune_mounts: 1,
            db_path: std::ptr::null(),
            container_id: std::ptr::null(),
            floor_bytes: 0,
            full_keep: 0,
            tail_cap: 0,
        }
    }
}

// Layout parity with diskscan.h (64-bit targets); the header carries matching
// _Static_asserts.
const _: () = {
    assert!(std::mem::size_of::<DiskEntry>() == 80);
    assert!(std::mem::size_of::<DiskStats>() == 160);
    assert!(std::mem::size_of::<DiskOptions>() == 48);
    assert!(std::mem::offset_of!(DiskEntry, folder_size) == 13);
    assert!(std::mem::size_of::<DiskMeasure>() == 32);
    assert!(std::mem::offset_of!(DiskEntry, dev) == 16);
    assert!(std::mem::offset_of!(DiskEntry, birth_unix_ns) == 64);
    assert!(std::mem::offset_of!(DiskStats, cancelled) == 88);
    assert!(std::mem::offset_of!(DiskStats, duration_ms) == 96);
    assert!(std::mem::offset_of!(DiskStats, persisted) == 120);
    assert!(std::mem::offset_of!(DiskStats, snapshot_id) == 128);
    assert!(std::mem::offset_of!(DiskStats, slow_dirs) == 136);
    assert!(std::mem::offset_of!(DiskStats, skipped_dirs) == 144);
    assert!(std::mem::offset_of!(DiskStats, run_id) == 152);
    assert!(std::mem::size_of::<DiskQueryOptions>() == 104);
    assert!(std::mem::offset_of!(DiskQueryOptions, snapshot_id) == 32);
    assert!(std::mem::offset_of!(DiskQueryOptions, size_floor) == 40);
    assert!(std::mem::offset_of!(DiskQueryOptions, created_cutoff_ns) == 48);
    assert!(std::mem::offset_of!(DiskQueryOptions, kind_filter) == 64);
    assert!(std::mem::offset_of!(DiskQueryOptions, limit) == 88);
    assert!(std::mem::offset_of!(DiskQueryOptions, exclude_hex) == 96);
    assert!(std::mem::size_of::<DiskCheckpoint>() == 80);
    assert!(std::mem::offset_of!(DiskCheckpoint, snapshot_id) == 8);
    assert!(std::mem::offset_of!(DiskCheckpoint, floor_bytes) == 32);
};

/// One incomplete checkpoint returned by `diskscan_checkpoint_lookup`.
/// `incomplete` is 1. `blocked` is 1 when the run is still running.
/// `status` is 1 cancelled, 2 partial, 3 failed, 4 interrupted, 5 running.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DiskCheckpoint {
    pub run_id: i64,
    pub snapshot_id: u64,
    pub blocked: c_int,
    pub incomplete: c_int,
    pub status: c_int,
    pub prune_mounts: c_int,
    pub floor_bytes: u64,
    pub entries: u64,
    pub logical_bytes: u64,
    pub ondisk_bytes: u64,
    pub unreadable: u64,
    pub skipped_dirs: u64,
}

/// Streamed batch callback. It may be invoked from any scan worker thread
/// (calls are serialized). Return 0 to continue, non-zero to cancel.
/// Do NOT call `diskscan_scan_wait` or `diskscan_scan_free` from inside it.
pub type DiskBatchCb =
    extern "C" fn(entries: *const DiskEntry, n: usize, user: *mut c_void) -> c_int;
