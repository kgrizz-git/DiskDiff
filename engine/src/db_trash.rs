//! Pending-row Trash audit writes (kept out of `db.rs` for the size policy).

use rusqlite::params;

use super::{Store, StoreResult};

impl Store {
    /// Insert the audit row before the filesystem move; returns its row id so
    /// a crash between move and finalization still leaves a record.
    pub fn begin_trash(&mut self, at: i64, path: &str, bytes: i64, rule: &str) -> StoreResult<i64> {
        self.conn.execute(
            "insert into trash_log(at, path, trash_path, bytes, rule, restore_status)
             values(?1, ?2, '', ?3, ?4, 'pending')",
            params![at, path, bytes, rule],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn finish_trash(
        &mut self,
        id: i64,
        trash_path: &str,
        restore_status: &str,
    ) -> StoreResult<usize> {
        Ok(self.conn.execute(
            "update trash_log set trash_path=?2, restore_status=?3 where id=?1",
            params![id, trash_path, restore_status],
        )?)
    }
}
