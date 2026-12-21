//! SQLite persistence (SPEC §5.3 schema).
//!
//! One machine-local database holds containers/volumes, scan runs, immutable
//! snapshots, baselines, entries, sub-floor rollups, moves, the rollup cache,
//! scan issues and the Trash log. WAL with a single writer.
//!
//! Q4 policy at write time: files below the size floor never get individual
//! `entries` rows; they are aggregated into `small_file_rollups` keyed by
//! `(parent_path, created month, mime bucket)`. Directory rows carry zero
//! sizes: folder totals come from descendants (SPEC §3.1), never from
//! directory `st_size`/`st_blocks`.

use std::collections::HashMap;
use std::fmt;
use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension};

use crate::entry::{Entry, Kind};

pub use crate::schema::SCHEMA_VERSION;

#[derive(Debug)]
pub enum StoreError {
    Sqlite(rusqlite::Error),
    /// The database was written by a newer engine (NFR-007: fail, never
    /// destroy the source).
    FutureSchema {
        found: i64,
        supported: i64,
    },
    /// Only complete scans can become baselines (FR-015/FR-023).
    IncompleteSnapshot(i64),
    /// No snapshot with that id.
    SnapshotNotFound(i64),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Sqlite(e) => write!(f, "sqlite: {e}"),
            StoreError::FutureSchema { found, supported } => write!(
                f,
                "database schema version {found} is newer than this engine supports ({supported}); refusing to modify it"
            ),
            StoreError::IncompleteSnapshot(id) => {
                write!(f, "snapshot {id} is not complete; it cannot become a baseline")
            }
            StoreError::SnapshotNotFound(id) => write!(f, "snapshot {id} does not exist"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError::Sqlite(e)
    }
}

pub type StoreResult<T> = Result<T, StoreError>;

use crate::schema::SCHEMA_V1;

const INSERT_ENTRY: &str = "insert or ignore into entries values(
  ?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23)";

const INSERT_ROLLUP: &str = "insert or replace into small_file_rollups
  values(?1,?2,?3,?4,?5,?6,?7,?8,?9)";

const INSERT_ISSUE: &str =
    "insert into scan_issues(run_id, path, kind, detail, skipped) values(?1,?2,?3,?4,?5)";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MimeBucket {
    Image,
    Video,
    Audio,
    Archive,
    Code,
    Text,
    Log,
    Doc,
    App,
    /// VM and disk images: never delete-suggestible (FR-039).
    Vm,
    Other,
}

impl MimeBucket {
    pub fn as_str(self) -> &'static str {
        match self {
            MimeBucket::Image => "image",
            MimeBucket::Video => "video",
            MimeBucket::Audio => "audio",
            MimeBucket::Archive => "archive",
            MimeBucket::Code => "code",
            MimeBucket::Text => "text",
            MimeBucket::Log => "log",
            MimeBucket::Doc => "doc",
            MimeBucket::App => "app",
            MimeBucket::Vm => "vm",
            MimeBucket::Other => "other",
        }
    }

    pub fn of(name: &str) -> MimeBucket {
        let ext = match name.rsplit_once('.') {
            Some((_, e)) => e.to_ascii_lowercase(),
            None => return MimeBucket::Other,
        };
        match ext.as_str() {
            "png" | "jpg" | "jpeg" | "heic" | "gif" | "tiff" | "webp" | "bmp" => MimeBucket::Image,
            "mp4" | "mov" | "mkv" | "avi" | "m4v" => MimeBucket::Video,
            "mp3" | "m4a" | "wav" | "flac" | "aac" => MimeBucket::Audio,
            "zip" | "gz" | "tar" | "7z" | "xz" | "bz2" | "pkg" => MimeBucket::Archive,
            "swift" | "rs" | "py" | "js" | "ts" | "c" | "h" | "cpp" | "go" | "java" | "rb"
            | "sh" => MimeBucket::Code,
            "txt" | "md" | "json" | "xml" | "csv" | "yaml" | "yml" | "toml" => MimeBucket::Text,
            "log" => MimeBucket::Log,
            "pdf" | "doc" | "docx" | "xls" | "xlsx" | "key" | "pages" | "ppt" | "pptx" => {
                MimeBucket::Doc
            }
            "app" => MimeBucket::App,
            // VM disk formats plus mountable disk images: same safety class.
            "qcow2" | "qcov2" | "vmdk" | "vdi" | "vhd" | "vhdx" | "ova" | "ovf" | "vbox"
            | "dmg" | "iso" | "sparseimage" | "sparsebundle" | "raw" | "img" => MimeBucket::Vm,
            _ => MimeBucket::Other,
        }
    }
}

/// `YYYY-MM` (UTC) for a Unix timestamp in seconds.
pub fn month_bucket(unix_secs: u64) -> String {
    let (y, m, _) = civil_from_days((unix_secs / 86400) as i64);
    format!("{y:04}-{m:02}")
}

/// Howard Hinnant's days-from-civil inverse.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// SQLite TEXT cannot hold arbitrary bytes. Valid UTF-8 components are kept
/// as-is; an invalid component becomes the lossy display form plus a
/// zero-width marker and an FNV-1a hash of that component's raw bytes. The
/// hash disambiguates distinct components (it is a disambiguator, not a
/// cryptographic guarantee); the raw path is also logged in `scan_issues`
/// (hex) for later Reveal/Copy/Trash.
///
/// Encoding is per component and joined with `/`, so
/// `path == parent_path + "/" + name` always holds and the folder-cache
/// ancestor walk stays coherent.
fn encode_path(raw: &[u8]) -> String {
    let mut out = String::with_capacity(raw.len());
    for (i, part) in raw.split(|b| *b == b'/').enumerate() {
        if i > 0 {
            out.push('/');
        }
        out.push_str(&encode_component(part));
    }
    out
}

fn encode_component(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(s) => s.to_string(),
        Err(_) => {
            let lossy = String::from_utf8_lossy(raw);
            let mut h: u64 = 0xcbf2_9ce4_8422_2325;
            for b in raw {
                h ^= *b as u64;
                h = h.wrapping_mul(0x0000_0100_0000_01b3);
            }
            format!("{lossy}\u{200B}[{h:016x}]")
        }
    }
}

/// Split raw path bytes into (parent, name) without any lossy conversion.
fn split_raw(raw: &[u8]) -> (&[u8], &[u8]) {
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SealSummary {
    pub entry_rows: i64,
    pub rollup_rows: i64,
    /// Entries plus rolled-up files (what `snapshots.entry_count` records).
    pub discovered: i64,
    pub total_logical: i64,
    pub total_ondisk: i64,
    pub non_utf8_paths: i64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RetentionSummary {
    pub kept_full: usize,
    pub kept_tail: usize,
    pub removed: usize,
    pub entries_deleted: u64,
}

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: &Path) -> StoreResult<Store> {
        let conn = Connection::open(path)?;
        Store::init(conn)
    }

    pub fn open_in_memory() -> StoreResult<Store> {
        Store::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> StoreResult<Store> {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "wal")?;
        conn.pragma_update(None, "synchronous", "normal")?;
        conn.pragma_update(None, "foreign_keys", "on")?;
        let store = Store { conn };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&self) -> StoreResult<()> {
        let v: i64 = self
            .conn
            .pragma_query_value(None, "user_version", |r| r.get(0))?;
        if v > SCHEMA_VERSION {
            return Err(StoreError::FutureSchema {
                found: v,
                supported: SCHEMA_VERSION,
            });
        }
        if v < SCHEMA_VERSION {
            // One transaction: a crash cannot leave a half-migrated schema.
            let script =
                format!("BEGIN;\n{SCHEMA_V1}\nPRAGMA user_version = {SCHEMA_VERSION};\nCOMMIT;");
            self.conn.execute_batch(&script)?;
        }
        Ok(())
    }

    /// Insert a scan run row and return its id.
    pub fn begin_scan_run(
        &mut self,
        container_id: &str,
        engine_version: &str,
        excludes_json: &str,
        started_at: i64,
    ) -> StoreResult<i64> {
        self.conn.execute(
            "insert into scan_runs(container_id, started_at, status, engine_version, excludes_json, unreadable_count, slow_dir_count, resume_json)
             values(?1, ?2, 'running', ?3, ?4, 0, 0, null)",
            params![container_id, started_at, engine_version, excludes_json],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn finish_scan_run(
        &mut self,
        run_id: i64,
        status: &str,
        unreadable: i64,
        finished_at: i64,
    ) -> StoreResult<()> {
        self.conn.execute(
            "update scan_runs set status=?2, unreadable_count=?3, finished_at=?4 where id=?1",
            params![run_id, status, unreadable, finished_at],
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_snapshot(
        &mut self,
        run_id: i64,
        container_id: &str,
        taken_at: i64,
        complete: bool,
        engine_version: &str,
        excludes_json: &str,
    ) -> StoreResult<i64> {
        self.conn.execute(
            "insert into snapshots(run_id, container_id, taken_at, complete, entry_count, total_logical, total_ondisk, engine_version, excludes_json)
             values(?1, ?2, ?3, ?4, 0, 0, 0, ?5, ?6)",
            params![run_id, container_id, taken_at, complete as i64, engine_version, excludes_json],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Acknowledge a baseline. Only complete snapshots qualify
    /// (FR-015/FR-023); the container comes from the snapshot itself.
    pub fn acknowledge_baseline(
        &mut self,
        snapshot_id: i64,
        acknowledged_at: i64,
        notes: &str,
    ) -> StoreResult<i64> {
        let row: Option<(i64, String)> = self
            .conn
            .query_row(
                "select complete, container_id from snapshots where id=?1",
                params![snapshot_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((complete, container_id)) = row else {
            return Err(StoreError::SnapshotNotFound(snapshot_id));
        };
        if complete != 1 {
            return Err(StoreError::IncompleteSnapshot(snapshot_id));
        }
        self.conn.execute(
            "insert into baselines(snapshot_id, container_id, acknowledged_at, notes) values(?1,?2,?3,?4)",
            params![snapshot_id, container_id, acknowledged_at, notes],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Append one Trash action to the audit log.
    #[allow(clippy::too_many_arguments)]
    pub fn log_trash(
        &mut self,
        at: i64,
        path: &str,
        trash_path: &str,
        bytes: i64,
        rule: &str,
        restore_status: &str,
    ) -> StoreResult<i64> {
        self.conn.execute(
            "insert into trash_log(at, path, trash_path, bytes, rule, restore_status) values(?1,?2,?3,?4,?5,?6)",
            params![at, path, trash_path, bytes, rule, restore_status],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Persist unreadable-path issues for a run.
    pub fn record_issues(
        &mut self,
        run_id: i64,
        issues: &[(String, String)],
    ) -> StoreResult<usize> {
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(INSERT_ISSUE)?;
            for (path, detail) in issues {
                stmt.execute(params![run_id, path, "scan", detail, 0])?;
            }
        }
        tx.commit()?;
        Ok(issues.len())
    }

    /// Issues of the newest scan run (for the remediation UI).
    pub fn recent_issues(&self, limit: usize) -> StoreResult<Vec<(String, String)>> {
        let mut stmt = self.conn.prepare_cached(
            "select path, detail from scan_issues
             where run_id = (select id from scan_runs order by id desc limit 1)
             order by path limit ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn latest_snapshot_id(&self) -> StoreResult<Option<i64>> {
        Ok(self
            .conn
            .query_row(
                "select id from snapshots where complete=1 order by taken_at desc, id desc limit 1",
                [],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn snapshot_ids_newest_first(&self) -> StoreResult<Vec<i64>> {
        let mut stmt = self
            .conn
            .prepare("select id from snapshots order by taken_at desc, id desc")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Enforce the retention policy per container (Q4/NFR-003 decisions
    /// 2026-12-19): newest `full_keep` snapshots keep their entries; the next
    /// `tail_cap` keep rollups and the rollup cache only; older ones are
    /// removed with their run, issues and move rows. Acknowledged baselines
    /// are exempt. One transaction per call.
    pub fn apply_retention(
        &mut self,
        full_keep: usize,
        tail_cap: usize,
    ) -> StoreResult<RetentionSummary> {
        let containers: Vec<String> = {
            let mut stmt = self
                .conn
                .prepare("select distinct container_id from snapshots order by container_id")?;
            let rows = stmt.query_map([], |r| r.get(0))?;
            rows.collect::<Result<_, _>>()?
        };
        let tx = self.conn.transaction()?;
        let mut out = RetentionSummary::default();
        for container in &containers {
            let ids: Vec<(i64, i64)> = {
                let mut stmt = tx.prepare(
                    "select s.id, s.complete from snapshots s
                     left join baselines b on b.snapshot_id = s.id
                     where b.id is null and s.container_id = ?1
                     order by s.taken_at desc, s.id desc",
                )?;
                let rows = stmt.query_map(params![container], |r| Ok((r.get(0)?, r.get(1)?)))?;
                rows.collect::<Result<Vec<(i64, i64)>, _>>()?
            };
            let mut full_slots = 0usize;
            let mut tail_slots = 0usize;
            for (id, complete) in &ids {
                // Only complete snapshots take full-entry slots; anything else
                // (incomplete scans, older history) lives in the tail.
                if *complete == 1 && full_slots < full_keep {
                    full_slots += 1;
                    out.kept_full += 1;
                    continue;
                }
                if tail_slots < tail_cap {
                    tail_slots += 1;
                    out.kept_tail += 1;
                    out.entries_deleted +=
                        tx.execute("delete from entries where snapshot_id=?1", params![id])? as u64;
                    continue;
                }
                out.removed += 1;
                out.entries_deleted +=
                    tx.execute("delete from entries where snapshot_id=?1", params![id])? as u64;
                tx.execute(
                    "delete from small_file_rollups where snapshot_id=?1",
                    params![id],
                )?;
                tx.execute(
                    "delete from rollup_cache where baseline_snapshot_id=?1 or current_snapshot_id=?1",
                    params![id],
                )?;
                tx.execute(
                    "delete from moves where baseline_snapshot_id=?1 or current_snapshot_id=?1",
                    params![id],
                )?;
                let run_id: Option<i64> = tx
                    .query_row(
                        "select run_id from snapshots where id=?1",
                        params![id],
                        |r| r.get(0),
                    )
                    .optional()?;
                tx.execute("delete from snapshots where id=?1", params![id])?;
                if let Some(run_id) = run_id {
                    tx.execute("delete from scan_issues where run_id=?1", params![run_id])?;
                    tx.execute("delete from scan_runs where id=?1", params![run_id])?;
                }
            }
        }
        tx.commit()?;
        Ok(out)
    }

    /// Drop a snapshot that will never be sealed (for example an incomplete
    /// scan): entries, rollups, cache, the snapshot row and its run, in one
    /// transaction.
    pub fn discard_snapshot(&mut self, snapshot_id: i64) -> StoreResult<()> {
        self.discard_inner(snapshot_id, false)
    }

    /// Discard the snapshot's data but keep the run row (and its issues), so a
    /// partial scan stays visible for remediation.
    pub fn discard_snapshot_keep_run(&mut self, snapshot_id: i64) -> StoreResult<()> {
        self.discard_inner(snapshot_id, true)
    }

    fn discard_inner(&mut self, snapshot_id: i64, keep_run: bool) -> StoreResult<()> {
        let tx = self.conn.transaction()?;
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
        let run_id: Option<i64> = tx
            .query_row(
                "select run_id from snapshots where id=?1",
                params![snapshot_id],
                |r| r.get(0),
            )
            .optional()?;
        tx.execute("delete from snapshots where id=?1", params![snapshot_id])?;
        if let (Some(run_id), false) = (run_id, keep_run) {
            tx.execute("delete from scan_issues where run_id=?1", params![run_id])?;
            tx.execute("delete from scan_runs where id=?1", params![run_id])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Bound partial runs (no snapshot, kept for their issues): newest
    /// `keep` per container, older ones and their issues removed.
    pub fn prune_partial_runs(&mut self, keep: usize) -> StoreResult<usize> {
        let tx = self.conn.transaction()?;
        let removed = tx.execute(
            "delete from scan_runs where id in (
               select id from (
                 select id, row_number() over (partition by container_id order by id desc) rn
                 from scan_runs where id not in (select run_id from snapshots)
               ) where rn > ?1
             )",
            params![keep as i64],
        )?;
        tx.execute(
            "delete from scan_issues where run_id not in (select id from scan_runs)",
            [],
        )?;
        tx.commit()?;
        Ok(removed)
    }

    pub fn start_snapshot_writer(
        &mut self,
        snapshot_id: i64,
        container_id: &str,
        floor_bytes: u64,
    ) -> SnapshotWriter<'_> {
        SnapshotWriter {
            conn: &mut self.conn,
            snapshot_id,
            container_id: container_id.to_string(),
            floor_bytes,
            rollups: HashMap::new(),
            non_utf8: Vec::new(),
            complete_on_seal: false,
            physical_ondisk: None,
            written: 0,
            rolled_up: 0,
        }
    }
}

pub struct SnapshotWriter<'a> {
    conn: &'a mut Connection,
    snapshot_id: i64,
    container_id: String,
    floor_bytes: u64,
    rollups: HashMap<(String, String, MimeBucket), RollupAgg>,
    non_utf8: Vec<(String, String)>, // (hex raw, lossy display)
    complete_on_seal: bool,
    physical_ondisk: Option<i64>,
    pub written: u64,
    pub rolled_up: u64,
}

impl SnapshotWriter<'_> {
    /// Insert one batch. Sub-floor files are aggregated instead of stored;
    /// directory rows carry zero sizes (descendant sums are computed by the
    /// consumer, SPEC §3.1).
    pub fn push_batch(&mut self, entries: &[Entry]) -> StoreResult<()> {
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(INSERT_ENTRY)?;
            for e in entries {
                let path = encode_path(&e.path);
                // Parent and name come from the raw bytes: an invalid parent
                // component must stay distinct, and the mime bucket must see
                // the real file name without the hash marker.
                let (parent_raw, name_raw) = split_raw(&e.path);
                let parent = encode_path(parent_raw);
                let name = encode_component(name_raw);
                if std::str::from_utf8(&e.path).is_err() {
                    self.non_utf8
                        .push((hex(&e.path), String::from_utf8_lossy(&e.path).into_owned()));
                }
                let mime = MimeBucket::of(&String::from_utf8_lossy(name_raw));
                let apple_double = i64::from(e.kind == Kind::File && name_raw.starts_with(b"._"));
                let bundle_root =
                    i64::from(e.kind == Kind::Dir && crate::rules::bundle_kind(&name).is_some());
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
                    let key = (parent.to_string(), month_bucket(bucket_ts), mime);
                    let agg = self.rollups.entry(key).or_default();
                    agg.files += 1;
                    agg.logical += e.size_logical as i64;
                    agg.ondisk += e.size_ondisk as i64;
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
    pub fn mark_complete(&mut self) {
        self.complete_on_seal = true;
    }

    /// Physical total from the scan (hardlinks and clones counted once); the
    /// stored snapshot total uses it instead of the per-path sum.
    pub fn set_physical_ondisk(&mut self, bytes: u64) {
        self.physical_ondisk = Some(bytes as i64);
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
        let tx = self.conn.transaction()?;
        if self.complete_on_seal {
            // Same transaction as the seal: a failure cannot leave a
            // "complete" snapshot with no totals.
            tx.execute(
                "update snapshots set complete=1 where id=?1",
                params![self.snapshot_id],
            )?;
        }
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
        {
            let mut stmt = tx.prepare_cached(INSERT_ISSUE)?;
            for (raw_hex, display) in &self.non_utf8 {
                stmt.execute(params![
                    run_id,
                    raw_hex,
                    "non_utf8_path",
                    format!("display={display}"),
                    1i64,
                ])?;
            }
        }
        let (n, lo, on): (i64, i64, i64) = tx.query_row(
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
        let stored_ondisk = self.physical_ondisk.unwrap_or(on + ron);
        let summary = SealSummary {
            entry_rows: n,
            rollup_rows,
            discovered: n + rn - apple_double,
            total_logical: lo + rlo,
            total_ondisk: stored_ondisk,
            non_utf8_paths: self.non_utf8.len() as i64,
        };
        tx.execute(
            "update snapshots set entry_count=?2, total_logical=?3, total_ondisk=?4 where id=?1",
            params![
                self.snapshot_id,
                summary.discovered,
                summary.total_logical,
                summary.total_ondisk
            ],
        )?;
        // Descendant-inclusive folder totals: own bytes per folder, then each
        // folder's total added to every ancestor.
        let mut own: HashMap<String, i64> = HashMap::new();
        {
            let mut stmt = tx.prepare_cached(
                "select parent_path, sum(bytes) from (
                   select parent_path, size_ondisk bytes from entries where snapshot_id=?1
                   union all
                   select parent_path, total_ondisk bytes from small_file_rollups where snapshot_id=?1
                 ) group by parent_path",
            )?;
            let rows = stmt.query_map(params![self.snapshot_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })?;
            for row in rows {
                let (p, b) = row?;
                *own.entry(p).or_default() += b;
            }
        }
        let mut inclusive: HashMap<String, i64> = HashMap::new();
        for (folder, bytes) in &own {
            let mut cur: &str = folder;
            loop {
                *inclusive.entry(cur.to_string()).or_default() += bytes;
                if cur == "/" || cur.is_empty() {
                    break;
                }
                match cur.rfind('/') {
                    Some(0) => cur = "/",
                    Some(i) => cur = &cur[..i],
                    None => break,
                }
            }
        }
        let mut folders: Vec<(&String, &i64)> = inclusive.iter().collect();
        folders.sort();
        // Per-snapshot folder totals reuse the comparison-cache table with a
        // self pair (baseline = current = snapshot) and no excludes (the
        // snapshot already has its own excludes_json). This is a storage
        // convention for tail snapshots, not a real comparison cache entry.
        let payload = folder_totals_json(&folders);
        tx.execute(
            "insert or replace into rollup_cache values(?1,?1,?2,?3,?4,?5,?6)",
            params![
                self.snapshot_id,
                engine_version,
                SCHEMA_VERSION.to_string(),
                excludes_json,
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

fn folder_totals_json(folders: &[(&String, &i64)]) -> String {
    let mut out = String::with_capacity(folders.len() * 32 + 32);
    out.push_str("{\"folders\":[");
    for (i, (path, bytes)) in folders.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push('[');
        escape_json_into(path, &mut out);
        out.push(',');
        out.push_str(&bytes.to_string());
        out.push(']');
    }
    out.push_str("]}");
    out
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
#[path = "db_tests.rs"]
mod tests;
