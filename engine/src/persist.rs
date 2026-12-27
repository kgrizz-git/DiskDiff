//! Persist pipeline for a scan that writes the local store.
//!
//! The run starts only after this process records its owner identity. A
//! cancel, partial, or failed finish keeps the snapshot when a checkpoint
//! was written, and otherwise discards it.

use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};

use crate::db::{SealSummary, Store, StoreResult};
use crate::util::{current_process_identity, unix_now};
use crate::{DbMsg, PersistOutcome, ENGINE_VERSION};

/// Store location and retention for one persist scan.
pub(crate) struct PersistConfig {
    pub db_path: PathBuf,
    pub container_id: String,
    pub floor_bytes: u64,
    pub full_keep: usize,
    pub tail_cap: usize,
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
    let mut w = store.start_snapshot_writer(snap, &cfg.container_id, cfg.floor_bytes);
    let mut seal = false;
    let mut unreadable = 0i64;
    let mut physical = 0u64;
    let mut finish_issues: Vec<crate::issues::ScanIssue> = Vec::new();
    let mut finish_mounts = 0u64;
    let mut finish_slow = 0i64;
    for msg in rx {
        match msg {
            DbMsg::Batch(v) => w.push_batch(&v)?,
            DbMsg::Folders(v) => w.push_folders(&v)?,
            DbMsg::Root(total) => w.set_root_total(total),
            DbMsg::Finish {
                seal: s,
                unreadable: u,
                physical_ondisk,
                mount_boundaries,
                slow_dirs,
                issues,
            } => {
                seal = s;
                unreadable = u;
                physical = physical_ondisk;
                finish_mounts = mount_boundaries;
                finish_slow = slow_dirs;
                finish_issues = issues;
                break;
            }
        }
    }
    if seal {
        w.mark_complete();
        w.set_physical_ondisk(physical);
        let excludes = if finish_mounts > 0 {
            format!("[\"mount-points-skipped:{finish_mounts}\"]")
        } else {
            "[]".to_string()
        };
        w.set_excludes(&excludes);
        w.set_finalization(
            run,
            crate::db::Finalization {
                unreadable,
                slow_dirs: finish_slow,
                finished_at: unix_now(),
                issues: finish_issues.clone(),
            },
        );
        let summary = w.seal()?;
        // The snapshot is sealed: nothing after this may discard it.
        // Retention is best effort.
        let _ = store.apply_retention(cfg.full_keep, cfg.tail_cap);
        let _ = store.prune_partial_runs(20);
        Ok((Some(summary), snap))
    } else {
        drop(w);
        // Keep the run and its issues so the remediation UI can show
        // why the scan was partial. A checkpoint keeps the snapshot.
        store.finish_incomplete_scan(
            run,
            snap,
            "partial",
            unreadable,
            finish_slow,
            unix_now(),
            &finish_issues,
        )?;
        let _ = store.prune_partial_runs(20);
        Ok((None, 0))
    }
}
