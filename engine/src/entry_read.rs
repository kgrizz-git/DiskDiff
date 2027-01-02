//! Reads of stored entry rows.

use rusqlite::{params, Row};

use super::{Store, StoreResult};
use crate::entry::{Entry, Kind};

const COLUMNS: &str = "raw_path, dev, ino, clone_id, kind, nlink, size_logical, size_ondisk,
     birth_ns, mtime_ns, ctime, dataless, sparse";

/// Stored rows of one snapshot that are not directories.
const FILES: &str = "from entries where snapshot_id=?1 and raw_path is not null and kind<>'dir'";

fn entry_from(r: &Row<'_>) -> rusqlite::Result<Entry> {
    let kind = match r.get::<_, String>(4)?.as_str() {
        "dir" => Kind::Dir,
        "symlink" => Kind::Symlink,
        "other" => Kind::Other,
        _ => Kind::File,
    };
    Ok(Entry {
        path: r.get(0)?,
        dev: r.get::<_, i64>(1)? as u64,
        ino: r.get::<_, i64>(2)? as u64,
        clone_id: r.get::<_, Option<i64>>(3)?.unwrap_or(0) as u64,
        kind,
        nlink: r.get::<_, i64>(5)? as u64,
        size_logical: r.get::<_, i64>(6)? as u64,
        size_ondisk: r.get::<_, i64>(7)? as u64,
        birth_ns: r.get::<_, Option<i64>>(8)?.unwrap_or(0) as u64,
        mtime_ns: r.get::<_, Option<i64>>(9)?.unwrap_or(0) as u64,
        ctime_ns: r.get::<_, i64>(10)? as u64 * 1_000_000_000,
        dataless: r.get::<_, i64>(11)? != 0,
        sparse: r.get::<_, i64>(12)? != 0,
        mount_point: false,
    })
}

impl Store {
    /// Every stored row of a snapshot.
    pub fn snapshot_entries(&self, snapshot_id: i64) -> StoreResult<Vec<Entry>> {
        let mut rows = Vec::new();
        self.for_each_entry(snapshot_id, |entry| rows.push(entry))?;
        Ok(rows)
    }

    /// Visit a snapshot's rows one at a time, so a caller need not hold them all.
    pub(crate) fn for_each_entry(
        &self,
        snapshot_id: i64,
        mut visit: impl FnMut(Entry),
    ) -> StoreResult<()> {
        let mut stmt = self.conn.prepare(&format!(
            "select {COLUMNS} from entries where snapshot_id=?1 and raw_path is not null"
        ))?;
        for entry in stmt.query_map(params![snapshot_id], entry_from)? {
            visit(entry?);
        }
        Ok(())
    }

    /// The `limit` largest and the `limit` newest rows that are not
    /// directories, and how many such rows are stored. SQLite keeps only
    /// `limit` rows while sorting, so memory does not grow with the snapshot.
    pub(crate) fn largest_and_newest_files(
        &self,
        snapshot_id: i64,
        limit: u32,
    ) -> StoreResult<(Vec<Entry>, u64)> {
        let total: i64 = self.conn.query_row(
            &format!("select count(*) {FILES}"),
            params![snapshot_id],
            |r| r.get(0),
        )?;
        let mut stmt = self.conn.prepare(&format!(
            "select {COLUMNS} from entries where rowid in (
                 select * from (select rowid {FILES}
                     order by max(size_logical, size_ondisk) desc limit ?2)
                 union
                 select * from (select rowid {FILES}
                     order by coalesce(nullif(birth_ns, 0), mtime_ns) desc limit ?2))"
        ))?;
        let rows = stmt.query_map(params![snapshot_id, limit], entry_from)?;
        Ok((rows.collect::<Result<Vec<_>, _>>()?, total as u64))
    }
}
