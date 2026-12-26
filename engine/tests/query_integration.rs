//! Persisted-entry query ABI integration tests.

use std::ffi::{c_void, CString};
use std::fs;
use std::path::PathBuf;

use diskscan::{
    diskscan_query_entries, diskscan_scan_free, diskscan_scan_start, diskscan_scan_wait, DiskEntry,
    DiskOptions, DiskQueryOptions, DiskStats,
};

#[derive(Clone, Debug)]
struct Row {
    path: Vec<u8>,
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
            let len = e.path_len as usize;
            let terminator = unsafe { *((e.path as *const u8).add(len)) };
            assert_eq!(terminator, 0, "DiskEntry.path must be NUL-terminated");
            unsafe { std::slice::from_raw_parts(e.path as *const u8, len) }.to_vec()
        };
        rows.0.push(Row { path });
    }
    0
}

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tmp/engine-tests")
        .join(format!("{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn snapshot(dir: &std::path::Path) -> (PathBuf, u64, String) {
    // One store per test: tests in this file run in parallel.
    let name = dir.file_name().unwrap().to_str().unwrap();
    let db_dir = scratch(&format!("{name}-db"));
    let db = db_dir.join("index.sqlite3");
    let root = CString::new(dir.to_str().unwrap()).unwrap();
    let db_c = CString::new(db.to_str().unwrap()).unwrap();
    let container = CString::new("c1").unwrap();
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
    (db, stats.snapshot_id, dir.to_str().unwrap().to_string())
}

fn query(db: &std::path::Path, root: &str, snap: u64, o: DiskQueryOptions) -> (Vec<Row>, u64, i32) {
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

fn names(rows: &[Row]) -> Vec<String> {
    rows.iter()
        .map(|r| String::from_utf8_lossy(&r.path).into_owned())
        .collect()
}

#[test]
fn legacy_rows_decode_encoded_paths_and_skip_unrecoverable() {
    let db_dir = scratch("query-legacy-db");
    let db = db_dir.join("index.sqlite3");
    let con = rusqlite::Connection::open(&db).unwrap();
    con.execute_batch(
        "create table snapshots(id integer primary key, complete integer,
         entries_retained integer not null default 1);
         create table entries(snapshot_id integer, path text, kind text, dev integer,
         ino integer, clone_id integer, nlink integer, size_logical integer,
         size_ondisk integer, birth integer, mtime integer, raw_path blob,
         birth_ns integer, mtime_ns integer,
           folder_logical integer, folder_ondisk integer, folder_partial integer);
         insert into snapshots(id, complete, entries_retained)
           values(1, 1, 1), (2, 1, 1), (3, 0, 1), (4, 1, 0);",
    )
    .unwrap();
    con.execute(
        "insert into entries values(1, '/tmp/a\u{200B}\u{200B}b', 'file', 1, 2, 0, 1,
         2048, 4096, 0, 1700000000, null, null, null, null, null, null)",
        [],
    )
    .unwrap();
    con.execute(
        "insert into entries values(1, '/tmp/bad\u{FFFD}\u{200B}[0123456789abcdef]',
         'file', 1, 3, 0, 1, 2048, 4096, 0, 1700000000, null, null, null, null, null, null)",
        [],
    )
    .unwrap();
    con.execute(
        "insert into entries values(2, '/Users/definitely-other-user-xyz/file', 'file',
         1, 4, 0, 1, 2048, 4096, 0, 1700000000, null, null, null, null, null, null)",
        [],
    )
    .unwrap();
    let (rows, total, rc) = query(&db, "/tmp", 1, DiskQueryOptions::default());
    assert_eq!(rc, 0);
    assert_eq!(total, 1);
    assert_eq!(rows[0].path, "/tmp/a\u{200B}b".as_bytes());
    let (rows, total, rc) = query(&db, "/", 2, DiskQueryOptions::default());
    assert_eq!(rc, 0);
    assert_eq!(total, 0);
    assert!(rows.is_empty());
    // Partial, missing, and rollup-only (entries deleted by retention)
    // snapshots are refused by the query ABI.
    for snapshot_id in [3, 99, 4] {
        let (rows, total, rc) = query(&db, "/tmp", snapshot_id, DiskQueryOptions::default());
        assert_eq!(rc, -1, "snapshot {snapshot_id}");
        assert_eq!(total, 0);
        assert!(rows.is_empty());
    }
    fs::remove_dir_all(&db_dir).unwrap();
}

#[test]
fn query_abi_filters_and_sorts_saved_entries() {
    let dir = scratch("query-root");
    fs::create_dir_all(dir.join("alpha")).unwrap();
    fs::create_dir_all(dir.join("beta/deep")).unwrap();
    fs::write(dir.join("alpha/keep.txt"), vec![0u8; 1024]).unwrap();
    fs::write(dir.join("alpha/skip.log"), vec![0u8; 2048]).unwrap();
    fs::write(dir.join("beta/deep/thing.txt"), vec![0u8; 512]).unwrap();
    fs::write(dir.join(".DS_Store"), vec![0u8; 300]).unwrap();
    let (db, snap, root) = snapshot(&dir);

    // Name substring (case-insensitive), default hides metadata.
    let name = CString::new("THING").unwrap();
    let o = DiskQueryOptions {
        name: name.as_ptr(),
        ..DiskQueryOptions::default()
    };
    let (rows, total, rc) = query(&db, &root, snap, o);
    assert_eq!(rc, 0);
    assert_eq!(total, 1);
    assert_eq!(names(&rows), vec![format!("{root}/beta/deep/thing.txt")]);

    // Metadata hidden by default; shown when requested.
    let all = query(&db, &root, snap, DiskQueryOptions::default());
    assert_eq!(all.2, 0);
    assert!(!names(&all.0).iter().any(|p| p.ends_with(".DS_Store")));
    assert_eq!(all.1, 6); // 3 files + 3 dirs (root/alpha/beta/deep)
    let show = DiskQueryOptions {
        show_metadata: 1,
        ..DiskQueryOptions::default()
    };
    let with_meta = query(&db, &root, snap, show);
    assert!(names(&with_meta.0).iter().any(|p| p.ends_with(".DS_Store")));
    assert_eq!(with_meta.1, 7);

    // Extension filter.
    let ext = CString::new(" txt ").unwrap();
    let show_txt = DiskQueryOptions {
        extension: ext.as_ptr(),
        ..show
    };
    let txt = query(&db, &root, snap, show_txt);
    assert_eq!(txt.1, 2);
    assert!(names(&txt.0).iter().all(|p| p.ends_with(".txt")));

    // Kind and depth limits.
    let folders = DiskQueryOptions {
        kind_filter: 2,
        max_depth: 1,
        limit: 10,
        ..DiskQueryOptions::default()
    };
    let f = query(&db, &root, snap, folders);
    assert_eq!(f.1, 2); // alpha, beta
    assert_eq!(
        names(&f.0),
        vec![format!("{root}/alpha"), format!("{root}/beta")]
    );
    assert!(names(&f.0)
        .iter()
        .all(|p| p.ends_with("/alpha") || p.ends_with("/beta")));

    // Exclusion prefixes omit a moved directory and its descendants.
    let alpha_prefix = format!("{root}/alpha");
    let alpha_hex: String = alpha_prefix.bytes().map(|b| format!("{b:02x}")).collect();
    let exclude = CString::new(alpha_hex).unwrap();
    let excluded = DiskQueryOptions {
        exclude_hex: exclude.as_ptr(),
        limit: 10,
        ..DiskQueryOptions::default()
    };
    let without_alpha = query(&db, &root, snap, excluded);
    assert_eq!(without_alpha.2, 0);
    assert_eq!(without_alpha.1, 3); // beta, beta/deep, beta/deep/thing
    assert!(names(&without_alpha.0)
        .iter()
        .all(|p| !p.contains("/alpha")));

    // Size-ish: only files larger than 600 bytes, sorted descending by size.
    let big = DiskQueryOptions {
        kind_filter: 1,
        size_floor: 600,
        size_basis: 1,
        sort_order: 0,
        limit: 2,
        ..DiskQueryOptions::default()
    };
    let b = query(&db, &root, snap, big);
    assert_eq!(b.1, 2);
    assert_eq!(
        names(&b.0),
        vec![
            format!("{root}/alpha/skip.log"),
            format!("{root}/alpha/keep.txt"),
        ]
    );

    // Date cutoff excludes everything when set in the future.
    let future = DiskQueryOptions {
        modified_cutoff_ns: i64::MAX / 2,
        ..DiskQueryOptions::default()
    };
    assert_eq!(query(&db, &root, snap, future).1, 0);
    let future_created = DiskQueryOptions {
        created_cutoff_ns: i64::MAX / 2,
        ..DiskQueryOptions::default()
    };
    assert_eq!(query(&db, &root, snap, future_created).1, 0);

    // Malformed/non-ASCII exclude input is rejected without panicking.
    let non_ascii = CString::new("a\u{e9}a").unwrap();
    let bad_exclude = DiskQueryOptions {
        exclude_hex: non_ascii.as_ptr(),
        ..DiskQueryOptions::default()
    };
    let (rows, total, rc) = query(&db, &root, snap, bad_exclude);
    assert_eq!(rc, -1);
    assert_eq!(total, 0);
    assert!(rows.is_empty());

    // Bad args and non-UTF8 strings map to the documented codes.
    let mut ctx = Rows::default();
    let mut total = 0u64;
    assert_eq!(
        unsafe {
            diskscan_query_entries(
                std::ptr::null(),
                Some(on_row),
                &mut ctx as *mut Rows as *mut c_void,
                &mut total,
            )
        },
        -1
    );
    let bad = CString::new(vec![0x66u8, 0xff]).unwrap();
    let mut bad_opts = DiskQueryOptions {
        db_path: bad.as_ptr(),
        snapshot_id: snap,
        ..DiskQueryOptions::default()
    };
    let root_c = CString::new(root.as_str()).unwrap();
    bad_opts.root = root_c.as_ptr();
    assert_eq!(
        unsafe {
            diskscan_query_entries(
                &bad_opts,
                Some(on_row),
                &mut ctx as *mut Rows as *mut c_void,
                &mut total,
            )
        },
        -2
    );
    fs::remove_dir_all(&dir).unwrap();
    fs::remove_dir_all(db.parent().unwrap()).unwrap();
}

#[test]
fn saved_entries_sort_by_every_column_in_both_directions() {
    let dir = scratch("query-sort");
    fs::create_dir_all(dir.join("m")).unwrap();
    fs::write(dir.join("m/Beta"), vec![1u8; 9000]).unwrap();
    fs::write(dir.join("alpha"), vec![1u8; 100]).unwrap();
    fs::write(dir.join("Gamma"), vec![1u8; 30_000]).unwrap();
    // Largest logically, smallest on disk.
    let sparse = fs::File::create(dir.join("sparse")).unwrap();
    sparse.set_len(1 << 20).unwrap();
    // Oldest first; APFS moves the creation date back with the modified one.
    for (days, name) in [(4, "m/Beta"), (3, "sparse"), (2, "alpha"), (1, "Gamma")] {
        let age = std::time::Duration::from_secs(days * 86_400);
        let file = fs::File::options()
            .write(true)
            .open(dir.join(name))
            .unwrap();
        file.set_modified(std::time::SystemTime::now() - age)
            .unwrap();
    }
    let (db, snap, root) = snapshot(&dir);
    let sorted = |sort_order, sort_ascending, kind_filter, limit| -> Vec<String> {
        let o = DiskQueryOptions {
            sort_order,
            sort_ascending,
            kind_filter,
            limit,
            ..DiskQueryOptions::default()
        };
        let (rows, _, rc) = query(&db, &root, snap, o);
        assert_eq!(rc, 0);
        names(&rows)
            .iter()
            .map(|p| p.rsplit('/').next().unwrap().to_string())
            .collect()
    };
    // Byte order for paths: "/Gamma" < "/alpha" < "/m/Beta" < "/sparse".
    let ascending = [
        (1, ["Beta", "sparse", "alpha", "Gamma"]),
        (2, ["Beta", "sparse", "alpha", "Gamma"]),
        (3, ["sparse", "alpha", "Beta", "Gamma"]),
        (4, ["alpha", "Beta", "Gamma", "sparse"]),
        (5, ["alpha", "Beta", "Gamma", "sparse"]),
        (6, ["Gamma", "alpha", "Beta", "sparse"]),
    ];
    for (code, expected) in ascending {
        assert_eq!(sorted(code, 1, 1, 0), expected, "sort {code} ascending");
        // The limit keeps the best rows for the requested direction.
        assert_eq!(sorted(code, 1, 1, 1), expected[..1]);
        let mut reversed = expected;
        reversed.reverse();
        assert_eq!(sorted(code, 0, 1, 0), reversed, "sort {code} descending");
        assert_eq!(sorted(code, 0, 1, 1), reversed[..1]);
    }
    assert_eq!(sorted(0, 0, 1, 0), sorted(3, 0, 1, 0));
    assert_eq!(sorted(7, 0, 0, 1), ["m"], "folders rank above files");
    fs::remove_dir_all(&dir).unwrap();
}
