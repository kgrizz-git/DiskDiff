//! Unsigned timestamp/id decode, extension-filter parity, and cutoff semantics.

use std::ffi::{c_void, CString};
use std::fs;
use std::path::{Path, PathBuf};

use diskscan::{
    diskscan_query_entries, diskscan_scan_free, diskscan_scan_start, diskscan_scan_wait, DiskEntry,
    DiskOptions, DiskQueryOptions, DiskStats,
};

#[derive(Clone, Debug)]
struct Row {
    path: Vec<u8>,
    dev: u64,
    ino: u64,
    clone_id: u64,
    birth: u64,
    mtime: u64,
}

extern "C" fn ignore_cb(_: *const DiskEntry, _: usize, _: *mut c_void) -> i32 {
    0
}

#[derive(Default)]
struct Rows(Vec<Row>);

extern "C" fn on_row(entries: *const DiskEntry, n: usize, user: *mut c_void) -> i32 {
    let rows = unsafe { &mut *(user as *mut Rows) };
    for i in 0..n {
        let e = unsafe { &*entries.add(i) };
        let path = if e.path_len == 0 || e.path.is_null() {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(e.path as *const u8, e.path_len as usize) }.to_vec()
        };
        rows.0.push(Row {
            path,
            dev: e.dev,
            ino: e.ino,
            clone_id: e.clone_id,
            birth: e.birth_unix_ns,
            mtime: e.mtime_unix_ns,
        });
    }
    0
}

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tmp/engine-tests")
        .join(format!("query-unsigned-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn query(db: &Path, root: &str, snap: u64, o: DiskQueryOptions) -> (Vec<Row>, u64, i32) {
    let db_c = CString::new(db.to_str().unwrap()).unwrap();
    let root_c = CString::new(root).unwrap();
    let mut opts = o;
    opts.db_path = db_c.as_ptr();
    opts.root = root_c.as_ptr();
    opts.snapshot_id = snap;
    let mut ctx = Rows::default();
    let mut total = 0u64;
    let rc = unsafe {
        diskscan_query_entries(
            &opts,
            Some(on_row),
            &mut ctx as *mut Rows as *mut c_void,
            &mut total,
        )
    };
    (ctx.0, total, rc)
}

fn schema(con: &rusqlite::Connection) {
    con.execute_batch(
        "create table snapshots(id integer primary key, complete integer,
         entries_retained integer not null default 1);
         create table entries(snapshot_id integer, path text, kind text, dev integer,
         ino integer, clone_id integer, nlink integer, size_logical integer,
         size_ondisk integer, birth integer, mtime integer, raw_path blob,
         birth_ns integer, mtime_ns integer,
           folder_logical integer, folder_ondisk integer, folder_partial integer);
         insert into snapshots(id, complete, entries_retained) values(1, 1, 1);",
    )
    .unwrap();
}

struct FileRow<'a> {
    path: &'a str,
    dev: i64,
    ino: i64,
    clone_id: Option<i64>,
    birth: i64,
    mtime: i64,
    birth_ns: Option<i64>,
    mtime_ns: Option<i64>,
}

fn insert_file(con: &rusqlite::Connection, row: FileRow<'_>) {
    con.execute(
        "insert into entries(snapshot_id, path, kind, dev, ino, clone_id, nlink,
         size_logical, size_ondisk, birth, mtime, raw_path, birth_ns, mtime_ns)
         values(1, ?1, 'file', ?2, ?3, ?4, 1, 2048, 4096, ?5, ?6, ?7, ?8, ?9)",
        rusqlite::params![
            row.path,
            row.dev,
            row.ino,
            row.clone_id,
            row.birth,
            row.mtime,
            row.path.as_bytes(),
            row.birth_ns,
            row.mtime_ns
        ],
    )
    .unwrap();
}

#[test]
fn year_2300_ns_and_legacy_seconds_keep_unsigned_filter_sort_callback() {
    let db_dir = scratch("ts");
    let db = db_dir.join("index.sqlite3");
    let con = rusqlite::Connection::open(&db).unwrap();
    schema(&con);
    let year_2300: u64 = 10_413_792_000_000_000_000;
    insert_file(
        &con,
        FileRow {
            path: "/tmp/future.bin",
            dev: 1,
            ino: 2,
            clone_id: Some(0),
            birth: 0,
            mtime: 0,
            birth_ns: Some(year_2300 as i64),
            mtime_ns: Some(year_2300 as i64),
        },
    );
    insert_file(
        &con,
        FileRow {
            path: "/tmp/legacy.bin",
            dev: 1,
            ino: 3,
            clone_id: Some(0),
            birth: 1_700_000_000,
            mtime: 1_700_000_000,
            birth_ns: None,
            mtime_ns: None,
        },
    );
    insert_file(
        &con,
        FileRow {
            path: "/tmp/now.bin",
            dev: 1,
            ino: 4,
            clone_id: Some(0),
            birth: 1_700_000_100,
            mtime: 1_700_000_100,
            birth_ns: Some(1_700_000_100_000_000_000),
            mtime_ns: Some(1_700_000_100_000_000_000),
        },
    );
    insert_file(
        &con,
        FileRow {
            path: "/tmp/overflow.bin",
            dev: 1,
            ino: 5,
            clone_id: Some(0),
            birth: 9_223_372_037,
            mtime: 9_223_372_037,
            birth_ns: None,
            mtime_ns: None,
        },
    );
    drop(con);

    let created = DiskQueryOptions {
        sort_order: 1,
        show_metadata: 1,
        show_likely_junk: 1,
        limit: 10,
        ..DiskQueryOptions::default()
    };
    let (rows, total, rc) = query(&db, "/tmp", 1, created);
    assert_eq!(rc, 0);
    assert_eq!(total, 4);
    assert_eq!(rows[0].path, b"/tmp/future.bin");
    assert_eq!(rows[0].birth, year_2300);
    assert_eq!(rows[0].mtime, year_2300);
    let now = rows.iter().find(|r| r.path == b"/tmp/now.bin").unwrap();
    assert_eq!(now.birth, 1_700_000_100_000_000_000);
    let legacy = rows.iter().find(|r| r.path == b"/tmp/legacy.bin").unwrap();
    assert_eq!(legacy.birth, 1_700_000_000_000_000_000);
    let overflow = rows
        .iter()
        .find(|r| r.path == b"/tmp/overflow.bin")
        .unwrap();
    assert_eq!(overflow.birth, 0);

    let cutoff = DiskQueryOptions {
        created_cutoff_ns: 1_700_000_050_000_000_000,
        show_metadata: 1,
        show_likely_junk: 1,
        ..DiskQueryOptions::default()
    };
    let (kept, total, rc) = query(&db, "/tmp", 1, cutoff);
    assert_eq!(rc, 0);
    assert_eq!(total, 2); // future + now; legacy and overflow drop
    assert!(kept.iter().any(|r| r.path == b"/tmp/future.bin"));
    assert!(kept.iter().any(|r| r.path == b"/tmp/now.bin"));

    let disabled = DiskQueryOptions {
        created_cutoff_ns: -1,
        show_metadata: 1,
        show_likely_junk: 1,
        ..DiskQueryOptions::default()
    };
    assert_eq!(query(&db, "/tmp", 1, disabled).1, 4);
    fs::remove_dir_all(&db_dir).unwrap();
}

#[test]
fn high_bit_dev_ino_clone_round_trip_and_null_clone_is_zero() {
    let db_dir = scratch("ids");
    let db = db_dir.join("index.sqlite3");
    let con = rusqlite::Connection::open(&db).unwrap();
    schema(&con);
    insert_file(
        &con,
        FileRow {
            path: "/tmp/high.bin",
            dev: -1,
            ino: -2,
            clone_id: Some(-3),
            birth: 1_700_000_000,
            mtime: 1_700_000_000,
            birth_ns: Some(1_700_000_000_000_000_000),
            mtime_ns: Some(1_700_000_000_000_000_000),
        },
    );
    insert_file(
        &con,
        FileRow {
            path: "/tmp/noclone.bin",
            dev: 7,
            ino: 8,
            clone_id: None,
            birth: 1_700_000_000,
            mtime: 1_700_000_000,
            birth_ns: Some(1_700_000_000_000_000_000),
            mtime_ns: Some(1_700_000_000_000_000_000),
        },
    );
    drop(con);
    let o = DiskQueryOptions {
        show_metadata: 1,
        show_likely_junk: 1,
        limit: 10,
        ..DiskQueryOptions::default()
    };
    let (rows, total, rc) = query(&db, "/tmp", 1, o);
    assert_eq!(rc, 0);
    assert_eq!(total, 2);
    let high = rows.iter().find(|r| r.path == b"/tmp/high.bin").unwrap();
    assert_eq!(high.dev, u64::MAX);
    assert_eq!(high.ino, u64::MAX - 1);
    assert_eq!(high.clone_id, u64::MAX - 2);
    let none = rows.iter().find(|r| r.path == b"/tmp/noclone.bin").unwrap();
    assert_eq!(none.clone_id, 0);
    fs::remove_dir_all(&db_dir).unwrap();
}

#[test]
fn extension_filter_matches_live_empty_dot_and_txt() {
    let dir = scratch("ext");
    fs::write(dir.join("keep.txt"), b"txt").unwrap();
    fs::write(dir.join("README"), b"plain").unwrap();
    let db_dir = scratch("ext-db");
    let db = db_dir.join("index.sqlite3");
    let root = CString::new(dir.to_str().unwrap()).unwrap();
    let db_c = CString::new(db.to_str().unwrap()).unwrap();
    let container = CString::new("ext").unwrap();
    let o = DiskOptions {
        root: root.as_ptr(),
        threads: 2,
        prune_mounts: 1,
        db_path: db_c.as_ptr(),
        container_id: container.as_ptr(),
        floor_bytes: 1,
        full_keep: 2,
        tail_cap: 3,
    };
    let mut handle = std::ptr::null_mut();
    assert_eq!(
        unsafe { diskscan_scan_start(&o, Some(ignore_cb), std::ptr::null_mut(), &mut handle) },
        0
    );
    let mut stats = DiskStats::default();
    assert_eq!(unsafe { diskscan_scan_wait(handle, &mut stats) }, 0);
    unsafe { diskscan_scan_free(handle) };
    assert_eq!(stats.persisted, 1);
    let root_s = dir.to_str().unwrap();
    let files = DiskQueryOptions {
        kind_filter: 1,
        show_metadata: 1,
        show_likely_junk: 1,
        ..DiskQueryOptions::default()
    };
    let unrestricted = query(&db, root_s, stats.snapshot_id, files);
    assert_eq!(unrestricted.2, 0);
    assert_eq!(unrestricted.1, 2);

    let empty = CString::new("").unwrap();
    let empty_opts = DiskQueryOptions {
        extension: empty.as_ptr(),
        ..files
    };
    assert_eq!(query(&db, root_s, stats.snapshot_id, empty_opts).1, 2);

    let dot = CString::new(".").unwrap();
    let dot_opts = DiskQueryOptions {
        extension: dot.as_ptr(),
        ..files
    };
    let dotted = query(&db, root_s, stats.snapshot_id, dot_opts);
    assert_eq!(dotted.1, 1);
    assert!(dotted.0[0].path.ends_with(b"README"));

    let spaced = CString::new(" . ").unwrap();
    let spaced_opts = DiskQueryOptions {
        extension: spaced.as_ptr(),
        ..files
    };
    assert_eq!(query(&db, root_s, stats.snapshot_id, spaced_opts).1, 1);

    let txt = CString::new("txt").unwrap();
    let txt_opts = DiskQueryOptions {
        extension: txt.as_ptr(),
        ..files
    };
    let txt_rows = query(&db, root_s, stats.snapshot_id, txt_opts);
    assert_eq!(txt_rows.1, 1);
    assert!(txt_rows.0[0].path.ends_with(b"keep.txt"));
    fs::remove_dir_all(&dir).unwrap();
    fs::remove_dir_all(&db_dir).unwrap();
}

#[test]
fn present_day_scan_rows_keep_nonzero_timestamps() {
    let dir = scratch("now");
    fs::write(dir.join("a.bin"), b"abc").unwrap();
    let db_dir = scratch("now-db");
    let db = db_dir.join("index.sqlite3");
    let root = CString::new(dir.to_str().unwrap()).unwrap();
    let db_c = CString::new(db.to_str().unwrap()).unwrap();
    let container = CString::new("now").unwrap();
    let o = DiskOptions {
        root: root.as_ptr(),
        threads: 2,
        prune_mounts: 1,
        db_path: db_c.as_ptr(),
        container_id: container.as_ptr(),
        floor_bytes: 1,
        full_keep: 2,
        tail_cap: 3,
    };
    let mut handle = std::ptr::null_mut();
    assert_eq!(
        unsafe { diskscan_scan_start(&o, Some(ignore_cb), std::ptr::null_mut(), &mut handle) },
        0
    );
    let mut stats = DiskStats::default();
    assert_eq!(unsafe { diskscan_scan_wait(handle, &mut stats) }, 0);
    unsafe { diskscan_scan_free(handle) };
    let files = DiskQueryOptions {
        kind_filter: 1,
        show_metadata: 1,
        show_likely_junk: 1,
        ..DiskQueryOptions::default()
    };
    let (rows, total, rc) = query(&db, dir.to_str().unwrap(), stats.snapshot_id, files);
    assert_eq!(rc, 0);
    assert_eq!(total, 1);
    assert!(rows[0].birth > 0 || rows[0].mtime > 0);
    fs::remove_dir_all(&dir).unwrap();
    fs::remove_dir_all(&db_dir).unwrap();
}
