//! Recovery, run-id allocation and schema-migration tests.

use std::path::PathBuf;

use super::*;
use crate::entry::{Entry, Kind};

fn entry(path: &str, size: u64) -> Entry {
    Entry {
        path: path.as_bytes().to_vec(),
        dev: 1,
        ino: 2,
        clone_id: 0,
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

fn scratch_db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tmp/engine-tests")
        .join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("index.sqlite3");
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    path
}

fn start_incomplete(store: &mut Store, container: &str, taken_at: i64, path: &str) -> (i64, i64) {
    let run = store
        .begin_scan_run(container, "v", "[]", taken_at)
        .unwrap();
    let snap = store
        .insert_snapshot(run, container, taken_at, false, "v", "[]")
        .unwrap();
    let mut w = store.start_snapshot_writer(snap, container, 10 << 20);
    w.push_batch(&[entry(path, 20 << 20)]).unwrap();
    drop(w);
    (run, snap)
}

fn count(store: &Store, sql: &str, id: i64) -> i64 {
    store.conn.query_row(sql, [id], |r| r.get(0)).unwrap()
}

#[test]
fn reclaim_removes_only_abandoned_incomplete_snapshots() {
    let mut store = Store::open_in_memory().unwrap();
    let (active_run, active_snap) = start_incomplete(&mut store, "c1", 1, "/active");
    let (dead_run, dead_snap) = start_incomplete(&mut store, "c1", 2, "/dead");
    store
        .conn
        .execute(
            "update scan_runs set owner_pid=2000000000, owner_started=1 where id=?1",
            [dead_run],
        )
        .unwrap();

    assert_eq!(store.reclaim_abandoned().unwrap(), 1);
    assert_eq!(store.reclaim_abandoned().unwrap(), 0);
    assert_eq!(
        count(
            &store,
            "select count(*) from snapshots where id=?1",
            active_snap
        ),
        1
    );
    assert_eq!(
        count(
            &store,
            "select count(*) from entries where snapshot_id=?1",
            active_snap
        ),
        1
    );
    assert_eq!(
        count(
            &store,
            "select count(*) from snapshots where id=?1",
            dead_snap
        ),
        0
    );
    assert_eq!(
        count(
            &store,
            "select count(*) from entries where snapshot_id=?1",
            dead_snap
        ),
        0
    );
    let dead_status: String = store
        .conn
        .query_row(
            "select status from scan_runs where id=?1",
            [dead_run],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(dead_status, "abandoned");
    let active_status: String = store
        .conn
        .query_row(
            "select status from scan_runs where id=?1",
            [active_run],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(active_status, "running");
}

#[test]
fn reopening_the_store_reclaims_abandoned_snapshots() {
    let path = scratch_db("recovery-open");
    let (active_snap, dead_snap) = {
        let mut store = Store::open(&path).unwrap();
        let (_active_run, active_snap) = start_incomplete(&mut store, "c1", 1, "/active");
        let (dead_run, dead_snap) = start_incomplete(&mut store, "c1", 2, "/dead");
        store
            .conn
            .execute(
                "update scan_runs set owner_pid=2000000000, owner_started=1 where id=?1",
                [dead_run],
            )
            .unwrap();
        (active_snap, dead_snap)
    };
    let store = Store::open(&path).unwrap();
    assert_eq!(
        count(
            &store,
            "select count(*) from snapshots where id=?1",
            active_snap
        ),
        1
    );
    assert_eq!(
        count(
            &store,
            "select count(*) from snapshots where id=?1",
            dead_snap
        ),
        0
    );
    drop(store);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn live_other_process_owner_is_not_reclaimed() {
    let mut child = std::process::Command::new("/bin/sleep")
        .arg("5")
        .spawn()
        .unwrap();
    let child_pid = i32::try_from(child.id()).unwrap();
    let (_, started) = crate::util::process_identity(child_pid).expect("live child identity");
    let mut store = Store::open_in_memory().unwrap();
    let (run, snap) = start_incomplete(&mut store, "c1", 1, "/child");
    store
        .conn
        .execute(
            "update scan_runs set owner_pid=?1, owner_started=?2 where id=?3",
            rusqlite::params![i64::from(child_pid), started, run],
        )
        .unwrap();
    assert_eq!(store.reclaim_abandoned().unwrap(), 0);
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(store.reclaim_abandoned().unwrap(), 1);
    assert_eq!(
        count(&store, "select count(*) from snapshots where id=?1", snap),
        0
    );
}

#[test]
fn legacy_null_owner_is_preserved_until_ownership_known() {
    let mut store = Store::open_in_memory().unwrap();
    let (run, snap) = start_incomplete(&mut store, "c1", 1, "/legacy");
    store
        .conn
        .execute(
            "update scan_runs set owner_pid=null, owner_started=null where id=?1",
            [run],
        )
        .unwrap();
    assert_eq!(store.reclaim_abandoned().unwrap(), 0);
    // Even an old NULL-owner snapshot is kept: age is not proof the scan died.
    store
        .conn
        .execute(
            "update snapshots set taken_at=?1 where id=?2",
            rusqlite::params![1i64, snap],
        )
        .unwrap();
    assert_eq!(store.reclaim_abandoned().unwrap(), 0);
    assert_eq!(
        count(&store, "select count(*) from snapshots where id=?1", snap),
        1
    );
}

#[test]
fn reclaim_cleans_rollups_cache_and_moves() {
    let mut store = Store::open_in_memory().unwrap();
    let run = store.begin_scan_run("c1", "v", "[]", 1).unwrap();
    let snap = store
        .insert_snapshot(run, "c1", 1, false, "v", "[]")
        .unwrap();
    let mut w = store.start_snapshot_writer(snap, "c1", 10 << 20);
    w.push_batch(&[entry("/small", 1)]).unwrap();
    drop(w);
    // Rollups are only written at seal, so seed a real row for the cleanup.
    store
        .conn
        .execute(
            "insert into small_file_rollups values(?1,'/','2026-12','other',1,1,1,0,0)",
            [snap],
        )
        .unwrap();
    store
        .conn
        .execute(
            "insert into moves values(?1,?1,'/a','/b',1,2,3,4,1.0,'v','2')",
            [snap],
        )
        .unwrap();
    store
        .conn
        .execute(
            "insert into rollup_cache values(?1,?1,'v','2','[]',0,'{}')",
            [snap],
        )
        .unwrap();
    store
        .conn
        .execute(
            "update scan_runs set owner_pid=2000000000, owner_started=1 where id=?1",
            [run],
        )
        .unwrap();
    assert_eq!(store.reclaim_abandoned().unwrap(), 1);
    for sql in [
        "select count(*) from small_file_rollups where snapshot_id=?1",
        "select count(*) from rollup_cache where baseline_snapshot_id=?1 or current_snapshot_id=?1",
        "select count(*) from moves where baseline_snapshot_id=?1 or current_snapshot_id=?1",
        "select count(*) from snapshots where id=?1",
    ] {
        assert_eq!(count(&store, sql, snap), 0, "{sql}");
    }
}

#[test]
fn prune_partial_runs_keeps_newest_twenty_including_failed() {
    let mut store = Store::open_in_memory().unwrap();
    let mut ids = Vec::new();
    for i in 0..22 {
        ids.push(store.begin_scan_run("c1", "v", "[]", i).unwrap());
    }
    assert_eq!(store.prune_partial_runs(20).unwrap(), 2);
    let newest: i64 = store
        .conn
        .query_row("select max(id) from scan_runs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(newest, *ids.last().unwrap());
    let left: i64 = store
        .conn
        .query_row("select count(*) from scan_runs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 20);
}

#[test]
fn deleted_scan_run_ids_are_never_reused() {
    let mut store = Store::open_in_memory().unwrap();
    let first = store.begin_scan_run("c1", "v", "[]", 0).unwrap();
    let snap = store
        .insert_snapshot(first, "c1", 0, false, "v", "[]")
        .unwrap();
    store.discard_snapshot(snap).unwrap();
    let second = store.begin_scan_run("c1", "v", "[]", 1).unwrap();
    assert!(second > first, "deleted run {first} was reused as {second}");
}

#[test]
fn v1_schema_migrates_without_losing_runs() {
    let path = scratch_db("v1-migrate");
    {
        let con = rusqlite::Connection::open(&path).unwrap();
        con.execute_batch(crate::schema::SCHEMA_V1).unwrap();
        con.execute_batch(
            "insert into scan_runs(id, container_id, started_at, status)
             values(7, 'c1', 0, 'complete');
             pragma user_version = 1;",
        )
        .unwrap();
    }
    let mut store = Store::open(&path).unwrap();
    let version: i64 = store
        .conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
    let next = store.begin_scan_run("c1", "v", "[]", 1).unwrap();
    assert_eq!(next, 8);
    drop(store);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}
