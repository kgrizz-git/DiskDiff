//! Persisted-entry filtered query (FR-025..FR-031 over the full saved
//! scan). Used by the app after a complete snapshot is sealed.

use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::path::Path;

use rusqlite::{Connection, OpenFlags, OptionalExtension};

use crate::abi_types::{DiskBatchCb, DiskEntry, DiskQueryOptions};
use crate::entry::{Entry, Kind};
use crate::rules;
use crate::util::home_dir;

enum QueryError {
    BadArg,
    NonUtf8,
    Sqlite,
}

impl From<rusqlite::Error> for QueryError {
    fn from(_: rusqlite::Error) -> Self {
        QueryError::Sqlite
    }
}

struct Ranked {
    key: i64,
    path: Vec<u8>,
    entry: Entry,
}

impl PartialEq for Ranked {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key && self.path == other.path
    }
}

impl Eq for Ranked {}

impl Ord for Ranked {
    fn cmp(&self, other: &Self) -> Ordering {
        self.key
            .cmp(&other.key)
            .then_with(|| other.path.cmp(&self.path))
    }
}

impl PartialOrd for Ranked {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn c_text(p: *const c_char) -> Result<String, QueryError> {
    if p.is_null() {
        return Ok(String::new());
    }
    let s = unsafe { CStr::from_ptr(p) }
        .to_str()
        .map_err(|_| QueryError::NonUtf8)?;
    Ok(s.to_string())
}

fn relative<'a>(path: &'a [u8], root: &[u8]) -> &'a [u8] {
    let base = root.strip_suffix(b"/").unwrap_or(root);
    if base.is_empty()
        || !path.starts_with(base)
        || (path.len() > base.len() && path[base.len()] != b'/')
    {
        return path;
    }
    let mut rel = &path[base.len()..];
    if rel.first() == Some(&b'/') {
        rel = &rel[1..];
    }
    if rel.is_empty() {
        path
    } else {
        rel
    }
}

fn display(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => bytes.iter().map(|b| format!("{b:02x}")).collect(),
    }
}

fn last_component(raw: &[u8]) -> &[u8] {
    let trimmed = raw.strip_suffix(b"/").unwrap_or(raw);
    match trimmed.iter().rposition(|b| *b == b'/') {
        Some(i) => &trimmed[i + 1..],
        None => trimmed,
    }
}

fn extension(name: &str) -> String {
    if name == "." || name == ".." {
        return String::new();
    }
    match name.rsplit_once('.') {
        Some((prefix, ext)) if !prefix.is_empty() && !ext.is_empty() => ext.to_lowercase(),
        _ => String::new(),
    }
}

fn hex_bytes(text: &str) -> Option<Vec<u8>> {
    if !text.is_ascii() || !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

/// Decode the writer's stored path encoding for pre-v4 rows. Valid UTF-8
/// components (including escaped U+200B) round-trip; an invalid component's
/// lossy marker cannot be inverted, so such legacy rows are skipped rather
/// than returning a wrong path.
fn decode_encoded_path(encoded: &str) -> Option<Vec<u8>> {
    let mut out = String::with_capacity(encoded.len());
    let mut chars = encoded.chars();
    while let Some(ch) = chars.next() {
        if ch == '\u{200B}' {
            if chars.next() == Some('\u{200B}') {
                out.push('\u{200B}');
                continue;
            }
            return None;
        }
        out.push(ch);
    }
    Some(out.into_bytes())
}

fn is_or_under(path: &[u8], prefix: &[u8]) -> bool {
    path == prefix
        || (path.len() > prefix.len() && path.starts_with(prefix) && path[prefix.len()] == b'/')
}

fn kind_of(text: &str) -> Kind {
    match text {
        "dir" => Kind::Dir,
        "symlink" => Kind::Symlink,
        "other" => Kind::Other,
        _ => Kind::File,
    }
}

struct ParsedRow {
    path: Vec<u8>,
    entry: Entry,
    birth_ns: i64,
    mtime_ns: i64,
}

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Option<ParsedRow>> {
    let raw: Option<Vec<u8>> = r.get(0)?;
    let encoded: String = r.get(1)?;
    let kind_text: String = r.get(2)?;
    let dev: i64 = r.get(3)?;
    let ino: i64 = r.get(4)?;
    let clone_id: Option<i64> = r.get(5)?;
    let nlink: i64 = r.get(6)?;
    let logical: i64 = r.get(7)?;
    let ondisk: i64 = r.get(8)?;
    let birth: i64 = r.get(9)?;
    let mtime: i64 = r.get(10)?;
    let birth_ns: Option<i64> = r.get(11)?;
    let mtime_ns: Option<i64> = r.get(12)?;
    let path = match raw.filter(|p| !p.is_empty()) {
        Some(raw_path) => raw_path,
        None => match decode_encoded_path(&encoded) {
            Some(path) => path,
            None => return Ok(None),
        },
    };
    let birth_ns = birth_ns
        .filter(|ns| *ns != 0)
        .unwrap_or(birth.max(0) * 1_000_000_000);
    let mtime_ns = mtime_ns
        .filter(|ns| *ns != 0)
        .unwrap_or(mtime.max(0) * 1_000_000_000);
    let entry = Entry {
        path: path.clone(),
        dev: dev.max(0) as u64,
        ino: ino.max(0) as u64,
        clone_id: clone_id.unwrap_or(0).max(0) as u64,
        kind: kind_of(&kind_text),
        nlink: nlink.max(0) as u64,
        size_logical: logical.max(0) as u64,
        size_ondisk: ondisk.max(0) as u64,
        birth_ns: birth_ns.max(0) as u64,
        mtime_ns: mtime_ns.max(0) as u64,
        ctime_ns: 0,
        dataless: false,
        sparse: false,
        mount_point: false,
    };
    Ok(Some(ParsedRow {
        path,
        entry,
        birth_ns,
        mtime_ns,
    }))
}

fn run_query(opts: &DiskQueryOptions) -> Result<(Vec<Entry>, u64), QueryError> {
    let db_path = c_text(opts.db_path)?;
    let root = c_text(opts.root)?;
    let extension_filter = c_text(opts.extension)?;
    let name_filter = c_text(opts.name)?;
    let exclude_text = c_text(opts.exclude_hex)?;
    if db_path.is_empty() || root.is_empty() || opts.snapshot_id == 0 {
        return Err(QueryError::BadArg);
    }
    let mut excluded = Vec::new();
    for part in exclude_text.split('\n').filter(|s| !s.is_empty()) {
        let bytes = hex_bytes(part).ok_or(QueryError::BadArg)?;
        excluded.push(bytes);
    }
    let conn = Connection::open_with_flags(Path::new(&db_path), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let _ = conn.busy_timeout(std::time::Duration::from_secs(2));
    // Only complete snapshots are queryable; partial snapshots are never surfaced.
    let complete: Option<i64> = conn
        .query_row(
            "select complete from snapshots where id=?1",
            [opts.snapshot_id as i64],
            |r| r.get(0),
        )
        .optional()?;
    if complete != Some(1) {
        return Err(QueryError::BadArg);
    }
    let mut stmt = conn.prepare(
        "select raw_path, path, kind, dev, ino, clone_id,
                nlink, size_logical, size_ondisk, birth, mtime, birth_ns, mtime_ns
         from entries where snapshot_id=?1",
    )?;
    let mut rows = stmt.query([opts.snapshot_id as i64])?;
    let limit = if opts.limit == 0 {
        20_000
    } else {
        opts.limit as usize
    };
    let wanted_ext = extension_filter
        .trim_matches(|c: char| c == ' ' || c == '.')
        .to_lowercase();
    let wanted_name = name_filter.to_lowercase();
    let root_bytes = root.as_bytes();
    let home = home_dir().as_bytes();
    let mut total = 0u64;
    let mut heap: BinaryHeap<Reverse<Ranked>> = BinaryHeap::new();
    while let Some(r) = rows.next()? {
        let Some(ParsedRow {
            path,
            entry,
            birth_ns,
            mtime_ns,
        }) = row(r)?
        else {
            continue;
        };
        if rules::is_other_users_path(&path, home) {
            continue;
        }
        if excluded.iter().any(|p| is_or_under(&path, p)) {
            continue;
        }
        let created = if birth_ns > 0 { birth_ns } else { mtime_ns };
        let is_dir = entry.kind == Kind::Dir;
        if (opts.kind_filter == 1 && is_dir) || (opts.kind_filter == 2 && !is_dir) {
            continue;
        }
        if opts.created_cutoff_ns != 0 && created < opts.created_cutoff_ns {
            continue;
        }
        if opts.modified_cutoff_ns != 0 && mtime_ns < opts.modified_cutoff_ns {
            continue;
        }
        let size_value = if opts.size_basis == 1 {
            entry.size_logical
        } else {
            entry.size_ondisk
        };
        if opts.size_floor != 0 && size_value <= opts.size_floor {
            continue;
        }
        let rel = relative(&path, root_bytes);
        if opts.max_depth > 0 {
            let depth = rel.split(|b| *b == b'/').filter(|s| !s.is_empty()).count();
            if depth > opts.max_depth as usize {
                continue;
            }
        }
        let rel_text = String::from_utf8_lossy(rel);
        match rules::junk_class(&rel_text, entry.kind) {
            rules::JunkClass::Metadata if opts.show_metadata == 0 => continue,
            rules::JunkClass::LikelyJunk if opts.show_likely_junk == 0 => continue,
            _ => {}
        }
        let name = display(last_component(&path));
        if !wanted_ext.is_empty() && extension(&name) != wanted_ext {
            continue;
        }
        if !wanted_name.is_empty() && !name.to_lowercase().contains(&wanted_name) {
            continue;
        }
        total += 1;
        let key = match opts.sort_order {
            1 => created,
            2 => mtime_ns,
            _ => size_value as i64,
        };
        if heap.len() >= limit {
            let Some(Reverse(worst)) = heap.peek() else {
                continue;
            };
            let better =
                key > worst.key || (key == worst.key && path.as_slice() < worst.path.as_slice());
            if !better {
                continue;
            }
            heap.pop();
        }
        heap.push(Reverse(Ranked { key, path, entry }));
    }
    let mut best: Vec<Ranked> = heap.into_iter().map(|Reverse(r)| r).collect();
    best.sort_by(|a, b| b.cmp(a));
    let entries = best.into_iter().map(|r| r.entry).collect();
    Ok((entries, total))
}

/// Filtered, sorted query over a sealed snapshot's stored entries.
///
/// # Safety
/// `opts` must be valid; string fields in `opts` must be valid C strings;
/// `out_total` must be writable. `cb` must accept entries valid only during
/// the call.
#[no_mangle]
pub unsafe extern "C" fn diskscan_query_entries(
    opts: *const DiskQueryOptions,
    cb: Option<DiskBatchCb>,
    user: *mut c_void,
    out_total: *mut u64,
) -> c_int {
    if opts.is_null() || cb.is_none() || out_total.is_null() {
        return -1;
    }
    let o = &*opts;
    match run_query(o) {
        Ok((entries, total)) => {
            *out_total = total;
            // DiskEntry.path is a NUL-terminated C string while path_len
            // excludes the terminator; keep owned buffers alive for the call.
            let c_paths: Vec<Vec<u8>> = entries
                .iter()
                .map(|e| {
                    let mut p = e.path.clone();
                    p.push(0);
                    p
                })
                .collect();
            let rows: Vec<DiskEntry> = entries
                .iter()
                .zip(c_paths.iter())
                .map(|(e, p)| DiskEntry {
                    path: p.as_ptr() as *const c_char,
                    path_len: e.path.len() as u32,
                    kind: e.kind as u8,
                    dev: e.dev,
                    ino: e.ino,
                    clone_id: e.clone_id,
                    nlink: e.nlink,
                    size_logical: e.size_logical,
                    size_ondisk: e.size_ondisk,
                    birth_unix_ns: e.birth_ns,
                    mtime_unix_ns: e.mtime_ns,
                })
                .collect();
            if !rows.is_empty() {
                if let Some(cb) = cb {
                    if cb(rows.as_ptr(), rows.len(), user) != 0 {
                        return -1;
                    }
                }
            }
            0
        }
        Err(QueryError::BadArg) => -1,
        Err(QueryError::NonUtf8) => -2,
        Err(QueryError::Sqlite) => -3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_encoded_paths_decode_losslessly_or_skip() {
        assert_eq!(
            decode_encoded_path("a\u{200B}\u{200B}b.txt"),
            Some(b"a\xe2\x80\x8bb.txt".to_vec())
        );
        assert_eq!(
            decode_encoded_path("plain.txt"),
            Some(b"plain.txt".to_vec())
        );
        assert_eq!(
            decode_encoded_path("bad\u{FFFD}\u{200B}[0123456789abcdef]"),
            None
        );
    }

    #[test]
    fn hex_bytes_rejects_invalid_and_non_ascii_inputs() {
        assert_eq!(hex_bytes("6162"), Some(b"ab".to_vec()));
        assert_eq!(hex_bytes("a\u{e9}a"), None);
        assert_eq!(hex_bytes("6"), None);
        assert_eq!(hex_bytes("zz"), None);
    }

    #[test]
    fn relative_requires_a_path_boundary() {
        assert_eq!(relative(b"/a/b", b"/a"), b"b");
        assert_eq!(relative(b"/ab/c", b"/a"), b"/ab/c");
        assert_eq!(relative(b"/a", b"/a"), b"/a");
    }
}
