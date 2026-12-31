//! Checkpoint reads and payload deletion used by resume.
//!
//! Resume deletes an unfinished directory's stored payload before re-listing
//! it, and keeps completed and user-skipped children.

use std::collections::HashSet;

use rusqlite::{params, OptionalExtension, TransactionBehavior};

use super::checkpoint::{secret_bytes, withheld_digest};
use super::{Store, StoreResult};
use crate::db::{CheckpointIdentity, MountRow, WithheldDelta};
use crate::entry::{Entry, Kind};
use crate::rawpath::{parent, under};

/// One stored checkpoint directory.
#[derive(Clone, Debug)]
pub struct StoredDir {
    pub path: Vec<u8>,
    pub dev: Option<i64>,
    pub ino: Option<i64>,
    pub state: String,
}

/// Run and snapshot ids for a checkpointed incomplete scan.
pub struct ResumeTarget {
    pub run_id: i64,
    pub snapshot_id: i64,
    pub status: String,
    pub container_id: String,
}

impl Store {
    /// Locate the run, its incomplete snapshot, and its status.
    pub fn resume_target(&self, run_id: i64) -> StoreResult<Option<ResumeTarget>> {
        let row = self
            .conn
            .query_row(
                "select r.status, r.container_id, s.id, s.complete
                 from scan_runs r join snapshots s on s.run_id = r.id
                 where r.id=?1",
                params![run_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                },
            )
            .optional()?;
        Ok(
            row.and_then(|(status, container_id, snapshot_id, complete)| {
                (complete == 0).then_some(ResumeTarget {
                    run_id,
                    snapshot_id,
                    status,
                    container_id,
                })
            }),
        )
    }

    /// True when another run for this container is still running under a live
    /// or unknown owner. Resume of `run_id` itself is checked separately.
    pub fn other_running_blocks(&self, container_id: &str, run_id: i64) -> StoreResult<bool> {
        let mut stmt = self.conn.prepare(
            "select owner_pid, owner_started from scan_runs
             where container_id=?1 and status='running' and id!=?2",
        )?;
        let rows = stmt.query_map(params![container_id, run_id], |r| {
            Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<i64>>(1)?))
        })?;
        for row in rows {
            let (pid, started) = row?;
            match crate::util::owner_liveness(pid, started) {
                crate::util::OwnerLiveness::Alive | crate::util::OwnerLiveness::Unknown => {
                    return Ok(true);
                }
                crate::util::OwnerLiveness::Dead => {}
            }
        }
        Ok(false)
    }

    /// Reopen a finished checkpointed run. Returns false when no row changed.
    pub fn reopen_checkpoint(&mut self, run_id: i64, pid: i64, started: i64) -> StoreResult<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let n = tx.execute(
            "update scan_runs set status='running', owner_pid=?2, owner_started=?3,
                    finished_at=null
             where id=?1
               and status in ('cancelled', 'partial', 'failed', 'interrupted')
               and exists(select 1 from snapshots s
                          where s.run_id=scan_runs.id and s.complete=0)",
            params![run_id, pid, started],
        )?;
        tx.commit()?;
        Ok(n == 1)
    }

    /// Give back a run this process reopened but did not walk.
    pub fn release_checkpoint(&mut self, run_id: i64, status: &str) -> StoreResult<()> {
        self.conn.execute(
            "update scan_runs set status=?2, finished_at=?3
             where id=?1 and status='running'",
            params![run_id, status, crate::util::unix_now()],
        )?;
        Ok(())
    }

    pub fn stored_dirs(&self, run_id: i64) -> StoreResult<Vec<StoredDir>> {
        let mut stmt = self
            .conn
            .prepare("select path, dev, ino, state from cp_dir where run_id=?1")?;
        let rows = stmt.query_map(params![run_id], |r| {
            Ok(StoredDir {
                path: r.get(0)?,
                dev: r.get(1)?,
                ino: r.get(2)?,
                state: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn stored_mounts(&self, run_id: i64) -> StoreResult<Vec<MountRow>> {
        let mut stmt = self
            .conn
            .prepare("select path, dev, ino from cp_mount where run_id=?1")?;
        let rows = stmt.query_map(params![run_id], |r| {
            Ok(MountRow {
                path: r.get(0)?,
                dev: r.get(1)?,
                ino: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn stored_identities(&self, run_id: i64) -> StoreResult<Vec<CheckpointIdentity>> {
        let mut stmt = self.conn.prepare(
            "select seq, dev, ino, nlink, clone_id, logical, ondisk,
                    scan_first_inode, scan_first_clone, writer_first_inode, writer_first_clone,
                    raw_path, ancestor_path, withheld
             from cp_identity where run_id=?1 order by seq",
        )?;
        let rows = stmt.query_map(params![run_id], |r| {
            Ok(CheckpointIdentity {
                seq: r.get(0)?,
                dev: r.get(1)?,
                ino: r.get(2)?,
                nlink: r.get(3)?,
                clone_id: r.get(4)?,
                logical: r.get(5)?,
                ondisk: r.get(6)?,
                scan_first_inode: r.get::<_, i64>(7)? != 0,
                scan_first_clone: r.get::<_, i64>(8)? != 0,
                writer_first_inode: r.get::<_, i64>(9)? != 0,
                writer_first_clone: r.get::<_, i64>(10)? != 0,
                raw_path: r.get(11)?,
                ancestor_path: r.get(12)?,
                withheld: r.get::<_, i64>(13)? != 0,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn stored_deltas(&self, run_id: i64) -> StoreResult<Vec<WithheldDelta>> {
        let mut stmt = self.conn.prepare(
            "select path, hidden_logical, du_ondisk, dedup_ondisk, hidden_files, hidden_dirs,
                    hidden_symlinks, hidden_others, mount_boundaries, unreadable_count, slow_count
             from cp_withheld_agg where run_id=?1",
        )?;
        let rows = stmt.query_map(params![run_id], |r| {
            Ok(WithheldDelta {
                path: r.get(0)?,
                hidden_logical: r.get(1)?,
                du_ondisk: r.get(2)?,
                dedup_ondisk: r.get(3)?,
                hidden_files: r.get(4)?,
                hidden_dirs: r.get(5)?,
                hidden_symlinks: r.get(6)?,
                hidden_others: r.get(7)?,
                mount_boundaries: r.get(8)?,
                unreadable_count: r.get(9)?,
                slow_count: r.get(10)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn stored_digest(&self, run_id: i64, dir: &[u8]) -> StoreResult<Option<(String, i64)>> {
        Ok(self
            .conn
            .query_row(
                "select digest, withheld_count from cp_withheld where run_id=?1 and dir_path=?2",
                params![run_id, dir],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    pub fn digest_matches(
        &self,
        run_id: i64,
        dir: &[u8],
        dirs: &[(Vec<u8>, u64, u64)],
    ) -> StoreResult<bool> {
        let Some(secret) = secret_bytes(&self.conn)? else {
            return Ok(false);
        };
        let Some((digest, count)) = self.stored_digest(run_id, dir)? else {
            return Ok(dirs.is_empty());
        };
        Ok(count == dirs.len() as i64 && digest == withheld_digest(&secret, dirs))
    }

    pub fn root_listed(&self, run_id: i64) -> StoreResult<bool> {
        let n: i64 = self.conn.query_row(
            "select coalesce(root_listed, 0) from checkpoint_meta where run_id=?1",
            params![run_id],
            |r| r.get(0),
        )?;
        Ok(n != 0)
    }

    /// Run id that owns `snapshot_id`.
    pub fn snapshot_run(&self, snapshot_id: i64) -> StoreResult<Option<i64>> {
        Ok(self
            .conn
            .query_row(
                "select run_id from snapshots where id=?1",
                params![snapshot_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Non-shared sub-floor sums that survived resume deletion.
    pub fn stored_subfloor(&self, run_id: i64) -> StoreResult<Vec<crate::db::SubfloorSum>> {
        let mut stmt = self
            .conn
            .prepare("select path, logical, ondisk from cp_subfloor where run_id=?1")?;
        let rows = stmt.query_map(params![run_id], |r| {
            Ok(crate::db::SubfloorSum {
                path: r.get(0)?,
                logical: r.get(1)?,
                ondisk: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Rollup file counts keyed by the encoded parent path.
    pub fn rollup_file_counts(&self, snapshot_id: i64) -> StoreResult<Vec<(String, i64)>> {
        let mut stmt = self.conn.prepare(
            "select parent_path, coalesce(sum(file_count), 0)
             from small_file_rollups where snapshot_id=?1 group by parent_path",
        )?;
        let rows = stmt.query_map(params![snapshot_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Non-UTF-8 path samples already stored for this run.
    pub fn stored_non_utf8_count(&self, run_id: i64) -> StoreResult<usize> {
        let n: i64 = self.conn.query_row(
            "select count(*) from scan_issues where run_id=?1 and kind='non_utf8_path'",
            params![run_id],
            |r| r.get(0),
        )?;
        Ok(n as usize)
    }

    /// Visible scan issues already stored for this run.
    pub fn stored_issues(&self, run_id: i64) -> StoreResult<Vec<crate::issues::ScanIssue>> {
        let mut stmt = self.conn.prepare(
            "select path, detail, raw_path from scan_issues
             where run_id=?1 and kind='scan' and raw_path is not null",
        )?;
        let rows = stmt.query_map(params![run_id], |r| {
            Ok(crate::issues::ScanIssue {
                path: r.get(0)?,
                detail: r.get(1)?,
                raw: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Visible stored entries for one snapshot, including directory rows.
    pub fn snapshot_entries(&self, snapshot_id: i64) -> StoreResult<Vec<Entry>> {
        let mut stmt = self.conn.prepare(
            "select raw_path, dev, ino, clone_id, kind, nlink, size_logical, size_ondisk,
                    birth_ns, mtime_ns, ctime, dataless, sparse
             from entries where snapshot_id=?1 and raw_path is not null",
        )?;
        let rows = stmt.query_map(params![snapshot_id], |r| {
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
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Delete one unfinished directory's payload and every descendant that is
    /// not kept completed or skipped. Kept children and their payloads stay.
    pub fn delete_unfinished_payload(
        &mut self,
        run_id: i64,
        snapshot_id: i64,
        dir: &[u8],
        kept: &HashSet<Vec<u8>>,
    ) -> StoreResult<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        delete_payload(&tx, run_id, snapshot_id, dir, kept, true)?;
        tx.commit()?;
        Ok(())
    }

    /// Drop a missing completed or skipped directory and its stored subtree.
    pub fn delete_missing_subtree(
        &mut self,
        run_id: i64,
        snapshot_id: i64,
        dir: &[u8],
    ) -> StoreResult<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        delete_payload(&tx, run_id, snapshot_id, dir, &HashSet::new(), false)?;
        tx.execute(
            "delete from cp_dir where run_id=?1 and path=?2",
            params![run_id, dir],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Un-complete a directory and its visible ancestors in one transaction.
    pub fn uncomplete_chain(
        &mut self,
        run_id: i64,
        snapshot_id: i64,
        chain: &[Vec<u8>],
    ) -> StoreResult<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        uncomplete_in(&tx, run_id, snapshot_id, chain)?;
        tx.commit()?;
        Ok(())
    }

    /// Delete a missing directory and un-complete its ancestors together.
    pub fn drop_missing_chain(
        &mut self,
        run_id: i64,
        snapshot_id: i64,
        dir: &[u8],
        ancestors: &[Vec<u8>],
    ) -> StoreResult<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        delete_payload(&tx, run_id, snapshot_id, dir, &HashSet::new(), false)?;
        tx.execute(
            "delete from cp_dir where run_id=?1 and path=?2",
            params![run_id, dir],
        )?;
        uncomplete_in(&tx, run_id, snapshot_id, ancestors)?;
        tx.commit()?;
        Ok(())
    }
}

/// Kept paths are completed or skipped directories outside `chain`.
fn uncomplete_in(
    tx: &rusqlite::Transaction<'_>,
    run_id: i64,
    snapshot_id: i64,
    chain: &[Vec<u8>],
) -> StoreResult<()> {
    let kept = kept_outside(tx, run_id, chain)?;
    for dir in chain {
        delete_payload(tx, run_id, snapshot_id, dir, &kept, true)?;
        // Decision 9 deletes the completed directory identity with the payload.
        // insert_dirs keeps a non-null dev and ino, so a later listing cannot
        // replace a stale identity unless these columns are cleared here.
        tx.execute(
            "update cp_dir set state='open', dev=null, ino=null where run_id=?1 and path=?2",
            params![run_id, dir],
        )?;
        tx.execute(
            "delete from entries where snapshot_id=?1 and raw_path=?2 and kind='dir'",
            params![snapshot_id, dir],
        )?;
    }
    Ok(())
}

fn kept_outside(
    tx: &rusqlite::Transaction<'_>,
    run_id: i64,
    chain: &[Vec<u8>],
) -> StoreResult<HashSet<Vec<u8>>> {
    let mut stmt = tx.prepare("select path, state from cp_dir where run_id=?1")?;
    let rows = stmt.query_map(params![run_id], |r| {
        Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, String>(1)?))
    })?;
    let chain: HashSet<&[u8]> = chain.iter().map(Vec::as_slice).collect();
    let mut kept = HashSet::new();
    for row in rows {
        let (path, state) = row?;
        if (state == "completed" || state == "skipped") && !chain.contains(path.as_slice()) {
            kept.insert(path);
        }
    }
    Ok(kept)
}

/// True when `path` is a kept directory or lies below one.
fn kept_path(path: &[u8], kept: &HashSet<Vec<u8>>) -> bool {
    kept.contains(path)
        || path
            .iter()
            .enumerate()
            .any(|(i, b)| *b == b'/' && i > 0 && kept.contains(&path[..i]))
}

fn delete_payload(
    tx: &rusqlite::Transaction<'_>,
    run_id: i64,
    snapshot_id: i64,
    dir: &[u8],
    kept: &HashSet<Vec<u8>>,
    keep_dir_row: bool,
) -> StoreResult<()> {
    // Collect descendant directories before their rows are deleted, so their
    // rollups can still be matched by raw path.
    let mut drop_dirs = vec![dir.to_vec()];
    let stored_dirs: Vec<Vec<u8>> = {
        let mut stmt = tx.prepare("select path from cp_dir where run_id=?1")?;
        let rows = stmt.query_map(params![run_id], |r| r.get(0))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    for path in stored_dirs {
        if under(&path, dir) && !kept_path(&path, kept) {
            drop_dirs.push(path);
        }
    }
    let entries: Vec<(i64, Vec<u8>)> = {
        let mut stmt = tx.prepare(
            "select rowid, raw_path from entries where snapshot_id=?1 and raw_path is not null",
        )?;
        let rows = stmt.query_map(params![snapshot_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    let mut delete_entry = tx.prepare("delete from entries where rowid=?1")?;
    for (rowid, path) in entries {
        let child = under(&path, dir) || (!keep_dir_row && path == dir);
        if child && !kept_path(&path, kept) {
            delete_entry.execute(params![rowid])?;
        }
    }
    for raw in &drop_dirs {
        let encoded = crate::writer::encode_path(raw);
        tx.execute(
            "delete from small_file_rollups where snapshot_id=?1 and parent_path=?2",
            params![snapshot_id, encoded],
        )?;
    }
    for table in ["cp_withheld_agg", "cp_subfloor", "cp_withheld", "cp_mount"] {
        let col = if table == "cp_withheld" {
            "dir_path"
        } else {
            "path"
        };
        let sql = format!("select {col} from {table} where run_id=?1 and {col} is not null");
        let paths: Vec<Vec<u8>> = {
            let mut stmt = tx.prepare(&sql)?;
            let rows = stmt.query_map(params![run_id], |r| r.get(0))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        for path in paths {
            let hit = path == dir || under(&path, dir);
            if hit && !kept_path(&path, kept) {
                let del = format!("delete from {table} where run_id=?1 and {col}=?2");
                tx.execute(&del, params![run_id, path])?;
            }
        }
    }
    // Many identities share one folder and have no path index, so delete each
    // by its key.
    let identities: Vec<(i64, Vec<u8>)> = {
        let mut stmt = tx.prepare(
            "select seq, ancestor_path from cp_identity
             where run_id=?1 and ancestor_path is not null",
        )?;
        let rows = stmt.query_map(params![run_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    let mut delete_identity = tx.prepare("delete from cp_identity where run_id=?1 and seq=?2")?;
    for (seq, path) in identities {
        if (path == dir || under(&path, dir)) && !kept_path(&path, kept) {
            delete_identity.execute(params![run_id, seq])?;
        }
    }
    drop(delete_identity);
    let dirs: Vec<Vec<u8>> = {
        let mut stmt = tx.prepare("select path from cp_dir where run_id=?1")?;
        let rows = stmt.query_map(params![run_id], |r| r.get(0))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    for path in dirs {
        if under(&path, dir) && !kept_path(&path, kept) {
            tx.execute(
                "delete from cp_dir where run_id=?1 and path=?2",
                params![run_id, path],
            )?;
        }
    }
    let issues: Vec<(i64, Vec<u8>)> = {
        let mut stmt = tx.prepare(
            "select rowid, raw_path from scan_issues where run_id=?1 and raw_path is not null",
        )?;
        let rows = stmt.query_map(params![run_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    for (rowid, raw) in issues {
        if (raw == dir || under(&raw, dir) || parent(&raw) == dir) && !kept_path(&raw, kept) {
            tx.execute("delete from scan_issues where rowid=?1", params![rowid])?;
        }
    }
    Ok(())
}
