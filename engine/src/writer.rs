//! Snapshot writer: batched inserts with the Q4 floor split, sealing and the
//! per-folder cache for retained tail snapshots.

use std::collections::HashMap;

use rusqlite::{params, Connection, Transaction, TransactionBehavior};

use crate::db::{
    month_bucket, MimeBucket, SealSummary, StoreError, StoreResult, INSERT_ENTRY, INSERT_ROLLUP,
    SCHEMA_VERSION,
};
use crate::entry::{Entry, Kind};
use crate::folder_totals::FolderTotal;
use crate::issues::ScanIssue;

pub(crate) fn encode_path(raw: &[u8]) -> String {
    let mut out = String::with_capacity(raw.len());
    for (i, part) in raw.split(|b| *b == b'/').enumerate() {
        if i > 0 {
            out.push('/');
        }
        out.push_str(&encode_component(part));
    }
    out
}

pub(crate) fn encode_component(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        // Valid names in the marker's namespace are escaped by doubling, so a
        // valid name can never collide with an encoded invalid one.
        Ok(s) => s.replace('\u{200B}', "\u{200B}\u{200B}"),
        Err(_) => {
            let lossy = String::from_utf8_lossy(raw);
            let mut h: u64 = 0xcbf2_9ce4_8422_2325;
            for b in raw {
                h ^= *b as u64;
                h = h.wrapping_mul(0x0000_0100_0000_01b3);
            }
            // Escape the marker in the lossy part too, so an invalid name can
            // never equal a valid name that was escaped by doubling.
            let escaped = lossy.replace('\u{200B}', "\u{200B}\u{200B}");
            format!("{escaped}\u{200B}[{h:016x}]")
        }
    }
}

/// Split raw path bytes into (parent, name) without any lossy conversion.
pub(crate) fn split_raw(raw: &[u8]) -> (&[u8], &[u8]) {
    match raw.iter().rposition(|b| *b == b'/') {
        Some(0) => (&raw[..1], &raw[1..]),
        Some(i) => (&raw[..i], &raw[i + 1..]),
        None => (&[], raw),
    }
}

fn hex(raw: &[u8]) -> String {
    let mut s = String::with_capacity(raw.len() * 2);
    for b in raw {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

#[derive(Default, Clone, Copy)]
struct RollupAgg {
    files: i64,
    logical: i64,
    ondisk: i64,
    newest_birth: i64,
    newest_mtime: i64,
}
/// Everything a sealed run must record, committed with the seal so a
/// finalization write can never fail separately from the snapshot.
#[derive(Clone, Debug, Default)]
pub struct Finalization {
    pub unreadable: i64,
    pub slow_dirs: i64,
    pub finished_at: i64,
    pub issues: Vec<ScanIssue>,
}

pub struct SnapshotWriter<'a> {
    conn: &'a mut Connection,
    snapshot_id: i64,
    container_id: String,
    floor_bytes: u64,
    rollups: HashMap<(String, String, MimeBucket), RollupAgg>,
    non_utf8: Vec<(String, String)>, // (hex raw, lossy display), capped
    non_utf8_total: i64,
    seen_small: std::collections::HashSet<(u64, u64)>,
    seen_small_clones: std::collections::HashSet<(u64, u64)>,
    excludes: Option<String>,
    run_id: Option<i64>,
    finalization: Option<Finalization>,
    complete_on_seal: bool,
    physical_ondisk: Option<i64>,
    root_total: Option<FolderTotal>,
    /// Folder totals pushed for seal. Checkpoint directory rows already exist,
    /// so seal updates their folder columns from this list.
    folder_rows: Vec<(Vec<u8>, i64, i64, i64)>,
    /// Bytes a resume adds to rollups an earlier checkpoint committed.
    top_ups: Vec<crate::db::seal::RollupTopUp>,
    pub written: u64,
    pub rolled_up: u64,
}

impl<'a> SnapshotWriter<'a> {
    pub(crate) fn new(
        conn: &'a mut Connection,
        snapshot_id: i64,
        container_id: &str,
        floor_bytes: u64,
    ) -> SnapshotWriter<'a> {
        SnapshotWriter {
            conn,
            snapshot_id,
            container_id: container_id.to_string(),
            floor_bytes,
            rollups: HashMap::new(),
            non_utf8: Vec::new(),
            non_utf8_total: 0,
            seen_small: std::collections::HashSet::new(),
            seen_small_clones: std::collections::HashSet::new(),
            excludes: None,
            run_id: None,
            finalization: None,
            complete_on_seal: false,
            physical_ondisk: None,
            root_total: None,
            folder_rows: Vec::new(),
            top_ups: Vec::new(),
            written: 0,
            rolled_up: 0,
        }
    }

    /// Insert one batch. Sub-floor files are aggregated instead of stored;
    /// directory rows carry zero sizes. Folders pushed here have no totals;
    /// a scan pushes them through `push_folders` instead.
    pub fn push_batch(&mut self, entries: &[Entry]) -> StoreResult<()> {
        self.insert(entries.iter().map(|e| (e, None)))
    }

    /// Insert folder rows with their descendant totals (SPEC §3.1).
    pub fn push_folders(&mut self, folders: &[FolderTotal]) -> StoreResult<()> {
        for folder in folders {
            self.folder_rows.push((
                folder.entry.path.clone(),
                folder.entry.size_logical as i64,
                folder.entry.size_ondisk as i64,
                folder.flags(),
            ));
        }
        self.insert(folders.iter().map(|f| (&f.entry, Some(f.flags()))))
    }

    /// The scan root has no row of its own; its total goes to the cache.
    pub fn set_root_total(&mut self, total: FolderTotal) {
        self.root_total = Some(total);
    }

    /// `FolderTotal::flags`, only for folders whose sizes are descendant totals.
    fn insert<'e>(
        &mut self,
        entries: impl Iterator<Item = (&'e Entry, Option<i64>)>,
    ) -> StoreResult<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            let mut stmt = tx.prepare_cached(INSERT_ENTRY)?;
            for (e, folder_flags) in entries {
                let path = encode_path(&e.path);
                // Parent and name come from the raw bytes: an invalid parent
                // component must stay distinct, and the mime bucket must see
                // the real file name without the hash marker.
                let (parent_raw, name_raw) = split_raw(&e.path);
                let parent = encode_path(parent_raw);
                let name = encode_component(name_raw);
                if std::str::from_utf8(&e.path).is_err() {
                    self.non_utf8_total += 1;
                    if self.non_utf8.len() < 1000 {
                        // Bounded rows, exact count.
                        self.non_utf8
                            .push((hex(&e.path), String::from_utf8_lossy(&e.path).into_owned()));
                    }
                }
                let mime = MimeBucket::of(&String::from_utf8_lossy(name_raw));
                let apple_double = i64::from(e.kind == Kind::File && name_raw.starts_with(b"._"));
                let bundle_root = i64::from(
                    e.kind == Kind::Dir
                        && crate::rules::bundle_kind(&String::from_utf8_lossy(name_raw)).is_some(),
                );
                // AppleDouble is metadata: stored (flagged) so its bytes stay in
                // totals, but never rolled up, so content counts can exclude it.
                let is_small_file =
                    e.kind == Kind::File && e.size_logical < self.floor_bytes && apple_double == 0;
                let birth_s = (e.birth_ns / 1_000_000_000) as i64;
                let mtime_s = (e.mtime_ns / 1_000_000_000) as i64;
                // Q8/FR-012: birthtime, else mtime marked approximate.
                let (bucket_ts, birth_approx) = if e.birth_ns > 0 {
                    (birth_s as u64, 0i64)
                } else {
                    (mtime_s.max(0) as u64, 1i64)
                };
                if is_small_file {
                    // Hardlinked and cloned small files keep their alias
                    // accounting but contribute physical bytes once.
                    let unique_inode = e.nlink <= 1 || self.seen_small.insert((e.dev, e.ino));
                    let unique_clone =
                        e.clone_id == 0 || self.seen_small_clones.insert((e.dev, e.clone_id));
                    let count_bytes = unique_inode && unique_clone;
                    let key = (parent.to_string(), month_bucket(bucket_ts), mime);
                    let agg = self.rollups.entry(key).or_default();
                    agg.files += 1;
                    // Logical bytes always accumulate (they are not a
                    // physical quantity); only allocated bytes dedupe.
                    agg.logical += e.size_logical as i64;
                    if count_bytes {
                        agg.ondisk += e.size_ondisk as i64;
                    }
                    agg.newest_birth =
                        agg.newest_birth
                            .max(if birth_approx == 0 { birth_s } else { 0 });
                    agg.newest_mtime = agg.newest_mtime.max(mtime_s);
                    self.rolled_up += 1;
                } else {
                    let (size_logical, size_ondisk) = if e.kind == Kind::Dir {
                        (0i64, 0i64)
                    } else {
                        (e.size_logical as i64, e.size_ondisk as i64)
                    };
                    stmt.execute(params![
                        self.snapshot_id,
                        self.container_id,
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
                        folder_flags.map(|_| e.size_logical as i64),
                        folder_flags.map(|_| e.size_ondisk as i64),
                        folder_flags,
                    ])?;
                    self.written += 1;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Mark the snapshot complete (called only when the scan finished with
    /// no unreadable directories) before sealing.
    /// Run finalization (status, counts, issue rows) to commit with the seal.
    pub fn set_finalization(&mut self, run_id: i64, finalization: Finalization) {
        self.run_id = Some(run_id);
        self.finalization = Some(finalization);
    }

    /// Exclusion provenance to store with the snapshot and its cache row
    /// (for example the mount points the scan skipped).
    pub fn set_excludes(&mut self, excludes_json: &str) {
        self.excludes = Some(excludes_json.to_string());
    }

    pub fn mark_complete(&mut self) {
        self.complete_on_seal = true;
    }

    /// Physical total from the scan (hardlinks and clones counted once); the
    /// stored snapshot total uses it instead of the per-path sum.
    pub fn set_physical_ondisk(&mut self, bytes: u64) {
        self.physical_ondisk = Some(bytes as i64);
    }

    pub(crate) fn top_up_rollups(&mut self, owed: Vec<crate::db::seal::RollupTopUp>) {
        self.top_ups = owed;
    }

    /// Write rollups and issues, fill the snapshot totals, and cache
    /// descendant-inclusive per-folder totals in `rollup_cache`.
    pub fn seal(self) -> StoreResult<SealSummary> {
        let (run_id, taken_at, engine_version, excludes_json, complete): (i64, i64, String, String, i64) =
            self.conn.query_row(
                "select run_id, taken_at, engine_version, excludes_json, complete from snapshots where id=?1",
                params![self.snapshot_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )?;
        if complete != 1 && !self.complete_on_seal {
            return Err(StoreError::IncompleteSnapshot(self.snapshot_id));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Discard may have removed the snapshot after the read above. The
        // write transaction decides, and a lost seal writes nothing.
        if !crate::db::seal::seal_allowed(&tx, self.snapshot_id, Some(run_id))? {
            return Err(StoreError::CheckpointRejected);
        }
        if let Some(excludes) = &self.excludes {
            tx.execute(
                "update snapshots set excludes_json=?2 where id=?1",
                params![self.snapshot_id, excludes],
            )?;
            if let Some(run_id) = self.run_id {
                tx.execute(
                    "update scan_runs set excludes_json=?2 where id=?1",
                    params![run_id, excludes],
                )?;
            }
        }
        if let Some(fin) = &self.finalization {
            if let Some(run_id) = self.run_id {
                for issue in &fin.issues {
                    crate::db::seal::insert_scan_issue(&tx, run_id, issue)?;
                }
                tx.execute(
                    "update scan_runs set status='complete', finished_at=?2,
                     unreadable_count=?3, slow_dir_count=?4 where id=?1 and status='running'",
                    params![run_id, fin.finished_at, fin.unreadable, fin.slow_dirs],
                )?;
            }
        }
        if self.complete_on_seal {
            // Same transaction as the seal: a failure cannot leave a
            // "complete" snapshot with no totals.
            tx.execute(
                "update snapshots set complete=1 where id=?1",
                params![self.snapshot_id],
            )?;
        }
        crate::db::seal::apply_top_ups(&tx, self.snapshot_id, &self.top_ups)?;
        let mut rollup_rows = 0i64;
        {
            let mut stmt = tx.prepare_cached(INSERT_ROLLUP)?;
            for ((parent, bucket, mime), agg) in &self.rollups {
                stmt.execute(params![
                    self.snapshot_id,
                    parent,
                    bucket,
                    mime.as_str(),
                    agg.files,
                    agg.logical,
                    agg.ondisk,
                    agg.newest_birth,
                    agg.newest_mtime,
                ])?;
                rollup_rows += 1;
            }
        }
        for (raw_hex, display) in &self.non_utf8 {
            let detail = format!("display={display}");
            crate::db::seal::insert_non_utf8_issue(&tx, run_id, raw_hex, &detail)?;
        }
        let (n, lo, _on): (i64, i64, i64) = tx.query_row(
            "select count(*), coalesce(sum(size_logical),0), coalesce(sum(size_ondisk),0) from entries where snapshot_id=?1",
            params![self.snapshot_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let (rn, rlo, ron): (i64, i64, i64) = tx.query_row(
            "select coalesce(sum(file_count),0), coalesce(sum(total_logical),0), coalesce(sum(total_ondisk),0) from small_file_rollups where snapshot_id=?1",
            params![self.snapshot_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        // AppleDouble companions are metadata, excluded from content counts
        // (FR-008); their bytes stay in the size totals because they are real
        // disk usage.
        let apple_double: i64 = tx.query_row(
            "select count(*) from entries where snapshot_id=?1 and apple_double=1",
            params![self.snapshot_id],
            |r| r.get(0),
        )?;
        // Without a physical total from the scan, dedupe hardlinks and clones
        // here (rollups already dedupe both).
        let stored_ondisk = match self.physical_ondisk {
            Some(bytes) => bytes,
            None => {
                let mut seen: std::collections::HashSet<(i64, i64)> = self
                    .seen_small
                    .iter()
                    .map(|(dev, ino)| (*dev as i64, *ino as i64))
                    .collect();
                let mut seen_clones: std::collections::HashSet<(i64, i64)> = self
                    .seen_small_clones
                    .iter()
                    .map(|(dev, id)| (*dev as i64, *id as i64))
                    .collect();
                let mut sum = ron;
                let mut stmt = tx.prepare_cached(
                    "select dev, ino, nlink, size_ondisk, clone_id from entries where snapshot_id=?1",
                )?;
                let rows = stmt.query_map(params![self.snapshot_id], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, Option<i64>>(4)?,
                    ))
                })?;
                for row in rows {
                    let (dev, ino, nlink, bytes, clone_id) = row?;
                    if nlink > 1 && !seen.insert((dev, ino)) {
                        continue;
                    }
                    if let Some(clone_id) = clone_id.filter(|id| *id != 0) {
                        if !seen_clones.insert((dev, clone_id)) {
                            continue;
                        }
                    }
                    sum += bytes;
                }
                sum
            }
        };
        let summary = SealSummary {
            entry_rows: n,
            rollup_rows,
            discovered: n + rn - apple_double,
            total_logical: lo + rlo,
            total_ondisk: stored_ondisk,
            non_utf8_paths: self.non_utf8_total,
        };
        tx.execute(
            "update snapshots set entry_count=?2, total_logical=?3, total_ondisk=?4,
             entries_retained=1 where id=?1",
            params![
                self.snapshot_id,
                summary.discovered,
                summary.total_logical,
                summary.total_ondisk
            ],
        )?;
        // Per-snapshot folder totals reuse the comparison-cache table with a
        // self pair (baseline = current = snapshot) and no excludes (the
        // snapshot already has its own excludes_json). This is a storage
        // convention for tail snapshots, not a real comparison cache entry.
        crate::db::seal::update_folder_totals(&tx, self.snapshot_id, &self.folder_rows)?;
        crate::db::seal::clear_sealed_checkpoint(&tx, run_id)?;
        let payload = folder_totals_json(&tx, self.snapshot_id, self.root_total.as_ref())?;
        tx.execute(
            "insert or replace into rollup_cache values(?1,?1,?2,?3,?4,?5,?6)",
            params![
                self.snapshot_id,
                engine_version,
                SCHEMA_VERSION.to_string(),
                self.excludes.clone().unwrap_or(excludes_json),
                taken_at,
                payload
            ],
        )?;
        tx.commit()?;
        Ok(summary)
    }
}

fn kind_str(k: Kind) -> &'static str {
    match k {
        Kind::File => "file",
        Kind::Dir => "dir",
        Kind::Symlink => "symlink",
        Kind::Other => "other",
    }
}

/// `{"folders":[[path, on-disk, logical, partial], ...]}`, root first.
/// Exactly empty folders are left out to keep the cache small.
fn folder_totals_json(
    tx: &Transaction<'_>,
    snapshot_id: i64,
    root: Option<&FolderTotal>,
) -> StoreResult<String> {
    let mut out = String::from("{\"folders\":[");
    let mut push = |path: &str, ondisk: i64, logical: i64, partial: bool| {
        if !out.ends_with('[') {
            out.push(',');
        }
        out.push('[');
        escape_json_into(path, &mut out);
        out.push_str(&format!(",{ondisk},{logical},{}]", i64::from(partial)));
    };
    if let Some(root) = root {
        let e = &root.entry;
        push(
            &encode_path(&e.path),
            e.size_ondisk as i64,
            e.size_logical as i64,
            root.partial,
        );
    }
    let mut stmt = tx.prepare_cached(
        "select path, folder_ondisk, folder_logical, folder_partial from entries
         where snapshot_id=?1 and (folder_ondisk > 0 or folder_logical > 0 or folder_partial > 0)
         order by path",
    )?;
    let mut rows = stmt.query(params![snapshot_id])?;
    while let Some(r) = rows.next()? {
        let path: String = r.get(0)?;
        push(&path, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? & 1 != 0);
    }
    out.push_str("]}");
    Ok(out)
}

fn escape_json_into(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_and_valid_names_do_not_collide() {
        let raw = b"abc\xff\xe2\x80\x8b";
        let encoded = encode_component(raw);
        // A valid name crafted from the lossy display plus the marker/hash.
        let suffix_at = encoded.rfind('\u{200B}').unwrap();
        let valid_name = format!("abc\u{FFFD}{}", &encoded[suffix_at..]);
        assert_ne!(encoded, encode_component(valid_name.as_bytes()));
    }

    #[test]
    fn ordinary_names_are_unchanged() {
        assert_eq!(encode_component(b"Report.pdf"), "Report.pdf");
    }
}
