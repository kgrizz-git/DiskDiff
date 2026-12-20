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
            "txt" | "md" | "json" | "xml" | "csv" | "log" | "yaml" | "yml" | "toml" => {
                MimeBucket::Text
            }
            "pdf" | "doc" | "docx" | "xls" | "xlsx" | "key" | "pages" | "ppt" | "pptx" => {
                MimeBucket::Doc
            }
            "app" => MimeBucket::App,
            // VM disk formats plus mountable disk images: same safety class.
            "qcow2" | "qcov2" | "vmdk" | "vdi" | "vhd" | "vhdx" | "ova" | "ovf" | "vbox"
            | "dmg" | "iso" | "sparseimage" | "sparsebundle" => MimeBucket::Vm,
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

/// Reversible-enough, collision-free TEXT form of a raw path.
///
/// Valid UTF-8 is kept as-is. Invalid paths get the lossy display form plus a
/// zero-width marker and an FNV-1a hash of the raw bytes, so two distinct
/// paths can never collapse into one row; the raw bytes are also logged in
/// `scan_issues` (hex) for later Reveal/Copy/Trash.
fn encode_path(raw: &[u8]) -> (String, bool) {
    match std::str::from_utf8(raw) {
        Ok(s) => (s.to_string(), false),
        Err(_) => {
            let lossy = String::from_utf8_lossy(raw);
            let mut h: u64 = 0xcbf2_9ce4_8422_2325;
            for b in raw {
                h ^= *b as u64;
                h = h.wrapping_mul(0x0000_0100_0000_01b3);
            }
            (format!("{lossy}\u{200B}[{h:016x}]"), true)
        }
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

    /// Acknowledge a baseline. Only complete snapshots qualify (FR-015/FR-023).
    pub fn acknowledge_baseline(
        &mut self,
        snapshot_id: i64,
        container_id: &str,
        acknowledged_at: i64,
        notes: &str,
    ) -> StoreResult<i64> {
        let complete: Option<i64> = self
            .conn
            .query_row(
                "select complete from snapshots where id=?1",
                params![snapshot_id],
                |r| r.get(0),
            )
            .optional()?;
        if complete != Some(1) {
            return Err(StoreError::IncompleteSnapshot(snapshot_id));
        }
        self.conn.execute(
            "insert into baselines(snapshot_id, container_id, acknowledged_at, notes) values(?1,?2,?3,?4)",
            params![snapshot_id, container_id, acknowledged_at, notes],
        )?;
        Ok(self.conn.last_insert_rowid())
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
            let ids: Vec<i64> = {
                let mut stmt = tx.prepare(
                    "select s.id from snapshots s
                     left join baselines b on b.snapshot_id = s.id
                     where b.id is null and s.container_id = ?1
                     order by s.taken_at desc, s.id desc",
                )?;
                let rows = stmt.query_map(params![container], |r| r.get(0))?;
                rows.collect::<Result<Vec<i64>, _>>()?
            };
            for (i, id) in ids.iter().enumerate() {
                if i < full_keep {
                    out.kept_full += 1;
                } else if i < full_keep + tail_cap {
                    out.kept_tail += 1;
                    out.entries_deleted +=
                        tx.execute("delete from entries where snapshot_id=?1", params![id])? as u64;
                } else {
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
        }
        tx.commit()?;
        Ok(out)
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
                let is_small_file = e.kind == Kind::File && e.size_logical < self.floor_bytes;
                let (path, was_invalid) = encode_path(&e.path);
                if was_invalid {
                    self.non_utf8
                        .push((hex(&e.path), String::from_utf8_lossy(&e.path).into_owned()));
                }
                let (parent, name) = split_path(&path);
                let mime = MimeBucket::of(name);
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
                        name,
                        e.dev as i64,
                        e.ino as i64,
                        kind_str(e.kind),
                        size_logical,
                        size_ondisk,
                        birth_s,
                        mtime_s,
                        (e.ctime_ns / 1_000_000_000) as i64,
                        birth_approx,
                        0i64,
                        0i64,
                        0i64,
                        0i64,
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

    /// Write rollups and issues, fill the snapshot totals, and cache
    /// descendant-inclusive per-folder totals in `rollup_cache`.
    pub fn seal(self) -> StoreResult<SealSummary> {
        let (run_id, taken_at, engine_version, excludes_json): (i64, i64, String, String) =
            self.conn.query_row(
                "select run_id, taken_at, engine_version, excludes_json from snapshots where id=?1",
                params![self.snapshot_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
        let tx = self.conn.transaction()?;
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
        let summary = SealSummary {
            entry_rows: n,
            rollup_rows,
            discovered: n + rn,
            total_logical: lo + rlo,
            total_ondisk: on + ron,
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
            let mut cur = folder.as_str();
            loop {
                *inclusive.entry(cur.to_string()).or_default() += bytes;
                match cur.rfind('/') {
                    Some(0) => {
                        *inclusive.entry("/".to_string()).or_default() += bytes;
                        break;
                    }
                    Some(i) => cur = &cur[..i],
                    None => break,
                }
            }
        }
        let mut folders: Vec<(&String, &i64)> = inclusive.iter().collect();
        folders.sort();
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

fn split_path(path: &str) -> (&str, &str) {
    if path == "/" {
        return ("", "/");
    }
    let trimmed = path.strip_suffix('/').unwrap_or(path);
    match trimmed.rfind('/') {
        Some(0) => ("/", &trimmed[1..]),
        Some(i) => (&trimmed[..i], &trimmed[i + 1..]),
        None => ("", trimmed),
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
mod tests {
    use super::*;

    fn entry(path: &str, kind: Kind, size: u64) -> Entry {
        Entry {
            path: path.as_bytes().to_vec(),
            dev: 1,
            ino: 2,
            clone_id: 0,
            kind,
            nlink: 1,
            size_logical: size,
            size_ondisk: size,
            birth_ns: 1_700_000_000_000_000_000,
            mtime_ns: 1_700_000_100_000_000_000,
            ctime_ns: 1_700_000_100_000_000_000,
        }
    }

    fn setup(container: &str, taken_at: i64) -> (Store, i64) {
        let mut store = Store::open_in_memory().unwrap();
        let run = store
            .begin_scan_run(container, "diskscan 0.1", "[]", taken_at)
            .unwrap();
        let snap = store
            .insert_snapshot(run, container, taken_at, true, "diskscan 0.1", "[]")
            .unwrap();
        (store, snap)
    }

    #[test]
    fn month_buckets() {
        assert_eq!(month_bucket(0), "1970-01");
        assert_eq!(month_bucket(1_700_000_000), "2023-11");
        assert_eq!(month_bucket(1_735_689_600), "2025-01");
    }

    #[test]
    fn mime_buckets() {
        assert_eq!(MimeBucket::of("a.png"), MimeBucket::Image);
        assert_eq!(MimeBucket::of("a.MOV"), MimeBucket::Video);
        assert_eq!(MimeBucket::of("noext"), MimeBucket::Other);
        assert_eq!(MimeBucket::of("x.rs"), MimeBucket::Code);
        assert_eq!(MimeBucket::of("vm.qcow2"), MimeBucket::Vm);
        assert_eq!(MimeBucket::of("disk.dmg"), MimeBucket::Vm);
    }

    #[test]
    fn split_path_edges() {
        assert_eq!(split_path("/"), ("", "/"));
        assert_eq!(split_path("/a"), ("/", "a"));
        assert_eq!(split_path("/a/b"), ("/a", "b"));
        assert_eq!(split_path("rel"), ("", "rel"));
        assert_eq!(split_path("/a/"), ("/", "a"));
    }

    #[test]
    fn non_utf8_paths_stay_distinct_and_logged() {
        let (mut store, snap) = setup("c1", 1);
        let mut a = entry("/x", Kind::File, 20 << 20);
        a.path = vec![b'/', b'x', 0xff];
        let mut b = entry("/x", Kind::File, 20 << 20);
        b.path = vec![b'/', b'x', 0xfe];
        let mut w = store.start_snapshot_writer(snap, "c1", 10 << 20);
        w.push_batch(&[a, b]).unwrap();
        let sealed = w.seal().unwrap();
        assert_eq!(sealed.non_utf8_paths, 2);
        assert_eq!(sealed.entry_rows, 2); // no lossy collision
        let issues: i64 = store
            .conn
            .query_row(
                "select count(*) from scan_issues where kind='non_utf8_path'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(issues, 2);
    }

    #[test]
    fn floor_splits_entries_and_rollups() {
        let (mut store, snap) = setup("c1", 100);
        let mut w = store.start_snapshot_writer(snap, "c1", 10 << 20);
        w.push_batch(&[
            entry("/a/big.bin", Kind::File, 20 << 20),
            entry("/a/exact.bin", Kind::File, 10 << 20), // == floor: kept
            entry("/a/small1.bin", Kind::File, 1 << 20),
            entry("/a/small2.png", Kind::File, 2 << 20),
            entry("/a", Kind::Dir, 99 << 20), // dir metadata must not count
        ])
        .unwrap();
        w.push_batch(&[entry("/a/small3.bin", Kind::File, 3 << 20)])
            .unwrap();
        let sealed = w.seal().unwrap();
        assert_eq!(sealed.entry_rows, 3); // big.bin + exact.bin + dir /a
        assert_eq!(sealed.rollup_rows, 2); // (bin, 2 files), (png, 1 file)
        assert_eq!(sealed.discovered, 6);
        assert_eq!(sealed.total_logical, (20 + 10 + 1 + 2 + 3) << 20);
        let (entry_count, total_ondisk): (i64, i64) = store
            .conn
            .query_row(
                "select entry_count, total_ondisk from snapshots where id=?1",
                [snap],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(entry_count, 6);
        assert_eq!(total_ondisk, sealed.total_ondisk);
        // Rollup row contents.
        let (bucket, mime, count, newest_birth): (String, String, i64, i64) = store
            .conn
            .query_row(
                "select created_bucket, mime_bucket, file_count, newest_birth from small_file_rollups
                 where snapshot_id=?1 and parent_path='/a' and mime_bucket='other'",
                [snap],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(bucket, "2023-11");
        assert_eq!(mime, "other");
        assert_eq!(count, 2);
        assert!(newest_birth > 0);
        // Sub-floor paths are not stored individually.
        let small_rows: i64 = store
            .conn
            .query_row(
                "select count(*) from entries where snapshot_id=?1 and path like '%small%'",
                [snap],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(small_rows, 0);
    }

    #[test]
    fn folder_cache_is_descendant_inclusive() {
        let (mut store, snap) = setup("c1", 100);
        let mut w = store.start_snapshot_writer(snap, "c1", 10 << 20);
        w.push_batch(&[
            entry("/a/big.bin", Kind::File, 20 << 20),
            entry("/a/b/c.bin", Kind::File, 30 << 20),
        ])
        .unwrap();
        w.seal().unwrap();
        let payload: String = store
            .conn
            .query_row(
                "select payload_json from rollup_cache where baseline_snapshot_id=?1 and current_snapshot_id=?1",
                [snap],
                |r| r.get(0),
            )
            .unwrap();
        assert!(payload.contains("[\"/a\",52428800]"), "payload: {payload}");
        assert!(payload.contains("[\"/\",52428800]"), "payload: {payload}");
    }

    #[test]
    fn missing_birthtime_uses_mtime_bucket() {
        let (mut store, snap) = setup("c1", 100);
        let mut e = entry("/a/old.bin", Kind::File, 1 << 20);
        e.birth_ns = 0;
        e.mtime_ns = 1_735_689_600_000_000_000; // 2025-01
        let mut w = store.start_snapshot_writer(snap, "c1", 10 << 20);
        w.push_batch(&[e]).unwrap();
        w.seal().unwrap();
        let (bucket, newest_birth): (String, i64) = store
            .conn
            .query_row(
                "select created_bucket, newest_birth from small_file_rollups where snapshot_id=?1",
                [snap],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(bucket, "2025-01");
        assert_eq!(newest_birth, 0); // approximate: birthtime unknown
    }

    #[test]
    fn retention_is_per_container_and_keeps_baselines() {
        let mut store = Store::open_in_memory().unwrap();
        let mut snaps = Vec::new();
        for container in ["c1", "c2"] {
            for i in 0..6 {
                let run = store.begin_scan_run(container, "v", "[]", i).unwrap();
                let snap = store
                    .insert_snapshot(run, container, i, true, "v", "[]")
                    .unwrap();
                let mut w = store.start_snapshot_writer(snap, container, 10 << 20);
                w.push_batch(&[
                    entry(&format!("/{container}/f{i}"), Kind::File, 20 << 20),
                    entry(&format!("/{container}/small{i}"), Kind::File, 1),
                ])
                .unwrap();
                w.seal().unwrap();
                snaps.push((container, snap));
            }
        }
        // Baseline on the oldest c1 snapshot: it must survive.
        let oldest_c1 = snaps[0].1;
        store
            .acknowledge_baseline(oldest_c1, "c1", 0, "keep")
            .unwrap();
        let r = store.apply_retention(2, 3).unwrap();
        // Per container: 2 full + 3 tail; c1 has 5 non-baseline + 1 baseline.
        assert_eq!(r.kept_full, 4);
        assert_eq!(r.kept_tail, 6);
        assert_eq!(r.removed, 1); // c2: 6 non-baseline snapshots -> 5 kept (2 full + 3 tail), 1 removed; c1 keeps all 5 non-baseline
        let per_container: Vec<(String, i64)> = store
            .conn
            .prepare("select container_id, count(*) from snapshots group by container_id order by container_id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            per_container,
            vec![("c1".to_string(), 6), ("c2".to_string(), 5)]
        );
        let entries: i64 = store
            .conn
            .query_row("select count(*) from entries", [], |r| r.get(0))
            .unwrap();
        assert_eq!(entries, 5); // 2 full per container + the baseline
        let rollups: i64 = store
            .conn
            .query_row("select count(*) from small_file_rollups", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rollups, 11); // everything except the one removed snapshot
                                 // Tail snapshots kept their rollups and cache, lost their entries.
        let tail_cache: i64 = store
            .conn
            .query_row("select count(*) from rollup_cache", [], |r| r.get(0))
            .unwrap();
        assert_eq!(tail_cache, 11);
        let runs: i64 = store
            .conn
            .query_row("select count(*) from scan_runs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(runs, 11);
    }

    #[test]
    fn incomplete_snapshot_cannot_be_a_baseline() {
        let mut store = Store::open_in_memory().unwrap();
        let run = store.begin_scan_run("c1", "v", "[]", 0).unwrap();
        let snap = store
            .insert_snapshot(run, "c1", 0, false, "v", "[]")
            .unwrap();
        assert!(matches!(
            store.acknowledge_baseline(snap, "c1", 0, ""),
            Err(StoreError::IncompleteSnapshot(_))
        ));
    }

    #[test]
    fn future_schema_is_rejected_and_file_store_reopens() {
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../tmp/engine-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("store-reopen.sqlite3");
        let _ = std::fs::remove_file(&path);
        {
            let mut store = Store::open(&path).unwrap();
            let run = store.begin_scan_run("c1", "v", "[]", 0).unwrap();
            store
                .insert_snapshot(run, "c1", 0, true, "v", "[]")
                .unwrap();
        }
        {
            let store = Store::open(&path).unwrap();
            let n: i64 = store
                .conn
                .query_row("select count(*) from snapshots", [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 1);
            store.conn.pragma_update(None, "user_version", 99).unwrap();
        }
        assert!(matches!(
            Store::open(&path),
            Err(StoreError::FutureSchema { found: 99, .. })
        ));
        let _ = std::fs::remove_file(&path);
    }
}
