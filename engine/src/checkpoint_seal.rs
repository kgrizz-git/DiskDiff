//! Seal updates that checkpoint rows require.
//!
//! A checkpoint inserts directory rows before seal. `insert or ignore` leaves
//! those rows unchanged, so seal writes the folder-total columns itself.
//! Seal also skips an issue the checkpoint already stored, matched by raw
//! path, kind, and detail, and it removes the checkpoint only while the run
//! is still running.

use rusqlite::{params, OptionalExtension, Transaction};

use crate::db::{StoreError, StoreResult};
use crate::issues::ScanIssue;

/// True when this snapshot and, if known, its run may still be sealed.
pub fn seal_allowed(
    tx: &Transaction<'_>,
    snapshot_id: i64,
    run_id: Option<i64>,
) -> StoreResult<bool> {
    let present: Option<i64> = tx
        .query_row(
            "select id from snapshots where id=?1",
            params![snapshot_id],
            |r| r.get(0),
        )
        .optional()?;
    if present.is_none() {
        return Ok(false);
    }
    let Some(run_id) = run_id else {
        return Ok(true);
    };
    let status: Option<String> = tx
        .query_row(
            "select status from scan_runs where id=?1",
            params![run_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(status.as_deref() == Some("running"))
}

/// Write folder totals onto directory rows the checkpoint already inserted.
pub fn update_folder_totals(
    tx: &Transaction<'_>,
    snapshot_id: i64,
    folders: &[(Vec<u8>, i64, i64, i64)],
) -> StoreResult<()> {
    for (raw, logical, ondisk, flags) in folders {
        tx.execute(
            "update entries set folder_logical=?3, folder_ondisk=?4, folder_partial=?5
             where snapshot_id=?1 and raw_path=?2 and kind='dir'",
            params![snapshot_id, raw, logical, ondisk, flags],
        )?;
    }
    Ok(())
}

/// True when this run already stores the same raw path, kind, and detail.
pub fn issue_stored(
    tx: &Transaction<'_>,
    run_id: i64,
    raw_path: &[u8],
    kind: &str,
    detail: &str,
) -> StoreResult<bool> {
    let exists: bool = tx.query_row(
        "select exists(select 1 from scan_issues
         where run_id=?1 and raw_path=?2 and kind=?3 and detail=?4)",
        params![run_id, raw_path, kind, detail],
        |r| r.get(0),
    )?;
    Ok(exists)
}

/// Insert a scan issue unless this run already stores the same raw path,
/// kind, and detail. The row keeps both the display path and the raw bytes.
pub fn insert_scan_issue(tx: &Transaction<'_>, run_id: i64, issue: &ScanIssue) -> StoreResult<()> {
    if issue_stored(tx, run_id, &issue.raw, "scan", &issue.detail)? {
        return Ok(());
    }
    tx.execute(
        "insert into scan_issues(run_id, path, kind, detail, skipped, raw_path)
         values(?1, ?2, 'scan', ?3, 0, ?4)",
        params![run_id, issue.path, issue.detail, issue.raw],
    )?;
    Ok(())
}

/// Insert a non-UTF-8 issue unless this run already stores the same raw path,
/// kind, and detail. `raw_hex` is the hex encoding of the original path.
pub fn insert_non_utf8_issue(
    tx: &Transaction<'_>,
    run_id: i64,
    raw_hex: &str,
    detail: &str,
) -> StoreResult<()> {
    let raw = raw_from_hex(raw_hex).ok_or(StoreError::CheckpointRejected)?;
    if issue_stored(tx, run_id, &raw, "non_utf8_path", detail)? {
        return Ok(());
    }
    tx.execute(
        "insert into scan_issues(run_id, path, kind, detail, skipped, raw_path)
         values(?1, ?2, 'non_utf8_path', ?3, 1, ?4)",
        params![run_id, raw_hex, detail, raw],
    )?;
    Ok(())
}

/// Decode a hex path written by the snapshot writer. Odd length or a
/// non-hex digit is rejected so a bad sample cannot be stored.
fn raw_from_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let bytes = hex.as_bytes();
    let mut raw = Vec::with_capacity(bytes.len() / 2);
    let mut i = 0;
    while i < bytes.len() {
        raw.push((hex_digit(bytes[i])? << 4) | hex_digit(bytes[i + 1])?);
        i += 2;
    }
    Some(raw)
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// On-disk bytes owed to one folder's committed rollup.
pub struct RollupTopUp {
    pub parent: Vec<u8>,
    pub mime: &'static str,
    pub month: String,
    pub ondisk: i64,
}

/// Add owed bytes to a committed rollup row of the same folder, preferring the
/// file's own kind and month. This runs inside the seal, so it is applied at most once.
pub fn apply_top_ups(
    tx: &Transaction<'_>,
    snapshot_id: i64,
    owed: &[RollupTopUp],
) -> StoreResult<()> {
    for row in owed {
        tx.execute(
            "update small_file_rollups set total_ondisk = total_ondisk + ?4
             where rowid = (select rowid from small_file_rollups
                            where snapshot_id=?1 and parent_path=?2
                            order by mime_bucket=?3 desc, created_bucket=?5 desc,
                                     created_bucket limit 1)",
            params![
                snapshot_id,
                crate::writer::encode_path(&row.parent),
                row.mime,
                row.ondisk,
                row.month
            ],
        )?;
    }
    Ok(())
}

/// Drop the checkpoint after a successful seal.
pub fn clear_sealed_checkpoint(tx: &Transaction<'_>, run_id: i64) -> StoreResult<()> {
    crate::db::checkpoint::delete_checkpoint(tx, run_id)
}
