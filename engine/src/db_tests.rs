//! Tests for the persistence layer (kept out of `db.rs` for the file-size policy).

use super::*;
use crate::entry::{Entry, Kind};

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
        dataless: false,
        sparse: false,
        mount_point: false,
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
fn top_level_parent_invariant() {
    let (mut store, snap) = setup("c1", 1);
    let mut w = store.start_snapshot_writer(snap, "c1", 10 << 20);
    w.push_batch(&[entry("/a", Kind::File, 20 << 20)]).unwrap();
    w.seal().unwrap();
    let (path, parent, name): (String, String, String) = store
        .conn
        .query_row("select path, parent_path, name from entries", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .unwrap();
    assert_eq!(
        (path.as_str(), parent.as_str(), name.as_str()),
        ("/a", "/", "a")
    );
    // The documented special case, not "//a".
    assert_eq!(format!("/{name}"), "/a");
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
fn non_utf8_paths_stay_distinct_and_logged() {
    let (mut store, snap) = setup("c1", 1);
    let mut a = entry("/x", Kind::File, 20 << 20);
    a.path = b"/bad\xff/file.png".to_vec();
    let mut b = entry("/x", Kind::File, 20 << 20);
    b.path = b"/bad\xfe/file.png".to_vec();
    let mut deep = entry("/x", Kind::File, 20 << 20);
    deep.path = b"/bad\xff/sub/file.png".to_vec();
    let mut w = store.start_snapshot_writer(snap, "c1", 10 << 20);
    w.push_batch(&[a, b, deep]).unwrap();
    let sealed = w.seal().unwrap();
    assert_eq!(sealed.non_utf8_paths, 3);
    assert_eq!(sealed.entry_rows, 3); // no lossy collision
                                      // Distinct invalid parents must not collapse, and the mime bucket
                                      // comes from the real file name, not from the hash marker.
    let parents: Vec<(String, String)> = store
        .conn
        .prepare("select parent_path, mime_bucket from entries order by parent_path")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(parents.len(), 3);
    assert_ne!(parents[0].0, parents[1].0);
    assert!(parents.iter().all(|(_, m)| m == "image"), "{parents:?}");
    // path == parent_path + "/" + name at any depth, so ancestor walks hold.
    let bad: i64 = store
        .conn
        .query_row(
            "select count(*) from entries where parent_path != '' and path != parent_path || '/' || name",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(bad, 0);
    let issues: i64 = store
        .conn
        .query_row(
            "select count(*) from scan_issues where kind='non_utf8_path'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(issues, 3);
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
        entry("/root.bin", Kind::File, 5 << 20),
    ])
    .unwrap();
    w.seal().unwrap();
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
    assert_eq!(schema_version, "6");
    // "/a" includes "/a/b"; "/" includes everything exactly once (the root
    // file must not be double counted).
    assert!(payload.contains("[\"/a\",52428800]"), "payload: {payload}");
    assert!(payload.contains("[\"/\",57671680]"), "payload: {payload}");
}

#[test]
fn missing_birthtime_uses_mtime_bucket() {
    let (mut store, snap) = setup("c1", 100);
    let mut e = entry("/a/old.bin", Kind::File, 1 << 20);
    e.birth_ns = 0;
    e.mtime_ns = 1_735_689_600_000_000_000; // 2025-01
    let mut big = entry("/a/big.bin", Kind::File, 20 << 20);
    big.birth_ns = 0;
    big.mtime_ns = 1_735_689_600_000_000_000;
    let mut w = store.start_snapshot_writer(snap, "c1", 10 << 20);
    w.push_batch(&[e, big]).unwrap();
    w.seal().unwrap();
    let approx: i64 = store
        .conn
        .query_row(
            "select birth_approx from entries where path='/a/big.bin'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(approx, 1);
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
    store.acknowledge_baseline(oldest_c1, 0, "keep").unwrap();
    // Rows attached to a snapshot that will be removed must be cleaned up.
    let doomed_run: i64 = store
        .conn
        .query_row(
            "select run_id from snapshots where id=?1",
            [snaps[6].1],
            |r| r.get(0),
        )
        .unwrap();
    store
        .conn
        .execute(
            "insert into moves values(?1,?1,'/x','/y',1,2,3,4,1.0,'v','1')",
            [snaps[6].1],
        )
        .unwrap();
    store
        .conn
        .execute(
            "insert into scan_issues values(?1,'/p','k','d',0)",
            [doomed_run],
        )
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
    // Tail snapshots record that their individual entry rows were removed;
    // full/baseline snapshots stay queryable.
    let no_entries: i64 = store
        .conn
        .query_row(
            "select count(*) from snapshots where entries_retained=0",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let retained: i64 = store
        .conn
        .query_row(
            "select count(*) from snapshots where entries_retained=1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(no_entries, 6);
    assert_eq!(retained, 5);
    let runs: i64 = store
        .conn
        .query_row("select count(*) from scan_runs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(runs, 11);
    let moves: i64 = store
        .conn
        .query_row("select count(*) from moves", [], |r| r.get(0))
        .unwrap();
    assert_eq!(moves, 0);
    let issues: i64 = store
        .conn
        .query_row("select count(*) from scan_issues", [], |r| r.get(0))
        .unwrap();
    assert_eq!(issues, 0);
}

#[test]
fn incomplete_snapshot_cannot_be_a_baseline() {
    let mut store = Store::open_in_memory().unwrap();
    let run = store.begin_scan_run("c1", "v", "[]", 0).unwrap();
    let snap = store
        .insert_snapshot(run, "c1", 0, false, "v", "[]")
        .unwrap();
    assert!(matches!(
        store.acknowledge_baseline(snap, 0, ""),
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

#[test]
fn seal_rejects_incomplete_and_discard_cleans_up() {
    let mut store = Store::open_in_memory().unwrap();
    let run = store.begin_scan_run("c1", "v", "[]", 0).unwrap();
    let snap = store
        .insert_snapshot(run, "c1", 0, false, "v", "[]")
        .unwrap();
    let mut w = store.start_snapshot_writer(snap, "c1", 10 << 20);
    w.push_batch(&[entry("/f", Kind::File, 20 << 20)]).unwrap();
    assert!(matches!(
        w.seal(),
        Err(StoreError::IncompleteSnapshot(id)) if id == snap
    ));
    store.discard_snapshot(snap).unwrap();
    for table in [
        "entries",
        "small_file_rollups",
        "rollup_cache",
        "snapshots",
        "scan_runs",
    ] {
        let left: i64 = store
            .conn
            .query_row(&format!("select count(*) from {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0, "{table} not cleaned");
    }
}

#[test]
fn baseline_on_missing_snapshot_is_not_found() {
    let mut store = Store::open_in_memory().unwrap();
    assert!(matches!(
        store.acknowledge_baseline(999, 0, ""),
        Err(StoreError::SnapshotNotFound(999))
    ));
}

#[test]
fn apple_double_is_flagged_and_excluded_from_count() {
    let (mut store, snap) = setup("c1", 1);
    let mut w = store.start_snapshot_writer(snap, "c1", 10 << 20);
    w.push_batch(&[
        entry("/a/real.bin", Kind::File, 20 << 20),
        entry("/a/._real.bin", Kind::File, 4096),
    ])
    .unwrap();
    let sealed = w.seal().unwrap();
    assert_eq!(sealed.entry_rows, 2);
    assert_eq!(sealed.discovered, 1); // AppleDouble excluded from content count
    let (ad, kind): (i64, String) = store
        .conn
        .query_row(
            "select apple_double, kind from entries where name='._real.bin'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(ad, 1);
    assert_eq!(kind, "file");
}

#[test]
fn issues_round_trip() {
    let mut store = Store::open_in_memory().unwrap();
    let run = store.begin_scan_run("c1", "v", "[]", 0).unwrap();
    let issues = vec![
        (
            "/private/var/db/x".to_string(),
            "Permission denied".to_string(),
        ),
        (
            "/Users/me/Library/Mail".to_string(),
            "Operation not permitted".to_string(),
        ),
    ];
    assert_eq!(store.record_issues(run, &issues).unwrap(), 2);
    let mut got = store.recent_issues(10).unwrap();
    got.sort();
    let mut expected = issues.clone();
    expected.sort();
    assert_eq!(got, expected);
    assert!(store.recent_issues(1).unwrap().len() == 1);
}

#[test]
fn seal_dedupes_hardlinked_large_files_without_physical_total() {
    let (mut store, snap) = setup("c1", 1);
    let mut first = entry("/a/big", Kind::File, 20 << 20);
    first.dev = 1;
    first.ino = 7;
    first.nlink = 2;
    let mut second = entry("/b/big", Kind::File, 20 << 20);
    second.dev = 1;
    second.ino = 7;
    second.nlink = 2;
    let mut w = store.start_snapshot_writer(snap, "c1", 10 << 20);
    w.push_batch(&[first, second]).unwrap();
    let sealed = w.seal().unwrap();
    assert_eq!(sealed.entry_rows, 2, "both paths stay listed");
    assert_eq!(sealed.total_ondisk, 20 << 20, "the inode counts once");
}

#[test]
fn recent_issues_only_returns_walker_issues() {
    let mut store = Store::open_in_memory().unwrap();
    let run = store.begin_scan_run("c1", "v", "[]", 0).unwrap();
    store
        .record_issues(run, &[("/x".to_string(), "Permission denied".to_string())])
        .unwrap();
    store
        .conn
        .execute(
            "insert into scan_issues values(?1,'/y','non_utf8_path','display',1)",
            [run],
        )
        .unwrap();
    let got = store.recent_issues(10).unwrap();
    assert_eq!(
        got,
        vec![("/x".to_string(), "Permission denied".to_string())],
        "bookkeeping rows are not remediation samples"
    );
}

#[test]
fn issues_are_scoped_to_the_requested_run() {
    let mut store = Store::open_in_memory().unwrap();
    let a = store.begin_scan_run("c1", "v", "[]", 0).unwrap();
    store
        .record_issues(a, &[("/a".to_string(), "Permission denied".to_string())])
        .unwrap();
    let b = store.begin_scan_run("c1", "v", "[]", 1).unwrap();
    assert_eq!(
        store.issues_for_run(a, 10).unwrap(),
        vec![("/a".to_string(), "Permission denied".to_string())]
    );
    assert!(store.issues_for_run(b, 10).unwrap().is_empty());
    store
        .record_issues(b, &[("/b".to_string(), "skipped by user".to_string())])
        .unwrap();
    assert_eq!(store.issues_for_run(a, 1).unwrap().len(), 1);
    assert_eq!(
        store.issues_for_run(b, 10).unwrap(),
        vec![("/b".to_string(), "skipped by user".to_string())]
    );
    assert!(store
        .recent_issues(10)
        .unwrap()
        .iter()
        .all(|(p, _)| p == "/b"));
}

#[test]
fn retention_skips_incomplete_snapshots() {
    let mut store = Store::open_in_memory().unwrap();
    let mut complete = Vec::new();
    for i in 0..2 {
        let run = store.begin_scan_run("c1", "v", "[]", i).unwrap();
        let snap = store
            .insert_snapshot(run, "c1", i, true, "v", "[]")
            .unwrap();
        let mut w = store.start_snapshot_writer(snap, "c1", 10 << 20);
        w.push_batch(&[entry(&format!("/f{i}"), Kind::File, 20 << 20)])
            .unwrap();
        w.seal().unwrap();
        complete.push(snap);
    }
    // An in-flight scan: its snapshot is incomplete while batches are
    // committed, and retention must not touch it.
    let active_run = store.begin_scan_run("c1", "v", "[]", 10).unwrap();
    let active = store
        .insert_snapshot(active_run, "c1", 10, false, "v", "[]")
        .unwrap();
    let mut w = store.start_snapshot_writer(active, "c1", 10 << 20);
    w.push_batch(&[entry("/active/a", Kind::File, 20 << 20)])
        .unwrap();
    drop(w);

    let r = store.apply_retention(1, 0).unwrap();
    assert_eq!(r.removed, 1);
    assert_eq!(r.kept_full, 1);
    assert_eq!(r.kept_tail, 0);

    let exists: i64 = store
        .conn
        .query_row(
            "select count(*) from snapshots where id=?1",
            [active],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(exists, 1);
    let active_entries: i64 = store
        .conn
        .query_row(
            "select count(*) from entries where snapshot_id=?1",
            [active],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(active_entries, 1);
    let old_removed: i64 = store
        .conn
        .query_row(
            "select count(*) from snapshots where id=?1",
            [complete[0]],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(old_removed, 0);

    // The scan can continue writing and seal with both batches intact.
    let mut w = store.start_snapshot_writer(active, "c1", 10 << 20);
    w.push_batch(&[entry("/active/b", Kind::File, 20 << 20)])
        .unwrap();
    w.mark_complete();
    let sealed = w.seal().unwrap();
    assert_eq!(sealed.entry_rows, 2);
}
