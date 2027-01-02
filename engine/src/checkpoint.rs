//! Durable scan checkpoints (schema v8).
//!
//! A checkpoint commit is one immediate transaction. It writes snapshot rows,
//! issues, checkpoint tables, and the `resume_json` manifest together. A
//! directory is marked completed only in that same transaction, after its
//! entries are inserted. `resume_json` is the manifest only.

use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};

use super::{Store, StoreError, StoreResult};
use crate::entry::{Entry, Kind};

#[path = "checkpoint_commit.rs"]
mod commit;
#[path = "checkpoint_hmac.rs"]
mod hmac;
#[path = "checkpoint_manifest.rs"]
mod manifest;
#[path = "checkpoint_run.rs"]
pub(super) mod run;

/// Checkpoint-time counters stored in the manifest. Resume shows them as the
/// partial result and does not treat them as sealed totals.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CheckpointCounters {
    pub entries: i64,
    pub logical: i64,
    pub ondisk: i64,
    pub unreadable: i64,
    pub slow: i64,
    pub skipped: i64,
    pub hidden_logical: i64,
    pub mount_boundaries: i64,
}

/// Identity and counters written to `resume_json`. The root path is raw bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointManifest {
    pub version: i64,
    pub root: Vec<u8>,
    pub container_id: String,
    pub root_dev: u64,
    pub volume_uuid: String,
    pub engine_version: String,
    pub floor_bytes: u64,
    pub prune_mounts: bool,
    pub counters: CheckpointCounters,
}

/// One directory recorded by a checkpoint. `state` is `open`, `completed`,
/// `skipped`, or `listed`. Completed and skipped directories store `dev` and `ino`.
#[derive(Clone, Debug)]
pub struct CheckpointDir {
    pub path: Vec<u8>,
    pub dev: Option<i64>,
    pub ino: Option<i64>,
    pub state: String,
}

/// One shared-file sighting. A withheld sighting stores no file path.
#[derive(Clone, Debug)]
pub struct CheckpointIdentity {
    pub seq: i64,
    pub dev: i64,
    pub ino: i64,
    pub nlink: i64,
    pub clone_id: i64,
    pub logical: i64,
    pub ondisk: i64,
    pub scan_first_inode: bool,
    pub scan_first_clone: bool,
    pub writer_first_inode: bool,
    pub writer_first_clone: bool,
    pub raw_path: Option<Vec<u8>>,
    pub ancestor_path: Option<Vec<u8>>,
    pub withheld: bool,
}

/// One directory's own withheld delta, including hidden kind counts.
#[derive(Clone, Debug)]
pub struct WithheldDelta {
    pub path: Vec<u8>,
    pub hidden_logical: i64,
    pub du_ondisk: i64,
    pub dedup_ondisk: i64,
    pub hidden_files: i64,
    pub hidden_dirs: i64,
    pub hidden_symlinks: i64,
    pub hidden_others: i64,
    pub mount_boundaries: i64,
    pub unreadable_count: i64,
    pub slow_count: i64,
}

/// Non-shared sub-floor sums for one directory. Shared files and AppleDouble
/// files are excluded.
#[derive(Clone, Debug)]
pub struct SubfloorSum {
    pub path: Vec<u8>,
    pub logical: i64,
    pub ondisk: i64,
}

/// A visible mount point stored with its completed parent or the scan root.
#[derive(Clone, Debug)]
pub struct MountRow {
    pub path: Vec<u8>,
    pub dev: i64,
    pub ino: i64,
}

/// Withheld directories under one visible directory. The store hashes these
/// and does not write the withheld paths, `dev`, or `ino`.
#[derive(Clone, Debug)]
pub struct WithheldCheck {
    pub dir_path: Vec<u8>,
    pub dirs: Vec<(Vec<u8>, u64, u64)>,
}

/// A visible issue stored with its raw path bytes.
#[derive(Clone, Debug)]
pub struct CheckpointIssue {
    pub path: String,
    pub raw_path: Vec<u8>,
    pub kind: String,
    pub detail: String,
    pub skipped: i64,
}

/// One sub-floor rollup row. `parent` is the raw parent path.
#[derive(Clone, Debug)]
pub struct CheckpointRollup {
    pub parent: Vec<u8>,
    pub created_bucket: String,
    pub mime_bucket: String,
    pub file_count: i64,
    pub total_logical: i64,
    pub total_ondisk: i64,
    pub newest_birth: i64,
    pub newest_mtime: i64,
}

/// Rows added since the previous checkpoint commit.
#[derive(Clone, Debug)]
pub struct CheckpointCommit {
    pub run_id: i64,
    pub snapshot_id: i64,
    pub container_id: String,
    pub manifest: CheckpointManifest,
    pub entries: Vec<Entry>,
    pub rollups: Vec<CheckpointRollup>,
    pub issues: Vec<CheckpointIssue>,
    pub dirs: Vec<CheckpointDir>,
    pub identities: Vec<CheckpointIdentity>,
    pub withheld: Vec<WithheldDelta>,
    pub subfloor: Vec<SubfloorSum>,
    pub mounts: Vec<MountRow>,
    pub withheld_checks: Vec<WithheldCheck>,
    /// Directories whose completion mark is written in this transaction,
    /// after `entries` have been inserted.
    pub complete_dirs: Vec<Vec<u8>>,
    pub root_listed: bool,
}

impl Store {
    /// Commit one coalesced checkpoint. Returns false and writes nothing when
    /// the run is no longer running, the snapshot is gone, or the run has no
    /// owner identity.
    pub fn commit_checkpoint(&mut self, commit: &CheckpointCommit) -> StoreResult<bool> {
        commit::commit_checkpoint(self, commit)
    }

    /// True when the manifest parses, the checkpoint tables are readable, the
    /// versions match, and the store secret is present.
    pub fn checkpoint_usable(&self, run_id: i64) -> StoreResult<bool> {
        usable(&self.conn, run_id)
    }

    /// Start a persist scan. `identity` is the owner recorded before any write.
    pub fn begin_persist_run(
        &mut self,
        container_id: &str,
        engine_version: &str,
        excludes_json: &str,
        started_at: i64,
        identity: Option<(i64, i64)>,
    ) -> StoreResult<i64> {
        run::begin_persist_run(
            self,
            container_id,
            engine_version,
            excludes_json,
            started_at,
            identity,
        )
    }

    /// Keep a checkpointed incomplete snapshot, or discard a scan that never
    /// wrote a checkpoint.
    #[allow(clippy::too_many_arguments)]
    pub fn finish_incomplete_scan(
        &mut self,
        run_id: i64,
        snapshot_id: i64,
        status: &str,
        unreadable: i64,
        slow_dirs: i64,
        finished_at: i64,
        issues: &[crate::issues::ScanIssue],
    ) -> StoreResult<()> {
        run::finish_incomplete_scan(
            self,
            run_id,
            snapshot_id,
            status,
            unreadable,
            slow_dirs,
            finished_at,
            issues,
        )
    }

    /// Explicit discard of a running checkpoint whose owner is not alive.
    pub fn discard_running_checkpoint(&mut self, run_id: i64) -> StoreResult<bool> {
        run::discard_running_checkpoint(self, run_id)
    }

    /// Manifest for a usable checkpoint. The root path is the stored raw bytes.
    pub fn checkpoint_manifest(&self, run_id: i64) -> StoreResult<Option<CheckpointManifest>> {
        let text: Option<String> = self
            .conn
            .query_row(
                "select resume_json from scan_runs where id=?1",
                params![run_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        Ok(text.as_deref().and_then(manifest::decode_manifest))
    }

    /// Raw paths stored for this run's visible checkpoint directories, skips,
    /// and mount points. Digests and the store secret are not returned.
    pub fn checkpoint_visible_paths(&self, run_id: i64) -> StoreResult<Vec<Vec<u8>>> {
        let mut out = Vec::new();
        let mut stmt = self.conn.prepare(
            "select path from cp_dir where run_id=?1
             union select path from cp_mount where run_id=?1
             union select ancestor_path from cp_identity
               where run_id=?1 and ancestor_path is not null
             union select raw_path from cp_identity
               where run_id=?1 and raw_path is not null",
        )?;
        let rows = stmt.query_map(params![run_id], |r| r.get::<_, Vec<u8>>(0))?;
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Delete issues that a re-list of `dir` replaces. Matching uses raw path
    /// bytes. A completed child, a skipped child, and their descendants stay.
    pub fn replace_issues_for_relist(&mut self, run_id: i64, dir: &[u8]) -> StoreResult<usize> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let kept = kept_children(&tx, run_id)?;
        let issues: Vec<(i64, Vec<u8>)> = {
            let mut stmt = tx.prepare(
                "select rowid, raw_path from scan_issues
                 where run_id=?1 and raw_path is not null",
            )?;
            let rows = stmt.query_map(params![run_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let mut removed = 0usize;
        for (rowid, raw) in issues {
            if !issue_belongs_to_dir(&raw, dir) {
                continue;
            }
            if kept_issue(&raw, &kept) {
                continue;
            }
            tx.execute("delete from scan_issues where rowid=?1", params![rowid])?;
            removed += 1;
        }
        tx.commit()?;
        Ok(removed)
    }
}

/// Create the store secret once. Migration and open both call this. A secret
/// that has to be replaced cannot check the digests written with the lost one,
/// so every checkpoint stored so far is made unusable first.
pub(super) fn ensure_secret(store: &mut Store) -> StoreResult<()> {
    if has_secret(&store.conn)? {
        return Ok(());
    }
    // Look again under the write lock, so a second opener cannot replace a
    // secret that was created after it first looked.
    let tx = store
        .conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if has_secret(&tx)? {
        return Ok(());
    }
    let mut secret = [0u8; 32];
    let rc = unsafe { libc::getentropy(secret.as_mut_ptr() as *mut libc::c_void, secret.len()) };
    if rc != 0 {
        return Err(StoreError::CheckpointRejected);
    }
    tx.execute(
        "update scan_runs set resume_json=null
         where id in (select run_id from checkpoint_meta)",
        [],
    )?;
    tx.execute(
        "insert or replace into cp_secret(id, secret) values(1, ?1)",
        params![secret.as_slice()],
    )?;
    tx.commit()?;
    Ok(())
}

fn has_secret(conn: &rusqlite::Connection) -> StoreResult<bool> {
    Ok(conn.query_row(
        "select exists(select 1 from cp_secret where id=1 and length(secret)=32)",
        [],
        |r| r.get(0),
    )?)
}

pub(super) fn secret_bytes(conn: &rusqlite::Connection) -> StoreResult<Option<Vec<u8>>> {
    let secret: Option<Vec<u8>> = conn
        .query_row("select secret from cp_secret where id=1", [], |r| r.get(0))
        .optional()?;
    Ok(secret.filter(|s| s.len() == 32))
}

pub(super) fn usable(conn: &rusqlite::Connection, run_id: i64) -> StoreResult<bool> {
    if secret_bytes(conn)?.is_none() {
        return Ok(false);
    }
    let row: Option<(Option<String>, Option<i64>)> = conn
        .query_row(
            "select r.resume_json, m.version
             from scan_runs r
             left join checkpoint_meta m on m.run_id = r.id
             where r.id=?1",
            params![run_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((Some(text), Some(version))) = row else {
        return Ok(false);
    };
    let Some(parsed) = manifest::decode_manifest(&text) else {
        return Ok(false);
    };
    if parsed.version != version || version != manifest::manifest_version() {
        return Ok(false);
    }
    // A missing table would fail this read. Treat that as unusable.
    let readable = conn.query_row(
        "select
           (select count(*) from cp_dir where run_id=?1) +
           (select count(*) from cp_identity where run_id=?1) +
           (select count(*) from cp_withheld where run_id=?1) +
           (select count(*) from cp_withheld_agg where run_id=?1) +
           (select count(*) from cp_subfloor where run_id=?1) +
           (select count(*) from cp_mount where run_id=?1)",
        params![run_id],
        |r| r.get::<_, i64>(0),
    );
    Ok(readable.is_ok())
}

/// Delete one run's checkpoint rows and clear its manifest.
pub(crate) fn delete_checkpoint(tx: &Transaction<'_>, run_id: i64) -> StoreResult<()> {
    for sql in [
        "delete from checkpoint_meta where run_id=?1",
        "delete from cp_dir where run_id=?1",
        "delete from cp_identity where run_id=?1",
        "delete from cp_withheld where run_id=?1",
        "delete from cp_withheld_agg where run_id=?1",
        "delete from cp_subfloor where run_id=?1",
        "delete from cp_mount where run_id=?1",
    ] {
        tx.execute(sql, params![run_id])?;
    }
    tx.execute(
        "update scan_runs set resume_json=null where id=?1",
        params![run_id],
    )?;
    Ok(())
}

/// True when this run has written a checkpoint manifest or checkpoint rows.
pub(super) fn has_checkpoint(conn: &rusqlite::Connection, run_id: i64) -> StoreResult<bool> {
    let n: i64 = conn.query_row(
        "select
           (select count(*) from checkpoint_meta where run_id=?1) +
           (select count(*) from scan_runs where id=?1 and resume_json is not null)",
        params![run_id],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

fn kept_children(tx: &Transaction<'_>, run_id: i64) -> StoreResult<Vec<Vec<u8>>> {
    let mut stmt = tx
        .prepare("select path from cp_dir where run_id=?1 and state in ('completed', 'skipped')")?;
    let rows = stmt.query_map(params![run_id], |r| r.get(0))?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

fn raw_parent(path: &[u8]) -> &[u8] {
    match path.iter().rposition(|b| *b == b'/') {
        Some(0) => &path[..1],
        Some(i) => &path[..i],
        None => &[],
    }
}

fn issue_belongs_to_dir(raw: &[u8], dir: &[u8]) -> bool {
    raw == dir || raw_parent(raw) == dir
}

fn kept_issue(raw: &[u8], kept: &[Vec<u8>]) -> bool {
    kept.iter().any(|child| {
        raw == child.as_slice()
            || (raw.len() > child.len()
                && raw.starts_with(child)
                && raw.get(child.len()) == Some(&b'/'))
    })
}

/// HMAC-SHA256 of withheld directories, keyed by the store secret.
pub(crate) fn withheld_digest(secret: &[u8], dirs: &[(Vec<u8>, u64, u64)]) -> String {
    hmac::hex_digest(&hmac::hmac_sha256(secret, &hmac::withheld_message(dirs)))
}

pub(super) fn kind_str(k: Kind) -> &'static str {
    match k {
        Kind::File => "file",
        Kind::Dir => "dir",
        Kind::Symlink => "symlink",
        Kind::Other => "other",
    }
}
