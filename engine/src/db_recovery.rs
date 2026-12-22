//! Abandoned-snapshot recovery (kept out of `db.rs` for the file-size policy).

use rusqlite::{params, TransactionBehavior};

use super::{Store, StoreResult};
use crate::util::{owner_liveness, unix_now, OwnerLiveness};

/// Legacy (pre-v2/NULL owner) or unverifiable snapshots are only reclaimed
/// after this grace window, so an old build still scanning is not disturbed.
const LEGACY_OWNER_GRACE_SECS: i64 = 24 * 60 * 60;

struct Incomplete {
    snapshot_id: i64,
    run_id: i64,
    owner_pid: Option<i64>,
    owner_started: Option<i64>,
    taken_at: i64,
}

impl Store {
    /// Reclaim incomplete snapshots whose owning scan process is gone (for
    /// example after a crash or forced quit). Active scans in any window or
    /// process stay untouched. Returns the number of snapshots removed.
    pub fn reclaim_abandoned(&mut self) -> StoreResult<usize> {
        // Fast path: no incomplete snapshots means no write lock on store open.
        let any: bool = self.conn.query_row(
            "select exists(select 1 from snapshots where complete=0)",
            [],
            |r| r.get(0),
        )?;
        if !any {
            return Ok(0);
        }
        let now = unix_now();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let candidates: Vec<Incomplete> = {
            let mut stmt = tx.prepare(
                "select s.id, s.run_id, r.owner_pid, r.owner_started, s.taken_at
                 from snapshots s join scan_runs r on r.id = s.run_id
                 where s.complete = 0",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(Incomplete {
                    snapshot_id: r.get(0)?,
                    run_id: r.get(1)?,
                    owner_pid: r.get(2)?,
                    owner_started: r.get(3)?,
                    taken_at: r.get(4)?,
                })
            })?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let mut removed = 0usize;
        for c in candidates {
            let (snapshot_id, run_id, pid, started, taken_at) = (
                c.snapshot_id,
                c.run_id,
                c.owner_pid,
                c.owner_started,
                c.taken_at,
            );
            let abandoned = match owner_liveness(pid, started) {
                OwnerLiveness::Alive => false,
                OwnerLiveness::Dead => true,
                OwnerLiveness::Unknown => taken_at <= now.saturating_sub(LEGACY_OWNER_GRACE_SECS),
            };
            if !abandoned {
                continue;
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
                "update scan_runs set status='abandoned', finished_at=?2 where id=?1",
                params![run_id, unix_now()],
            )?;
            removed += 1;
        }
        tx.commit()?;
        Ok(removed)
    }
}
