//! One checkpoint commit transaction.

use rusqlite::{params, OptionalExtension, TransactionBehavior};

use super::hmac::{hex_digest, hmac_sha256, withheld_message};
use super::manifest::{encode_manifest, manifest_version};
use super::{kind_str, secret_bytes, CheckpointCommit};
use crate::db::{MimeBucket, Store, StoreResult, INSERT_ENTRY, INSERT_ROLLUP};
use crate::entry::Kind;
use crate::writer::{encode_component, encode_path, split_raw};

/// Insert the rows added since the previous commit. Writes nothing when the
/// run is not still running with its incomplete snapshot and owner identity.
pub fn commit_checkpoint(store: &mut Store, commit: &CheckpointCommit) -> StoreResult<bool> {
    let tx = store
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !commit_allowed(&tx, commit)? {
        return Ok(false);
    }
    let Some(secret) = secret_bytes(&tx)? else {
        return Ok(false);
    };
    insert_entries(&tx, commit)?;
    insert_rollups(&tx, commit)?;
    insert_issues(&tx, commit)?;
    insert_dirs(&tx, commit)?;
    insert_identities(&tx, commit)?;
    insert_withheld(&tx, commit)?;
    insert_subfloor(&tx, commit)?;
    insert_mounts(&tx, commit)?;
    insert_digests(&tx, commit, &secret)?;
    // Completion marks land only after this transaction has inserted the
    // directory entries. A crash before commit leaves the directory unfinished.
    for path in &commit.complete_dirs {
        tx.execute(
            "update cp_dir set state='completed' where run_id=?1 and path=?2",
            params![commit.run_id, path],
        )?;
    }
    tx.execute(
        "insert into checkpoint_meta(run_id, version, root_listed) values(?1, ?2, ?3)
         on conflict(run_id) do update set version=excluded.version,
           root_listed=max(checkpoint_meta.root_listed, excluded.root_listed)",
        params![
            commit.run_id,
            manifest_version(),
            i64::from(commit.root_listed)
        ],
    )?;
    let mut manifest = commit.manifest.clone();
    manifest.version = manifest_version();
    tx.execute(
        "update scan_runs set resume_json=?2 where id=?1",
        params![commit.run_id, encode_manifest(&manifest)],
    )?;
    tx.commit()?;
    Ok(true)
}

fn commit_allowed(tx: &rusqlite::Transaction<'_>, commit: &CheckpointCommit) -> StoreResult<bool> {
    struct CommitGate {
        status: String,
        pid: Option<i64>,
        started: Option<i64>,
        complete: i64,
        run_id: i64,
    }
    let row: Option<CommitGate> = tx
        .query_row(
            "select r.status, r.owner_pid, r.owner_started, s.complete, s.run_id
             from scan_runs r join snapshots s on s.run_id = r.id
             where r.id=?1 and s.id=?2",
            params![commit.run_id, commit.snapshot_id],
            |r| {
                Ok(CommitGate {
                    status: r.get(0)?,
                    pid: r.get(1)?,
                    started: r.get(2)?,
                    complete: r.get(3)?,
                    run_id: r.get(4)?,
                })
            },
        )
        .optional()?;
    let Some(CommitGate {
        status,
        pid,
        started,
        complete,
        run_id,
    }) = row
    else {
        return Ok(false);
    };
    Ok(status == "running"
        && complete == 0
        && run_id == commit.run_id
        && pid.is_some()
        && started.is_some())
}

fn insert_entries(tx: &rusqlite::Transaction<'_>, commit: &CheckpointCommit) -> StoreResult<()> {
    let mut stmt = tx.prepare_cached(INSERT_ENTRY)?;
    for e in &commit.entries {
        let path = encode_path(&e.path);
        let (parent_raw, name_raw) = split_raw(&e.path);
        let parent = encode_path(parent_raw);
        let name = encode_component(name_raw);
        let mime = MimeBucket::of(&String::from_utf8_lossy(name_raw));
        let apple_double = i64::from(e.kind == Kind::File && name_raw.starts_with(b"._"));
        let bundle_root = i64::from(
            e.kind == Kind::Dir
                && crate::rules::bundle_kind(&String::from_utf8_lossy(name_raw)).is_some(),
        );
        let birth_s = (e.birth_ns / 1_000_000_000) as i64;
        let mtime_s = (e.mtime_ns / 1_000_000_000) as i64;
        let birth_approx = if e.birth_ns > 0 { 0i64 } else { 1i64 };
        let (size_logical, size_ondisk) = if e.kind == Kind::Dir {
            (0i64, 0i64)
        } else {
            (e.size_logical as i64, e.size_ondisk as i64)
        };
        // Directory totals stay unset. Seal writes folder_* later.
        stmt.execute(params![
            commit.snapshot_id,
            commit.container_id,
            path,
            parent,
            name.as_str(),
            e.dev as i64,
            e.ino as i64,
            kind_str(e.kind),
            size_logical,
            size_ondisk,
            birth_s,
            mtime_s,
            (e.ctime_ns / 1_000_000_000) as i64,
            birth_approx,
            bundle_root,
            apple_double,
            i64::from(e.sparse),
            i64::from(e.dataless),
            e.nlink as i64,
            mime.as_str(),
            Option::<String>::None,
            Option::<i64>::None,
            Option::<String>::None,
            e.clone_id as i64,
            e.path.as_slice(),
            e.birth_ns as i64,
            e.mtime_ns as i64,
            Option::<i64>::None,
            Option::<i64>::None,
            Option::<i64>::None,
        ])?;
    }
    Ok(())
}

fn insert_rollups(tx: &rusqlite::Transaction<'_>, commit: &CheckpointCommit) -> StoreResult<()> {
    let mut stmt = tx.prepare_cached(INSERT_ROLLUP)?;
    for rollup in &commit.rollups {
        stmt.execute(params![
            commit.snapshot_id,
            encode_path(&rollup.parent),
            rollup.created_bucket,
            rollup.mime_bucket,
            rollup.file_count,
            rollup.total_logical,
            rollup.total_ondisk,
            rollup.newest_birth,
            rollup.newest_mtime,
        ])?;
    }
    Ok(())
}

fn insert_issues(tx: &rusqlite::Transaction<'_>, commit: &CheckpointCommit) -> StoreResult<()> {
    for issue in &commit.issues {
        let exists: bool = tx.query_row(
            "select exists(
               select 1 from scan_issues
               where run_id=?1 and kind=?2 and detail=?3 and raw_path=?4)",
            params![commit.run_id, issue.kind, issue.detail, issue.raw_path],
            |r| r.get(0),
        )?;
        if exists {
            continue;
        }
        tx.execute(
            "insert into scan_issues(run_id, path, kind, detail, skipped, raw_path)
             values(?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                commit.run_id,
                issue.path,
                issue.kind,
                issue.detail,
                issue.skipped,
                issue.raw_path
            ],
        )?;
    }
    Ok(())
}

fn insert_dirs(tx: &rusqlite::Transaction<'_>, commit: &CheckpointCommit) -> StoreResult<()> {
    for dir in &commit.dirs {
        // An already completed or skipped directory is not rewritten.
        tx.execute(
            "insert into cp_dir(run_id, path, dev, ino, state) values(?1, ?2, ?3, ?4, ?5)
             on conflict(run_id, path) do update set
               dev=coalesce(cp_dir.dev, excluded.dev),
               ino=coalesce(cp_dir.ino, excluded.ino),
               state=case
                 when cp_dir.state in ('completed', 'skipped') then cp_dir.state
                 else excluded.state
               end",
            params![commit.run_id, dir.path, dir.dev, dir.ino, dir.state],
        )?;
    }
    Ok(())
}

fn insert_identities(tx: &rusqlite::Transaction<'_>, commit: &CheckpointCommit) -> StoreResult<()> {
    for id in &commit.identities {
        // A withheld sighting stores no file path.
        let raw = if id.withheld {
            None
        } else {
            id.raw_path.clone()
        };
        tx.execute(
            "insert or ignore into cp_identity(
               run_id, seq, dev, ino, nlink, clone_id, logical, ondisk,
               scan_first_inode, scan_first_clone, writer_first_inode, writer_first_clone,
               raw_path, ancestor_path, withheld)
             values(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
            params![
                commit.run_id,
                id.seq,
                id.dev,
                id.ino,
                id.nlink,
                id.clone_id,
                id.logical,
                id.ondisk,
                i64::from(id.scan_first_inode),
                i64::from(id.scan_first_clone),
                i64::from(id.writer_first_inode),
                i64::from(id.writer_first_clone),
                raw,
                id.ancestor_path,
                i64::from(id.withheld)
            ],
        )?;
    }
    Ok(())
}

fn insert_withheld(tx: &rusqlite::Transaction<'_>, commit: &CheckpointCommit) -> StoreResult<()> {
    for row in &commit.withheld {
        tx.execute(
            "insert into cp_withheld_agg(
               run_id, path, hidden_logical, du_ondisk, dedup_ondisk,
               hidden_files, hidden_dirs, hidden_symlinks, hidden_others,
               mount_boundaries, unreadable_count, slow_count)
             values(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
             on conflict(run_id, path) do update set
               hidden_logical=excluded.hidden_logical,
               du_ondisk=excluded.du_ondisk,
               dedup_ondisk=excluded.dedup_ondisk,
               hidden_files=excluded.hidden_files,
               hidden_dirs=excluded.hidden_dirs,
               hidden_symlinks=excluded.hidden_symlinks,
               hidden_others=excluded.hidden_others,
               mount_boundaries=excluded.mount_boundaries,
               unreadable_count=excluded.unreadable_count,
               slow_count=excluded.slow_count",
            params![
                commit.run_id,
                row.path,
                row.hidden_logical,
                row.du_ondisk,
                row.dedup_ondisk,
                row.hidden_files,
                row.hidden_dirs,
                row.hidden_symlinks,
                row.hidden_others,
                row.mount_boundaries,
                row.unreadable_count,
                row.slow_count
            ],
        )?;
    }
    Ok(())
}

fn insert_subfloor(tx: &rusqlite::Transaction<'_>, commit: &CheckpointCommit) -> StoreResult<()> {
    for row in &commit.subfloor {
        tx.execute(
            "insert into cp_subfloor(run_id, path, logical, ondisk) values(?1,?2,?3,?4)
             on conflict(run_id, path) do update set
               logical=excluded.logical, ondisk=excluded.ondisk",
            params![commit.run_id, row.path, row.logical, row.ondisk],
        )?;
    }
    Ok(())
}

fn insert_mounts(tx: &rusqlite::Transaction<'_>, commit: &CheckpointCommit) -> StoreResult<()> {
    for row in &commit.mounts {
        tx.execute(
            "insert or ignore into cp_mount(run_id, path, dev, ino) values(?1,?2,?3,?4)",
            params![commit.run_id, row.path, row.dev, row.ino],
        )?;
    }
    Ok(())
}

fn insert_digests(
    tx: &rusqlite::Transaction<'_>,
    commit: &CheckpointCommit,
    secret: &[u8],
) -> StoreResult<()> {
    for check in &commit.withheld_checks {
        let digest = hex_digest(&hmac_sha256(secret, &withheld_message(&check.dirs)));
        tx.execute(
            "insert into cp_withheld(run_id, dir_path, digest, withheld_count)
             values(?1,?2,?3,?4)
             on conflict(run_id, dir_path) do update set
               digest=excluded.digest, withheld_count=excluded.withheld_count",
            params![
                commit.run_id,
                check.dir_path,
                digest,
                check.dirs.len() as i64
            ],
        )?;
    }
    Ok(())
}
