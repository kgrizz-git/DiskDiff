//! DiskDiff scan engine: C ABI over the Rust core.
//!
//! The app links this static library and drives it through `diskscan.h`.
//! Scans run on their own thread behind an opaque handle so the UI can
//! cancel and wait independently.

mod abi_types;
mod batch;
#[cfg(target_os = "macos")]
mod bulk;
mod checkpoint_abi;
mod checkpoint_buf;
mod checkpoint_note;
mod checkpoint_scan;
mod cli_support;
pub mod db;
pub mod entry;
pub mod filters;
mod folder_totals;
mod folders_abi;
mod incomplete_read;
mod issues;
mod measure;
mod mounts;
mod persist;
mod persist_run;
mod persist_scan;
mod privacy;
mod query;
mod query_sort;
mod rawpath;
pub mod resume;
mod resume_check;
mod resume_restore;
mod resume_walk;
pub mod rules;
pub mod scan;
mod scan_abi;
mod scan_drive;
mod scan_worker;
mod schema;
mod store_abi;
mod util;
mod volume_id;
mod writer;

use std::ffi::{c_char, c_int, c_void, CStr, CString};

pub(crate) use util::cstr;
use util::home_dir;

use std::sync::atomic::AtomicBool;
use std::sync::Mutex;
use std::thread::JoinHandle;

use db::{SealSummary, StoreResult};

pub use abi_types::{
    DiskBatchCb, DiskCheckpoint, DiskEntry, DiskMeasure, DiskOptions, DiskQueryOptions, DiskStats,
};
pub use checkpoint_abi::{
    diskscan_checkpoint_discard, diskscan_checkpoint_entries, diskscan_checkpoint_folders,
    diskscan_checkpoint_lookup, diskscan_resume_start,
};
pub use cli_support::{cli_persist, cli_resume_run, owner_identity_missing};
pub use entry::{Entry, Kind};
pub use folder_totals::{FolderTotal, FolderTree};
pub use folders_abi::{diskscan_measure, diskscan_scan_folders, diskscan_scan_folders_visible};
pub use issues::ScanIssue;
pub use query::diskscan_query_entries;
pub use scan::{ScanOptions, ScanStats};
pub use scan_abi::{
    diskscan_scan_cancel, diskscan_scan_free, diskscan_scan_skip, diskscan_scan_start,
    diskscan_scan_wait,
};
pub use store_abi::*;

#[derive(Clone, Copy)]
pub(crate) struct Cb {
    f: DiskBatchCb,
    user: *mut c_void,
}
// The callback and its user pointer are invoked by scan worker threads; the
// caller owns their lifetime until `diskscan_scan_wait` returns.
unsafe impl Send for Cb {}

pub(crate) enum DbMsg {
    Batch(Vec<Entry>),
    /// One visible entry, including directories, in scan-channel order.
    Visible(Entry),
    Note(crate::checkpoint_note::CheckpointNote),
    Folders(Vec<FolderTotal>),
    Root(FolderTotal),
    Finish {
        seal: bool,
        cancelled: bool,
        unreadable: i64,
        physical_ondisk: u64,
        mount_boundaries: u64,
        slow_dirs: i64,
        hidden_logical: i64,
        entries: i64,
        logical: i64,
        ondisk: i64,
        skipped: i64,
        issues: Vec<crate::issues::ScanIssue>,
    },
}

type DbOutcome = StoreResult<(Option<SealSummary>, i64)>;
type DbJoin = JoinHandle<DbOutcome>;

#[derive(Default, Clone, Copy)]
pub(crate) struct PersistOutcome {
    pub(crate) persisted: i64,
    pub(crate) snapshot_id: u64,
    pub(crate) run_id: i64,
}

pub struct ScanHandle {
    pub(crate) cancel: std::sync::Arc<AtomicBool>,
    pub(crate) skip: std::sync::Arc<Mutex<std::collections::HashSet<std::path::PathBuf>>>,
    pub(crate) scan_join: Mutex<Option<JoinHandle<ScanStats>>>,
    pub(crate) db_join: Mutex<Option<DbJoin>>,
    pub(crate) persist: std::sync::Arc<Mutex<PersistOutcome>>,
    /// Folder totals, available once the scan thread has finished.
    pub(crate) folders: std::sync::Arc<Mutex<Option<FolderTree>>>,
    /// Root privacy map used to refuse a skip the scan may not show.
    pub(crate) privacy: crate::privacy::PrivacyMap,
}

pub(crate) const ENGINE_VERSION: &str = "diskscan 0.1.0";

static VERSION_C: std::sync::OnceLock<CString> = std::sync::OnceLock::new();

#[no_mangle]
pub extern "C" fn diskscan_version() -> *const c_char {
    VERSION_C
        .get_or_init(|| CString::new(ENGINE_VERSION).expect("no NUL in version"))
        .as_ptr()
}

/// Lexical protection check (no filesystem access): 1 if the path is in a
/// protected class by name/path shape (FR-039/FR-040/FR-043), else 0. Cheap
/// enough for every streamed entry. The action path must use
/// `diskscan_trash_denylisted`, which also resolves the real path.
///
/// # Safety
/// `path` must be a valid C string.
#[no_mangle]
pub unsafe extern "C" fn diskscan_trash_denylisted_lexical(
    path: *const c_char,
    kind: c_int,
) -> c_int {
    if path.is_null() {
        return 1;
    }
    // Classification only: raw bytes are shown lossily, never trusted.
    let display = String::from_utf8_lossy(CStr::from_ptr(path).to_bytes());
    let home = home_dir();
    let k = if kind == 1 { Kind::Dir } else { Kind::File };
    c_int::from(rules::trash_path_denylisted(&display, k, home))
}

/// Junk classification for one path (FR-008/FR-031): 0 = none,
/// 1 = metadata junk, 2 = likely junk. `kind` is the DiskEntry kind.
///
/// # Safety
/// `path` must be a valid C string.
#[no_mangle]
pub unsafe extern "C" fn diskscan_junk_class(path: *const c_char, kind: c_int) -> c_int {
    if path.is_null() {
        return 0;
    }
    // Raw bytes: a non-UTF-8 name must still classify by its ASCII ancestors.
    let display = String::from_utf8_lossy(CStr::from_ptr(path).to_bytes());
    let k = if kind == 1 { Kind::Dir } else { Kind::File };
    match rules::junk_class(&display, k) {
        rules::JunkClass::Metadata => 1,
        rules::JunkClass::LikelyJunk => 2,
        rules::JunkClass::None => 0,
    }
}

/// 1 if the item is never trashable or delete-suggestible (FR-039/FR-040/
/// FR-043: VM/disk images, media libraries, in-flight files, sealed system
/// paths, other users' homes), else 0. Conservative: 1 on bad input. Uses
/// the cached current-user home directory.
///
/// # Safety
/// `path` must be a valid C string.
#[no_mangle]
pub unsafe extern "C" fn diskscan_trash_denylisted(path: *const c_char, kind: c_int) -> c_int {
    if path.is_null() {
        return 1;
    }
    // Raw bytes: filesystem paths are not always UTF-8.
    let raw = CStr::from_ptr(path).to_bytes();
    let p = std::path::PathBuf::from(
        <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(raw),
    );
    let home = home_dir();
    let _ = kind;
    // Resolve symlinks and relative components first; refuse if that fails.
    let Ok(real) = std::fs::canonicalize(&p) else {
        return 1;
    };
    let Ok(md) = std::fs::symlink_metadata(&real) else {
        return 1;
    };
    // Current kind, not the one remembered at scan time.
    let k = if md.is_dir() { Kind::Dir } else { Kind::File };
    let original = String::from_utf8_lossy(raw);
    let resolved = real.to_string_lossy();
    // Both the original path (bundle internals, even when a symlink resolves
    // outside) and the resolved target must be allowed.
    let blocked = rules::trash_path_denylisted(&original, k, home)
        || rules::trash_path_denylisted(&resolved, k, home);
    c_int::from(blocked)
}

#[cfg(test)]
#[path = "abi_tests.rs"]
mod tests;
