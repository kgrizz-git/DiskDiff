//! Persist-run start, checkpointed finish, and explicit checkpoint discard.

use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};

use super::{delete_checkpoint, has_checkpoint, usable};
use crate::db::{Store, StoreError, StoreResult};
use crate::issues::ScanIssue;
use crate::util::{owner_liveness, unix_now, OwnerLiveness};

/// Start a persist scan. Requires owner identity. Refuses a second running
/// scan of the same container, and discards every finished checkpoint for
/// that container in the same transaction that inserts the new run.
pub fn begin_persist_run(
    store: &mut Store,
    container_id: &str,
    engine_version: &str,
    excludes_json: &str,
    started_at: i64,
    identity: Option<(i64, i64)>,
) -> StoreResult<i64> {
    let Some((pid, started)) = identity else {
        return Err(StoreError::OwnerIdentityUnavailable);
    };
    // Recovery runs before a new scan, so a dead owner's checkpoint is
    // interrupted or reclaimed before this transaction decides.
    store.reclaim_abandoned()?;
    let tx = store
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    if running_blocks_new_scan(&tx, container_id)? {
        return Err(StoreError::ScanAlreadyRunning);
    }
    discard_finished_checkpoints(&tx, container_id)?;
    let id = insert_running_run(
        &tx,
        container_id,
        engine_version,
        excludes_json,
        started_at,
        pid,
        started,
    )?;
    tx.commit()?;
    Ok(id)
}

fn running_blocks_new_scan(tx: &Transaction<'_>, container_id: &str) -> StoreResult<bool> {
    let mut stmt = tx.prepare(
        "select r.id, r.owner_pid, r.owner_started,
                exists(select 1 from checkpoint_meta m where m.run_id = r.id)
         from scan_runs r
         where r.container_id=?1 and r.status='running'",
    )?;
    let rows = stmt.query_map(params![container_id], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, Option<i64>>(1)?,
            r.get::<_, Option<i64>>(2)?,
            r.get::<_, i64>(3)?,
        ))
    })?;
    for row in rows {
        let (_id, pid, started, has_meta) = row?;
        // A null-owner running row from an older build, with no checkpoint,
        // does not refuse the new scan.
        if pid.is_none() && started.is_none() && has_meta == 0 {
            continue;
        }
        match owner_liveness(pid, started) {
            OwnerLiveness::Alive | OwnerLiveness::Unknown => return Ok(true),
            OwnerLiveness::Dead => {}
        }
    }
    Ok(false)
}

fn discard_finished_checkpoints(tx: &Transaction<'_>, container_id: &str) -> StoreResult<()> {
    let runs: Vec<i64> = {
        let mut stmt = tx.prepare(
            "select id from scan_runs
             where container_id=?1
               and status in ('cancelled', 'partial', 'failed', 'interrupted')",
        )?;
        let rows = stmt.query_map(params![container_id], |r| r.get(0))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    for run_id in runs {
        if !has_checkpoint(tx, run_id)? {
            continue;
        }
        abandon_checkpoint(tx, run_id)?;
    }
    Ok(())
}

fn insert_running_run(
    tx: &Transaction<'_>,
    container_id: &str,
    engine_version: &str,
    excludes_json: &str,
    started_at: i64,
    pid: i64,
    started: i64,
) -> StoreResult<i64> {
    let id: i64 = tx.query_row("select next_id from scan_run_seq where id=1", [], |r| {
        r.get(0)
    })?;
    tx.execute(
        "update scan_run_seq set next_id=?1 where id=1",
        params![id + 1],
    )?;
    tx.execute(
        "insert into scan_runs(id, container_id, started_at, status, engine_version,
         excludes_json, unreadable_count, slow_dir_count, resume_json,
         owner_pid, owner_started)
         values(?1, ?2, ?3, 'running', ?4, ?5, 0, 0, null, ?6, ?7)",
        params![
            id,
            container_id,
            started_at,
            engine_version,
            excludes_json,
            pid,
            started
        ],
    )?;
    Ok(id)
}

/// Finish a cancel, partial, or failed scan. One immediate transaction
/// decides the write. A scan that wrote a checkpoint keeps its incomplete
/// snapshot. A scan with no checkpoint discards the snapshot, matching the
/// previous finish path. Writes nothing unless that transaction still sees
/// the run as running and the snapshot present.
#[allow(clippy::too_many_arguments)]
pub fn finish_incomplete_scan(
    store: &mut Store,
    run_id: i64,
    snapshot_id: i64,
    status: &str,
    unreadable: i64,
    slow_dirs: i64,
    finished_at: i64,
    issues: &[ScanIssue],
) -> StoreResult<()> {
    let tx = store
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    let row: Option<(String, Option<i64>)> = tx
        .query_row(
            "select r.status, s.id from scan_runs r
             left join snapshots s on s.run_id = r.id and s.id=?2
             where r.id=?1",
            params![run_id, snapshot_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((current, snap)) = row else {
        return Ok(());
    };
    if current != "running" || snap.is_none() {
        return Ok(());
    }
    // The checkpoint check stays inside this transaction so a commit that
    // lands before the finish cannot be discarded by a stale outside read.
    if !has_checkpoint(&tx, run_id)? {
        discard_snapshot_rows(&tx, snapshot_id)?;
    }
    for issue in issues {
        crate::db::seal::insert_scan_issue(&tx, run_id, issue)?;
    }
    tx.execute(
        "update scan_runs set status=?2, unreadable_count=?3, slow_dir_count=?4, finished_at=?5
         where id=?1 and status='running'",
        params![run_id, status, unreadable, slow_dirs, finished_at],
    )?;
    tx.commit()?;
    Ok(())
}

/// Delete an incomplete snapshot's rows and keep the run and its issues.
fn discard_snapshot_rows(tx: &Transaction<'_>, snapshot_id: i64) -> StoreResult<()> {
    tx.execute(
        "delete from entries where snapshot_id=?1",
        params![snapshot_id],
    )?;
    tx.execute(
        "delete from moves where baseline_snapshot_id=?1 or current_snapshot_id=?1",
        params![snapshot_id],
    )?;
    tx.execute(
        "delete from small_file_rollups where snapshot_id=?1",
        params![snapshot_id],
    )?;
    tx.execute(
        "delete from rollup_cache where baseline_snapshot_id=?1 or current_snapshot_id=?1",
        params![snapshot_id],
    )?;
    tx.execute("delete from snapshots where id=?1", params![snapshot_id])?;
    Ok(())
}

/// Discard a running checkpoint whose owner is not alive. Refused while the
/// owner is alive, and refused after the run has sealed or finished.
pub fn discard_running_checkpoint(store: &mut Store, run_id: i64) -> StoreResult<bool> {
    let tx = store
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    struct DiscardGate {
        status: String,
        pid: Option<i64>,
        started: Option<i64>,
        snap: Option<i64>,
        complete: Option<i64>,
    }
    let row: Option<DiscardGate> = tx
        .query_row(
            "select r.status, r.owner_pid, r.owner_started, s.id, s.complete
             from scan_runs r
             left join snapshots s on s.run_id = r.id
             where r.id=?1",
            params![run_id],
            |r| {
                Ok(DiscardGate {
                    status: r.get(0)?,
                    pid: r.get(1)?,
                    started: r.get(2)?,
                    snap: r.get(3)?,
                    complete: r.get(4)?,
                })
            },
        )
        .optional()?;
    let Some(DiscardGate {
        status,
        pid,
        started,
        snap,
        complete,
    }) = row
    else {
        return Ok(false);
    };
    if status != "running" || snap.is_none() || complete != Some(0) {
        return Ok(false);
    }
    if owner_liveness(pid, started) == OwnerLiveness::Alive {
        return Ok(false);
    }
    abandon_checkpoint(&tx, run_id)?;
    tx.commit()?;
    Ok(true)
}

/// Mark the run abandoned and delete its incomplete snapshot and checkpoint.
fn abandon_checkpoint(tx: &Transaction<'_>, run_id: i64) -> StoreResult<()> {
    let snap: Option<i64> = tx
        .query_row(
            "select id from snapshots where run_id=?1 and complete=0",
            params![run_id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(snapshot_id) = snap {
        tx.execute(
            "delete from entries where snapshot_id=?1",
            params![snapshot_id],
        )?;
        tx.execute(
            "delete from small_file_rollups where snapshot_id=?1",
            params![snapshot_id],
        )?;
        tx.execute(
            "delete from rollup_cache where baseline_snapshot_id=?1 or current_snapshot_id=?1",
            params![snapshot_id],
        )?;
        tx.execute(
            "delete from moves where baseline_snapshot_id=?1 or current_snapshot_id=?1",
            params![snapshot_id],
        )?;
        tx.execute("delete from snapshots where id=?1", params![snapshot_id])?;
    }
    delete_checkpoint(tx, run_id)?;
    tx.execute(
        "update scan_runs set status='abandoned', finished_at=?2, resume_json=null where id=?1",
        params![run_id, unix_now()],
    )?;
    Ok(())
}

/// Recovery action for one incomplete snapshot whose owner is dead.
pub(crate) fn reclaim_dead_checkpoint(
    tx: &Transaction<'_>,
    run_id: i64,
    snapshot_id: i64,
) -> StoreResult<bool> {
    let status: String = tx.query_row(
        "select status from scan_runs where id=?1",
        params![run_id],
        |r| r.get(0),
    )?;
    let checkpointed = has_checkpoint(tx, run_id)?;
    if checkpointed && usable(tx, run_id)? {
        if status == "running" {
            tx.execute(
                "update scan_runs set status='interrupted', finished_at=?2 where id=?1 and status='running'",
                params![run_id, unix_now()],
            )?;
        }
        // A finished cancelled, partial, failed, or interrupted checkpoint
        // keeps its status and its incomplete snapshot.
        return Ok(false);
    }
    if checkpointed {
        delete_checkpoint(tx, run_id)?;
    } else if status != "running" {
        // No checkpoint: keep the previous reclaim only for a dead owner.
        // A finished run with no snapshot is not an incomplete snapshot.
    }
    tx.execute(
        "delete from entries where snapshot_id=?1",
        params![snapshot_id],
    )?;
    tx.execute(
        "delete from moves where baseline_snapshot_id=?1 or current_snapshot_id=?1",
        params![snapshot_id],
    )?;
    tx.execute(
        "delete from small_file_rollups where snapshot_id=?1",
        params![snapshot_id],
    )?;
    tx.execute(
        "delete from rollup_cache where baseline_snapshot_id=?1 or current_snapshot_id=?1",
        params![snapshot_id],
    )?;
    tx.execute("delete from snapshots where id=?1", params![snapshot_id])?;
    tx.execute(
        "update scan_runs set status='abandoned', finished_at=?2, resume_json=null where id=?1",
        params![run_id, unix_now()],
    )?;
    Ok(true)
}
