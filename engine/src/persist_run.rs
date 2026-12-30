//! Shared persist scan used by the C ABI and the CLI.
//!
//! The walk and the store thread share one channel. A checkpointed scan
//! keeps delivering visible entries to the store after the UI callback has
//! stopped for cancel. Folder totals and `root_total` are sent only when the
//! finished walk is complete, so a seal stores them.

use std::collections::HashSet;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};

use crate::batch::{deliver, Batch};
use crate::entry::Entry;
use crate::folder_totals::FolderTree;
use crate::persist::{self, PersistConfig};
use crate::scan::{scan_checkpointed, scan_with_folders, ScanOptions, ScanStats};
use crate::util::current_process_identity;
use crate::{Cb, DbMsg, PersistOutcome};

/// Store settings chosen before a persist scan starts.
pub(crate) struct PersistStart {
    pub db_path: PathBuf,
    pub container_id: String,
    pub floor_bytes: u64,
    pub full_keep: usize,
    pub tail_cap: usize,
    pub root: PathBuf,
    pub prune_mounts: bool,
}

impl PersistStart {
    /// Build the persist config. Checkpointing is chosen once from the root
    /// identity, matching `diskscan_scan_start`.
    pub(crate) fn config(&self) -> PersistConfig {
        PersistConfig {
            db_path: self.db_path.clone(),
            container_id: self.container_id.clone(),
            floor_bytes: self.floor_bytes,
            full_keep: self.full_keep,
            tail_cap: self.tail_cap,
            root: self.root.clone(),
            prune_mounts: self.prune_mounts,
            checkpointed: crate::volume_id::root_identity(&self.root).is_some(),
        }
    }
}

/// Run one persist scan to completion on the calling thread.
///
/// `ui` streams batches to a C callback when present. The CLI passes none.
/// Returns the scan stats, the folder tree, and the store outcome.
pub(crate) fn run_persist(
    opts: &ScanOptions,
    start: PersistStart,
    cancel: Arc<AtomicBool>,
    skip: Arc<Mutex<HashSet<PathBuf>>>,
    ui: Option<Cb>,
) -> (ScanStats, FolderTree, PersistOutcome) {
    // The walk and the manifest must spell the root the same way.
    let mut start = start;
    start.root = crate::rawpath::normalize_root(start.root);
    let opts = &ScanOptions {
        root: start.root.clone(),
        threads: opts.threads,
        prune_mounts: opts.prune_mounts,
        slow_threshold_ms: opts.slow_threshold_ms,
    };
    let cfg = start.config();
    let floor = cfg.floor_bytes;
    let checkpointed = cfg.checkpointed;
    let slot = Arc::new(Mutex::new(PersistOutcome::default()));
    let (tx, rx) = sync_channel::<DbMsg>(64);
    let persist_db = Arc::clone(&slot);
    let db = std::thread::spawn(move || persist::run(cfg, rx, persist_db));
    // Join the store even when the walk panics. The previous ABI joined the
    // store thread after a scan panic; dropping the sender ends the store.
    let walked = catch_unwind(AssertUnwindSafe(|| {
        walk(opts, floor, checkpointed, cancel, skip, ui, tx)
    }));
    let outcome = join_store(db, &slot);
    match walked {
        Ok((stats, tree)) => (stats, tree, outcome),
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

/// True when this process can record the owner a persist scan requires.
pub(crate) fn owner_ready() -> bool {
    current_process_identity().is_some()
}

fn walk(
    opts: &ScanOptions,
    floor: u64,
    checkpointed: bool,
    cancel: Arc<AtomicBool>,
    skip: Arc<Mutex<HashSet<PathBuf>>>,
    ui: Option<Cb>,
    tx: std::sync::mpsc::SyncSender<DbMsg>,
) -> (ScanStats, FolderTree) {
    let batch = ui.map(|cb| {
        Arc::new(Mutex::new(Batch {
            cb,
            cancel: Arc::clone(&cancel),
            paths: Vec::with_capacity(Batch::MAX),
            entries: Vec::with_capacity(Batch::MAX),
            rust_entries: Vec::with_capacity(Batch::MAX),
            db_tx: if checkpointed { None } else { Some(tx.clone()) },
        }))
    });
    let (stats, tree) = if checkpointed {
        let entry_tx = tx.clone();
        let note_tx = tx.clone();
        let batch_ui = batch.clone();
        let ui_cancel = Arc::clone(&cancel);
        scan_checkpointed(
            opts,
            Arc::clone(&cancel),
            skip,
            floor,
            None,
            move |e: &Entry| {
                let _ = entry_tx.send(DbMsg::Visible(e.clone()));
                if ui_cancel.load(Ordering::Relaxed) {
                    return;
                }
                if let Some(batch) = &batch_ui {
                    push_ui(batch, e);
                }
            },
            move |note| {
                let _ = note_tx.send(DbMsg::Note(note));
            },
        )
    } else if batch.is_some() {
        let batch_emit = batch.clone();
        let emit = move |e: &Entry| {
            if let Some(batch) = &batch_emit {
                push_ui(batch, e);
            }
        };
        scan_with_folders(opts, Arc::clone(&cancel), skip, emit)
    } else {
        // The CLI has no UI callback. A plain persist still has to stream
        // entry batches, because the plain writer ignores visible-entry notes.
        plain_cli_walk(opts, Arc::clone(&cancel), skip, tx.clone())
    };
    if let Some(batch) = &batch {
        let (flight, cb, db_tx, flag) = {
            let mut b = batch.lock().unwrap_or_else(|p| p.into_inner());
            (b.take(), b.cb, b.db_tx.take(), Arc::clone(&b.cancel))
        };
        if let Some(flight) = flight {
            deliver(flight, cb, db_tx, &flag);
        }
    }
    let mut stats = stats;
    if cancel.load(Ordering::Relaxed) {
        stats.cancelled = true;
        stats.complete = false;
    }
    if stats.complete {
        crate::folders_abi::store_folders(&tree, &tx);
    }
    let _ = tx.send(finish_msg(&stats));
    drop(tx);
    (stats, tree)
}

/// Stream a no-callback persist walk to the plain store writer.
fn plain_cli_walk(
    opts: &ScanOptions,
    cancel: Arc<AtomicBool>,
    skip: Arc<Mutex<HashSet<PathBuf>>>,
    tx: std::sync::mpsc::SyncSender<DbMsg>,
) -> (ScanStats, FolderTree) {
    let pending = Arc::new(Mutex::new(Vec::new()));
    let emit_pending = Arc::clone(&pending);
    let emit_tx = tx.clone();
    let walked = scan_with_folders(opts, cancel, skip, move |entry| {
        let mut buf = emit_pending.lock().unwrap_or_else(|p| p.into_inner());
        buf.push(entry.clone());
        if buf.len() >= Batch::MAX {
            let batch = std::mem::take(&mut *buf);
            drop(buf);
            let _ = emit_tx.send(DbMsg::Batch(batch));
        }
    });
    let rest = std::mem::take(&mut *pending.lock().unwrap_or_else(|p| p.into_inner()));
    if !rest.is_empty() {
        let _ = tx.send(DbMsg::Batch(rest));
    }
    walked
}

/// Push one entry and deliver the batch once it reaches the stream size.
fn push_ui(batch: &Arc<Mutex<Batch>>, entry: &Entry) {
    let (flight, cb, db_tx, cancel) = {
        let mut b = batch.lock().unwrap_or_else(|p| p.into_inner());
        b.push(entry);
        let flight = if b.full() { b.take() } else { None };
        (flight, b.cb, b.db_tx.clone(), Arc::clone(&b.cancel))
    };
    if let Some(flight) = flight {
        deliver(flight, cb, db_tx, &cancel);
    }
}

fn finish_msg(stats: &ScanStats) -> DbMsg {
    DbMsg::Finish {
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
    }
}

fn join_store(
    db: std::thread::JoinHandle<crate::db::StoreResult<(Option<crate::db::SealSummary>, i64)>>,
    slot: &Arc<Mutex<PersistOutcome>>,
) -> PersistOutcome {
    let joined = db.join();
    let mut out = *slot.lock().unwrap_or_else(|p| p.into_inner());
    match joined {
        Ok(Ok((summary, snap))) => {
            out.persisted = if summary.is_some() { 1 } else { 0 };
            out.snapshot_id = if summary.is_some() { snap as u64 } else { 0 };
        }
        _ => out.persisted = -1,
    }
    out
}
