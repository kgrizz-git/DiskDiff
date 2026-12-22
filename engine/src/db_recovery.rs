//! Abandoned-snapshot recovery (kept out of `db.rs` for the file-size policy).

use rusqlite::{params, TransactionBehavior};

use super::{Store, StoreResult};
use crate::util::{owner_liveness, unix_now, OwnerLiveness};

struct Incomplete {
    snapshot_id: i64,
    run_id: i64,
    owner_pid: Option<i64>,
    owner_started: Option<i64>,
}

impl Store {
    /// Reclaim incomplete snapshots only with positive proof the owning scan
    /// process is gone (crashed/forced quit). Live or unknown/legacy owners
    /// are preserved. Returns the number of snapshots removed.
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
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let candidates: Vec<Incomplete> = {
            let mut stmt = tx.prepare(
                "select s.id, s.run_id, r.owner_pid, r.owner_started
                 from snapshots s join scan_runs r on r.id = s.run_id
                 where s.complete = 0",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(Incomplete {
                    snapshot_id: r.get(0)?,
                    run_id: r.get(1)?,
                    owner_pid: r.get(2)?,
                    owner_started: r.get(3)?,
                })
            })?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let mut removed = 0usize;
        for c in candidates {
            // Without positive owner-exit evidence never reclaim, whatever
            // the snapshot's age: a live NULL-owner scan must not lose data.
            if owner_liveness(c.owner_pid, c.owner_started) != OwnerLiveness::Dead {
                continue;
            }
            let snapshot_id = c.snapshot_id;
            let run_id = c.run_id;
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
