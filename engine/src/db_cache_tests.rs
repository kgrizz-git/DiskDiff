//! Clone-aware seal totals, retention flags and migration coverage.

use std::path::PathBuf;

use super::*;
use crate::entry::{Entry, Kind};
use crate::folder_totals::FolderTotal;

fn clone_entry(path: &str, ino: u64, clone_id: u64, size: u64) -> Entry {
    Entry {
        path: path.as_bytes().to_vec(),
        dev: 1,
        ino,
        clone_id,
        kind: Kind::File,
        nlink: 1,
        size_logical: size,
        size_ondisk: size,
        birth_ns: 1_700_000_000_000_000_000,
        mtime_ns: 1_700_000_100_000_000_000,
        ctime_ns: 1_700_000_100_000_000_000,
        dataless: false,
        sparse: false,
        mount_point: false,
    }
}

fn setup_sealed(name: &str, entries: &[Entry]) -> (Store, SealSummary) {
    let _ = name;
    let mut store = Store::open_in_memory().unwrap();
    let run = store.begin_scan_run("c1", "v", "[]", 1).unwrap();
    let snap = store
        .insert_snapshot(run, "c1", 1, true, "v", "[]")
        .unwrap();
    let mut w = store.start_snapshot_writer(snap, "c1", 10 << 20);
    w.push_batch(entries).unwrap();
    let sealed = w.seal().unwrap();
    (store, sealed)
}

#[test]
fn seal_total_dedupes_clone_groups() {
    let size = 20 << 20;
    let (_store, sealed) = setup_sealed(
        "clones",
        &[
            clone_entry("/a/one", 1, 77, size),
            clone_entry("/a/two", 2, 77, size),
        ],
    );
    assert_eq!(sealed.entry_rows, 2);
    assert_eq!(sealed.total_ondisk, size as i64);
}

#[test]
fn folder_cache_stores_pushed_totals() {
    let mut store = Store::open_in_memory().unwrap();
    let run = store
        .begin_scan_run("c1", "diskscan 0.1", "[]", 100)
        .unwrap();
    let snap = store
        .insert_snapshot(run, "c1", 100, true, "diskscan 0.1", "[]")
        .unwrap();
    let entry = |path: &str, kind, size| Entry {
        kind,
        ..clone_entry(path, 2, 0, size)
    };
    let mut w = store.start_snapshot_writer(snap, "c1", 10 << 20);
    w.push_batch(&[
        entry("/a/big.bin", Kind::File, 20 << 20),
        entry("/root.bin", Kind::File, 5 << 20),
    ])
    .unwrap();
    w.push_folders(&[FolderTotal {
        entry: entry("/a", Kind::Dir, 20 << 20),
        partial: true,
        shared: true,
    }])
    .unwrap();
    w.set_root_total(FolderTotal {
        entry: entry("/", Kind::Dir, 25 << 20),
        partial: false,
        shared: true,
    });
    let sealed = w.seal().unwrap();
    // Folder totals never leak into the snapshot's own byte sums.
    assert_eq!(sealed.total_logical, 25 << 20);
    assert_eq!(sealed.total_ondisk, 25 << 20);
    let (payload, engine_version, excludes, computed_at, schema_version): (String, String, String, i64, String) = store
        .conn
        .query_row(
            "select payload_json, engine_version, excludes_json, computed_at, schema_version from rollup_cache
                 where baseline_snapshot_id=?1 and current_snapshot_id=?1",
            [snap],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    assert_eq!(engine_version, "diskscan 0.1");
    assert_eq!(excludes, "[]");
    assert_eq!(computed_at, 100);
    assert_eq!(schema_version, SCHEMA_VERSION.to_string());
    assert_eq!(
        payload,
        "{\"folders\":[[\"/\",26214400,26214400,0],[\"/a\",20971520,20971520,1]]}"
    );
}

#[test]
fn small_rollups_dedupe_clone_groups() {
    let size = 1 << 20;
    let (store, sealed) = setup_sealed(
        "small-clones",
        &[
            clone_entry("/a/one", 1, 55, size),
            clone_entry("/a/two", 2, 55, size),
        ],
    );
    assert_eq!(sealed.total_ondisk, size as i64);
    let ondisk: i64 = store
        .conn
        .query_row(
            "select sum(total_ondisk) from small_file_rollups",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(ondisk, size as i64);
}

#[test]
fn clone_group_spanning_the_floor_counts_once() {
    let small = 1 << 20;
    let large = 20 << 20;
    let (_store, sealed) = setup_sealed(
        "floor-clones",
        &[
            clone_entry("/a/small", 1, 88, small),
            clone_entry("/b/large", 2, 88, large),
        ],
    );
    assert_eq!(sealed.total_ondisk, small as i64);
}

#[test]
fn v4_schema_migrates_ns_columns() {
    let dir: PathBuf = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tmp/engine-tests")
        .join(format!("v4-migrate-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("index.sqlite3");
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    {
        let con = rusqlite::Connection::open(&path).unwrap();
        con.execute_batch(crate::schema::SCHEMA_V1).unwrap();
        con.execute_batch(crate::schema::SCHEMA_V2).unwrap();
        con.execute_batch(crate::schema::SCHEMA_V3).unwrap();
        con.execute_batch(crate::schema::SCHEMA_V4).unwrap();
        con.pragma_update(None, "user_version", 4).unwrap();
    }
    let mut store = Store::open(&path).unwrap();
    let version: i64 = store
        .conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
    let columns: i64 = store
        .conn
        .query_row(
            "select count(*) from pragma_table_info('entries')
             where name in ('birth_ns', 'mtime_ns')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(columns, 2);
    // The migrated insert path works for a real writer seal.
    let run = store.begin_scan_run("c1", "v", "[]", 1).unwrap();
    let snap = store
        .insert_snapshot(run, "c1", 1, true, "v", "[]")
        .unwrap();
    let mut w = store.start_snapshot_writer(snap, "c1", 10 << 20);
    w.push_batch(&[clone_entry("/big", 1, 0, 20 << 20)])
        .unwrap();
    let sealed = w.seal().unwrap();
    assert_eq!(sealed.entry_rows, 1);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn retention_marks_rollup_only_tail_unretained() {
    let mut store = Store::open_in_memory().unwrap();
    for i in 1..=3 {
        let run = store.begin_scan_run("c1", "v", "[]", i).unwrap();
        let snap = store
            .insert_snapshot(run, "c1", i, true, "v", "[]")
            .unwrap();
        let mut w = store.start_snapshot_writer(snap, "c1", 10 << 20);
        w.push_batch(&[clone_entry("/f", 1, 0, 20 << 20)]).unwrap();
        w.seal().unwrap();
    }
    let out = store.apply_retention(1, 1).unwrap();
    assert_eq!((out.kept_full, out.kept_tail, out.removed), (1, 1, 1));
    let flags: Vec<i64> = store
        .conn
        .prepare("select entries_retained from snapshots order by taken_at desc, id desc")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(flags, vec![1, 0]);
    let removed_snap: i64 = store
        .conn
        .query_row("select count(*) from snapshots where id=1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(removed_snap, 0);
}

#[test]
fn v5_schema_marks_rollup_only_snapshots() {
    let dir: PathBuf = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tmp/engine-tests")
        .join(format!("v5-migrate-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("index.sqlite3");
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    {
        let con = rusqlite::Connection::open(&path).unwrap();
        for schema in [
            crate::schema::SCHEMA_V1,
            crate::schema::SCHEMA_V2,
            crate::schema::SCHEMA_V3,
            crate::schema::SCHEMA_V4,
            crate::schema::SCHEMA_V5,
        ] {
            con.execute_batch(schema).unwrap();
        }
        con.pragma_update(None, "user_version", 5).unwrap();
        con.execute_batch(
            "insert into snapshots(id, complete, entry_count) values
               (1, 1, 3), (2, 1, 0), (3, 1, 2);
             insert into entries(snapshot_id, path) values (3, '/kept');",
        )
        .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let version: i64 = store
        .conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
    let flags: Vec<(i64, i64)> = store
        .conn
        .prepare("select id, entries_retained from snapshots order by id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    // Old tail snapshot with deleted entries is marked non-retained;
    // legacy empty and entry-bearing snapshots stay queryable.
    assert_eq!(flags, vec![(1, 0), (2, 1), (3, 1)]);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn v2_schema_migrates_clone_id_column() {
    let dir: PathBuf = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tmp/engine-tests")
        .join(format!("v2-migrate-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("index.sqlite3");
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    {
        let con = rusqlite::Connection::open(&path).unwrap();
        con.execute_batch(crate::schema::SCHEMA_V1).unwrap();
        con.execute_batch(crate::schema::SCHEMA_V2).unwrap();
        con.pragma_update(None, "user_version", 2).unwrap();
    }
    let store = Store::open(&path).unwrap();
    let version: i64 = store
        .conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
    let columns: i64 = store
        .conn
        .query_row(
            "select count(*) from pragma_table_info('entries')
             where name in ('clone_id', 'raw_path', 'birth_ns', 'mtime_ns',
                            'folder_logical', 'folder_ondisk', 'folder_partial')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(columns, 7);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}
