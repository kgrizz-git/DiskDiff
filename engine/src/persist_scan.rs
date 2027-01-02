//! Checkpointed persist scan used by resume tests and later ABI callers.
//!
//! The walk and the store thread share one channel, so a directory
//! completion cannot overtake that directory's entries. The returned run id
//! is the run this scan inserted.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};

use crate::entry::Entry;
use crate::folder_totals::FolderTree;
use crate::persist::{self, PersistConfig};
use crate::scan::{scan_checkpointed, ScanOptions, ScanStats};
use crate::{DbMsg, PersistOutcome};

/// A floor of 0 means the default, which is what a checkpoint stores.
pub(crate) fn effective_floor(floor_bytes: u64) -> u64 {
    if floor_bytes == 0 {
        10 << 20
    } else {
        floor_bytes
    }
}

/// Run one persist scan that writes checkpoints when the volume identity is readable.
pub fn persist_checkpointed<F>(
    opts: &ScanOptions,
    db_path: &Path,
    container_id: &str,
    floor_bytes: u64,
    cancel: Arc<AtomicBool>,
    skip: Arc<Mutex<HashSet<PathBuf>>>,
    mut emit: F,
) -> Result<(ScanStats, FolderTree, i64), String>
where
    F: FnMut(&Entry) + Send + 'static,
{
    let opts = &ScanOptions {
        root: crate::rawpath::normalize_root(opts.root.clone()),
        threads: opts.threads,
        prune_mounts: opts.prune_mounts,
        slow_threshold_ms: opts.slow_threshold_ms,
    };
    let floor = effective_floor(floor_bytes);
    let cfg = PersistConfig {
        db_path: db_path.to_path_buf(),
        container_id: container_id.to_string(),
        floor_bytes: floor,
        full_keep: 2,
        tail_cap: 3,
        root: opts.root.clone(),
        prune_mounts: opts.prune_mounts,
        checkpointed: true,
    };
    let slot = Arc::new(Mutex::new(PersistOutcome::default()));
    let (tx, rx) = sync_channel::<DbMsg>(64);
    let persist_db = Arc::clone(&slot);
    let db = std::thread::spawn(move || persist::run(cfg, rx, persist_db));
    let entry_tx = tx.clone();
    let note_tx = tx.clone();
    let (mut stats, tree) = scan_checkpointed(
        opts,
        Arc::clone(&cancel),
        skip,
        floor,
        None,
        move |entry| {
            let _ = entry_tx.send(DbMsg::Visible(entry.clone()));
            emit(entry);
        },
        move |note| {
            let _ = note_tx.send(DbMsg::Note(note));
        },
    );
    if cancel.load(Ordering::Relaxed) {
        stats.cancelled = true;
        stats.complete = false;
    }
    if stats.complete {
        crate::folders_abi::store_folders(&tree, &tx);
    }
    let _ = tx.send(DbMsg::Finish {
        seal: stats.complete,
        cancelled: stats.cancelled,
        unreadable: stats.unreadable as i64,
        physical_ondisk: stats.ondisk_deduped,
        mount_boundaries: stats.mount_boundaries,
        slow_dirs: stats.slow_dirs as i64,
        hidden_logical: 0,
        entries: stats.entries as i64,
        logical: stats.logical_bytes as i64,
        ondisk: stats.ondisk_deduped as i64,
        skipped: stats.skipped_dirs as i64,
        issues: stats.issues.clone(),
    });
    drop(tx);
    match db.join() {
        Ok(Ok(_)) => {}
        Ok(Err(err)) => return Err(format!("persist scan failed: {err}")),
        Err(_) => return Err("persist scan writer panicked".into()),
    }
    let run_id = slot.lock().unwrap_or_else(|p| p.into_inner()).run_id;
    if run_id == 0 {
        return Err("persist scan did not start".into());
    }
    Ok((stats, tree, run_id))
}
