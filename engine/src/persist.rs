//! Persist pipeline for a scan that writes the local store.
//!
//! The run starts only after this process records its owner identity. A
//! cancel, partial, or failed finish keeps the snapshot when a checkpoint
//! was written, and otherwise discards it.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::checkpoint_buf::{CheckpointBuf, CheckpointSpec};
use crate::db::{CheckpointCounters, SealSummary, Store, StoreResult};
use crate::folder_totals::FolderTotal;
use crate::util::{current_process_identity, unix_now};
use crate::{DbMsg, PersistOutcome, ENGINE_VERSION};

/// Store location and retention for one persist scan.
pub(crate) struct PersistConfig {
    pub db_path: PathBuf,
    pub container_id: String,
    pub floor_bytes: u64,
    pub full_keep: usize,
    pub tail_cap: usize,
    pub root: PathBuf,
    pub prune_mounts: bool,
    /// Chosen once, before the scan and the writer start. A later identity
    /// read must not switch the writer onto the other message types.
    pub checkpointed: bool,
}

/// Outcome collected while the scan thread streams rows.
struct FinishState {
    seal: bool,
    cancelled: bool,
    unreadable: i64,
    physical: u64,
    mounts: u64,
    slow: i64,
    issues: Vec<crate::issues::ScanIssue>,
    counters: CheckpointCounters,
    folders: Vec<FolderTotal>,
    root_total: Option<FolderTotal>,
}

/// Continue a reopened checkpoint on its existing run and snapshot.
pub(crate) fn continue_snapshot(
    cfg: PersistConfig,
    rx: Receiver<DbMsg>,
    run: i64,
    snap: i64,
    identities: &[crate::db::CheckpointIdentity],
    counters: CheckpointCounters,
) -> StoreResult<(Option<SealSummary>, i64)> {
    let mut store = Store::open(&cfg.db_path)?;
    let outcome = write_checkpointed_seeded(&mut store, &cfg, &rx, run, snap, identities, counters);
    if outcome.is_err() {
        let _ = store.finish_incomplete_scan(run, snap, "failed", 0, 0, unix_now(), &[]);
    }
    outcome
}

/// Write scan batches until finish. Returns the seal summary when the
/// snapshot was sealed.
pub(crate) fn run(
    cfg: PersistConfig,
    rx: Receiver<DbMsg>,
    persist_db: Arc<Mutex<PersistOutcome>>,
) -> StoreResult<(Option<SealSummary>, i64)> {
    let mut store = Store::open(&cfg.db_path)?;
    let now = unix_now();
    let run = store.begin_persist_run(
        &cfg.container_id,
        ENGINE_VERSION,
        "[]",
        now,
        current_process_identity(),
    )?;
    // Publish the run id before any batch is written so wait can
    // hand the app a run-scoped remediation query even on error.
    {
        let mut out = persist_db.lock().unwrap_or_else(|p| p.into_inner());
        out.run_id = run;
    }
    let snap = match store.insert_snapshot(run, &cfg.container_id, now, false, ENGINE_VERSION, "[]")
    {
        Ok(snap) => snap,
        Err(e) => {
            let _ = store.finish_scan_run(run, "failed", 0, 0, unix_now());
            return Err(e);
        }
    };
    let outcome = write_scan(&mut store, &cfg, &rx, run, snap);
    if outcome.is_err() {
        // A failed scan keeps a checkpoint it already wrote. With no
        // checkpoint the snapshot is discarded and the run is failed.
        let _ = store.finish_incomplete_scan(run, snap, "failed", 0, 0, unix_now(), &[]);
        let _ = store.prune_partial_runs(20);
    }
    outcome
}

fn write_scan(
    store: &mut Store,
    cfg: &PersistConfig,
    rx: &Receiver<DbMsg>,
    run: i64,
    snap: i64,
) -> StoreResult<(Option<SealSummary>, i64)> {
    if cfg.checkpointed {
        write_checkpointed(store, cfg, rx, run, snap)
    } else {
        write_plain(store, cfg, rx, run, snap)
    }
}

fn write_plain(
    store: &mut Store,
    cfg: &PersistConfig,
    rx: &Receiver<DbMsg>,
    run: i64,
    snap: i64,
) -> StoreResult<(Option<SealSummary>, i64)> {
    let mut finish = FinishState::new();
    {
        let mut w = store.start_snapshot_writer(snap, &cfg.container_id, cfg.floor_bytes);
        for msg in rx {
            match msg {
                DbMsg::Batch(v) => w.push_batch(&v)?,
                DbMsg::Folders(v) => w.push_folders(&v)?,
                DbMsg::Root(total) => w.set_root_total(total),
                DbMsg::Finish { .. } => {
                    finish.take_finish(msg);
                    break;
                }
                DbMsg::Visible(_) | DbMsg::Note(_) => {}
            }
        }
        if finish.seal {
            let summary = seal_writer(w, run, &finish)?;
            let _ = store.apply_retention(cfg.full_keep, cfg.tail_cap);
            let _ = store.prune_partial_runs(20);
            return Ok((Some(summary), snap));
        }
    }
    finish_kept(store, cfg, run, snap, &finish)
}

fn write_checkpointed(
    store: &mut Store,
    cfg: &PersistConfig,
    rx: &Receiver<DbMsg>,
    run: i64,
    snap: i64,
) -> StoreResult<(Option<SealSummary>, i64)> {
    let counters = CheckpointCounters::default();
    write_checkpointed_seeded(store, cfg, rx, run, snap, &[], counters)
}

fn write_checkpointed_seeded(
    store: &mut Store,
    cfg: &PersistConfig,
    rx: &Receiver<DbMsg>,
    run: i64,
    snap: i64,
    identities: &[crate::db::CheckpointIdentity],
    counters: CheckpointCounters,
) -> StoreResult<(Option<SealSummary>, i64)> {
    let Some((dev, uuid)) = crate::volume_id::root_identity(&cfg.root) else {
        return Err(crate::db::StoreError::CheckpointRejected);
    };
    let mut buf = CheckpointBuf::new(CheckpointSpec {
        run_id: run,
        snapshot_id: snap,
        container_id: cfg.container_id.clone(),
        root: cfg.root.as_os_str().as_encoded_bytes().to_vec(),
        root_dev: dev,
        volume_uuid: uuid,
        engine_version: ENGINE_VERSION.to_string(),
        floor_bytes: cfg.floor_bytes,
        prune_mounts: cfg.prune_mounts,
    });
    buf.seed_writer(identities);
    buf.seed_non_utf8(store.stored_non_utf8_count(run)?);
    buf.seed_counters(counters);
    let mut finish = FinishState::new();
    loop {
        let msg = match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(msg) => msg,
            Err(RecvTimeoutError::Timeout) => {
                buf.commit(store, false)?;
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        match msg {
            DbMsg::Visible(entry) => {
                buf.push_entry(entry);
                buf.commit(store, false)?;
            }
            DbMsg::Note(note) => {
                buf.push_note(note);
                buf.commit(store, false)?;
            }
            // Folder totals arrive in batches of 512. Keep every batch.
            DbMsg::Folders(v) => finish.folders.extend(v),
            DbMsg::Root(total) => finish.root_total = Some(total),
            DbMsg::Finish { .. } => {
                finish.take_finish(msg);
                break;
            }
            DbMsg::Batch(_) => {}
        }
    }
    finish.counters.hidden_logical = buf.hidden_logical();
    buf.set_counters(finish.counters.clone());
    buf.commit(store, true)?;
    if finish.seal {
        let owed = buf.orphan_rollup_bytes();
        let mut w = store.start_snapshot_writer(snap, &cfg.container_id, cfg.floor_bytes);
        w.top_up_rollups(owed);
        if !finish.folders.is_empty() {
            w.push_folders(&finish.folders)?;
        }
        if let Some(total) = finish.root_total.clone() {
            w.set_root_total(total);
        }
        let summary = seal_writer(w, run, &finish)?;
        let _ = store.apply_retention(cfg.full_keep, cfg.tail_cap);
        let _ = store.prune_partial_runs(20);
        return Ok((Some(summary), snap));
    }
    finish_kept(store, cfg, run, snap, &finish)
}

impl FinishState {
    fn new() -> Self {
        Self {
            seal: false,
            cancelled: false,
            unreadable: 0,
            physical: 0,
            mounts: 0,
            slow: 0,
            issues: Vec::new(),
            counters: CheckpointCounters::default(),
            folders: Vec::new(),
            root_total: None,
        }
    }

    fn take_finish(&mut self, msg: DbMsg) {
        let DbMsg::Finish {
            seal,
            cancelled,
            unreadable,
            physical_ondisk,
            mount_boundaries,
            slow_dirs,
            hidden_logical,
            entries,
            logical,
            ondisk,
            skipped,
            issues,
        } = msg
        else {
            return;
        };
        self.seal = seal;
        self.cancelled = cancelled;
        self.unreadable = unreadable;
        self.physical = physical_ondisk;
        self.mounts = mount_boundaries;
        self.slow = slow_dirs;
        self.issues = issues;
        self.counters = CheckpointCounters {
            entries,
            logical,
            ondisk,
            unreadable,
            slow: slow_dirs,
            skipped,
            hidden_logical,
            mount_boundaries: mount_boundaries as i64,
        };
    }
}

fn seal_writer(
    mut w: crate::db::SnapshotWriter<'_>,
    run: i64,
    finish: &FinishState,
) -> StoreResult<SealSummary> {
    w.mark_complete();
    w.set_physical_ondisk(finish.physical);
    let excludes = if finish.mounts > 0 {
        format!("[\"mount-points-skipped:{}\"]", finish.mounts)
    } else {
        "[]".to_string()
    };
    w.set_excludes(&excludes);
    w.set_finalization(
        run,
        crate::db::Finalization {
            unreadable: finish.unreadable,
            slow_dirs: finish.slow,
            finished_at: unix_now(),
            issues: finish.issues.clone(),
        },
    );
    w.seal()
}

fn finish_kept(
    store: &mut Store,
    cfg: &PersistConfig,
    run: i64,
    snap: i64,
    finish: &FinishState,
) -> StoreResult<(Option<SealSummary>, i64)> {
    let _ = cfg;
    store.finish_incomplete_scan(
        run,
        snap,
        if finish.cancelled {
            "cancelled"
        } else {
            "partial"
        },
        finish.unreadable,
        finish.slow,
        unix_now(),
        &finish.issues,
    )?;
    let _ = store.prune_partial_runs(20);
    Ok((None, 0))
}
