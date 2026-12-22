//! Abandoned-snapshot recovery (kept out of `db.rs` for the file-size policy).

use rusqlite::params;

use super::{Store, StoreResult};
use crate::util::{owner_is_alive, unix_now};

impl Store {
    /// Reclaim incomplete snapshots whose owning scan process is gone (for
    /// example after a crash or forced quit). Active scans in any window or
    /// process stay untouched. Returns the number of snapshots removed.
    pub fn reclaim_abandoned(&mut self) -> StoreResult<usize> {
        let tx = self.conn.transaction()?;
        let candidates: Vec<(i64, i64, Option<i64>, Option<i64>)> = {
            let mut stmt = tx.prepare(
                "select s.id, s.run_id, r.owner_pid, r.owner_started
                 from snapshots s join scan_runs r on r.id = s.run_id
                 where s.complete = 0",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let mut removed = 0usize;
        for (snapshot_id, run_id, pid, started) in candidates {
            if owner_is_alive(pid, started) {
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
