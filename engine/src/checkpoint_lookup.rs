//! Checkpoint lookup queries kept out of `db.rs` for the source cap.

use super::{Store, StoreResult};

/// One incomplete snapshot that still has a resume manifest.
pub struct IncompleteCheckpoint {
    pub run_id: i64,
    pub snapshot_id: i64,
    pub status: String,
    pub container_id: String,
    pub pid: Option<i64>,
    pub started: Option<i64>,
}

impl Store {
    /// Incomplete checkpoint candidates, newest run first.
    pub fn incomplete_checkpoints(&self) -> StoreResult<Vec<IncompleteCheckpoint>> {
        let mut stmt = self.conn.prepare(
            "select r.id, s.id, r.status, r.container_id, r.owner_pid, r.owner_started
             from scan_runs r
             join snapshots s on s.run_id = r.id
             where s.complete = 0 and r.resume_json is not null
             order by r.id desc",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(IncompleteCheckpoint {
                run_id: r.get(0)?,
                snapshot_id: r.get(1)?,
                status: r.get(2)?,
                container_id: r.get(3)?,
                pid: r.get(4)?,
                started: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Snapshot id and completeness for one run, if the snapshot still exists.
    pub fn run_snapshot(&self, run_id: i64) -> StoreResult<Option<(i64, bool)>> {
        let mut stmt = self
            .conn
            .prepare("select id, complete from snapshots where run_id=?1")?;
        let mut rows = stmt.query([run_id])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        Ok(Some((row.get(0)?, row.get::<_, i64>(1)? != 0)))
    }
}
