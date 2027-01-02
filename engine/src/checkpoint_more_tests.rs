//! Seal, migration, and completion-mark checkpoint tests.

use std::path::PathBuf;

use super::*;
use crate::entry::Kind;
use crate::folder_totals::FolderTotal;

#[test]
fn seal_updates_checkpoint_folder_totals_and_does_not_duplicate_issues() {
    let mut store = Store::open_in_memory().unwrap();
    let (run, snap) = start(&mut store);
    let mut dir = entry(b"/c1/folder", Kind::Dir, 0);
    dir.size_logical = 0;
    dir.size_ondisk = 0;
    let mut payload = commit_for(run, snap, b"/c1");
    payload.entries = vec![dir.clone()];
    payload.issues = vec![CheckpointIssue {
        path: "/c1/folder".into(),
        raw_path: b"/c1/folder".to_vec(),
        kind: "scan".into(),
        detail: "Permission denied".into(),
        skipped: 0,
    }];
    assert!(store.commit_checkpoint(&payload).unwrap());
    let before: Option<i64> = store
        .conn
        .query_row(
            "select folder_logical from entries where snapshot_id=?1",
            [snap],
            |r| r.get(0),
        )
        .unwrap();
    assert!(before.is_none());
    let mut folder = dir;
    folder.size_logical = 40;
    folder.size_ondisk = 40;
    let mut w = store.start_snapshot_writer(snap, "c1", 10 << 20);
    w.push_folders(&[FolderTotal {
        entry: folder,
        partial: false,
        shared: false,
    }])
    .unwrap();
    w.mark_complete();
    w.set_finalization(
        run,
        Finalization {
            unreadable: 1,
            slow_dirs: 0,
            finished_at: 3,
            issues: vec![crate::issues::ScanIssue {
                path: "/c1/folder".into(),
                detail: "Permission denied".into(),
                raw: b"/c1/folder".to_vec(),
            }],
        },
    );
    w.seal().unwrap();
    let logical: i64 = store
        .conn
        .query_row(
            "select folder_logical from entries where snapshot_id=?1",
            [snap],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(logical, 40);
    let issues: i64 = store
        .conn
        .query_row(
            "select count(*) from scan_issues where run_id=?1 and detail='Permission denied'",
            [run],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(issues, 1);
}

#[test]
fn version_seven_store_migrates_without_readding_v7_columns() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tmp/engine-tests")
        .join(format!("v7-migrate-{}", std::process::id()));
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
            crate::schema::SCHEMA_V6,
            crate::schema::SCHEMA_V7,
        ] {
            con.execute_batch(schema).unwrap();
        }
        con.pragma_update(None, "user_version", 7).unwrap();
    }
    let store = Store::open(&path).unwrap();
    let version: i64 = store
        .conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 8);
    let folder_cols: i64 = store
        .conn
        .query_row(
            "select count(*) from pragma_table_info('entries')
             where name in ('folder_logical', 'folder_ondisk', 'folder_partial')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(folder_cols, 3);
    let raw: i64 = store
        .conn
        .query_row(
            "select count(*) from pragma_table_info('scan_issues') where name='raw_path'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(raw, 1);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn completion_mark_is_stored_with_the_commit() {
    let mut store = Store::open_in_memory().unwrap();
    let (run, snap) = start(&mut store);
    let mut payload = commit_for(run, snap, b"/c1");
    payload.complete_dirs = vec![b"/c1/a".to_vec()];
    payload.dirs[0].state = "open".into();
    assert!(store.commit_checkpoint(&payload).unwrap());
    let state: String = store
        .conn
        .query_row("select state from cp_dir where run_id=?1", [run], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(state, "completed");
}

#[test]
fn failed_finish_keeps_a_checkpointed_snapshot() {
    let mut store = Store::open_in_memory().unwrap();
    let (run, snap) = start(&mut store);
    assert!(store
        .commit_checkpoint(&commit_for(run, snap, b"/c1"))
        .unwrap());
    store
        .finish_incomplete_scan(run, snap, "failed", 0, 0, 2, &[])
        .unwrap();
    let status: String = store
        .conn
        .query_row("select status from scan_runs where id=?1", [run], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(status, "failed");
    let complete: i64 = store
        .conn
        .query_row("select complete from snapshots where id=?1", [snap], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(complete, 0);
}

#[test]
fn unknown_owner_checkpoint_stays_running() {
    let mut store = Store::open_in_memory().unwrap();
    let (run, snap) = start(&mut store);
    assert!(store
        .commit_checkpoint(&commit_for(run, snap, b"/c1"))
        .unwrap());
    store
        .conn
        .execute(
            "update scan_runs set owner_pid=null, owner_started=null where id=?1",
            [run],
        )
        .unwrap();
    assert_eq!(store.reclaim_abandoned().unwrap(), 0);
    let status: String = store
        .conn
        .query_row("select status from scan_runs where id=?1", [run], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(status, "running");
    assert_eq!(
        store
            .conn
            .query_row("select count(*) from snapshots where id=?1", [snap], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap(),
        1
    );
}

#[test]
fn reclaim_deletes_an_unusable_dead_checkpoint() {
    let mut store = Store::open_in_memory().unwrap();
    let (run, snap) = start(&mut store);
    assert!(store
        .commit_checkpoint(&commit_for(run, snap, b"/c1"))
        .unwrap());
    store
        .conn
        .execute(
            "update scan_runs set resume_json='broken', owner_pid=2000000000, owner_started=1 where id=?1",
            [run],
        )
        .unwrap();
    assert_eq!(store.reclaim_abandoned().unwrap(), 1);
    let status: String = store
        .conn
        .query_row("select status from scan_runs where id=?1", [run], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(status, "abandoned");
    let left: i64 = store
        .conn
        .query_row(
            "select count(*) from checkpoint_meta where run_id=?1",
            [run],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(left, 0);
}

#[test]
fn identity_flags_mounts_and_subfloor_round_trip() {
    let mut store = Store::open_in_memory().unwrap();
    let (run, snap) = start(&mut store);
    let mut payload = commit_for(run, snap, b"/c1");
    payload.identities.push(CheckpointIdentity {
        seq: 1,
        dev: 1,
        ino: 8,
        nlink: 2,
        clone_id: 4,
        logical: 3,
        ondisk: 3,
        scan_first_inode: true,
        scan_first_clone: false,
        writer_first_inode: false,
        writer_first_clone: true,
        raw_path: Some(b"/c1/file".to_vec()),
        ancestor_path: Some(b"/c1".to_vec()),
        withheld: false,
    });
    payload.mounts.push(MountRow {
        path: b"/c1/mnt".to_vec(),
        dev: 9,
        ino: 10,
    });
    payload.subfloor.push(SubfloorSum {
        path: b"/c1".to_vec(),
        logical: 12,
        ondisk: 8,
    });
    assert!(store.commit_checkpoint(&payload).unwrap());
    let flags: (i64, i64, i64, i64) = store
        .conn
        .query_row(
            "select scan_first_inode, scan_first_clone, writer_first_inode, writer_first_clone
             from cp_identity where run_id=?1",
            [run],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(flags, (1, 0, 0, 1));
    let mount: (Vec<u8>, i64, i64) = store
        .conn
        .query_row(
            "select path, dev, ino from cp_mount where run_id=?1",
            [run],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(mount, (b"/c1/mnt".to_vec(), 9, 10));
    let sub: (i64, i64) = store
        .conn
        .query_row(
            "select logical, ondisk from cp_subfloor where run_id=?1",
            [run],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(sub, (12, 8));
}

fn sample(path: &str, raw: &[u8], detail: &str) -> crate::issues::ScanIssue {
    crate::issues::ScanIssue {
        path: path.into(),
        detail: detail.into(),
        raw: raw.to_vec(),
    }
}

#[test]
fn finish_after_discard_writes_nothing() {
    let mut store = Store::open_in_memory().unwrap();
    let (run, snap) = start(&mut store);
    store
        .conn
        .execute(
            "update scan_runs set owner_pid=null, owner_started=null where id=?1",
            [run],
        )
        .unwrap();
    assert!(store.discard_running_checkpoint(run).unwrap());
    store
        .finish_incomplete_scan(
            run,
            snap,
            "partial",
            1,
            0,
            9,
            &[sample("/lost", b"/lost", "Permission denied")],
        )
        .unwrap();
    let status: String = store
        .conn
        .query_row("select status from scan_runs where id=?1", [run], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(status, "abandoned");
    let issues: i64 = store
        .conn
        .query_row(
            "select count(*) from scan_issues where run_id=?1",
            [run],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(issues, 0);
    assert_eq!(snap_count(&store, snap), 0);
}

#[test]
fn finish_without_a_checkpoint_stores_raw_issue_paths() {
    let mut store = Store::open_in_memory().unwrap();
    let (run, snap) = start(&mut store);
    let issues = [
        sample("lossy", b"/root/\xff", "Permission denied"),
        sample("lossy", b"/root/\xfe", "Permission denied"),
    ];
    store
        .finish_incomplete_scan(run, snap, "partial", 2, 0, 4, &issues)
        .unwrap();
    assert_eq!(snap_count(&store, snap), 0);
    let status: String = store
        .conn
        .query_row("select status from scan_runs where id=?1", [run], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(status, "partial");
    let raws: Vec<Vec<u8>> = store
        .conn
        .prepare("select raw_path from scan_issues where run_id=?1 order by raw_path")
        .unwrap()
        .query_map([run], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(raws, vec![b"/root/\xfe".to_vec(), b"/root/\xff".to_vec()]);
}

#[test]
fn seal_keeps_lossy_colliding_issues_and_stores_raw_path() {
    let mut store = Store::open_in_memory().unwrap();
    let (run, snap) = start(&mut store);
    let mut w = store.start_snapshot_writer(snap, "c1", 10 << 20);
    w.push_batch(&[entry(b"/c1/a", crate::entry::Kind::File, 4)])
        .unwrap();
    w.mark_complete();
    w.set_finalization(
        run,
        Finalization {
            unreadable: 2,
            slow_dirs: 0,
            finished_at: 3,
            issues: vec![
                sample("lossy", b"/c1/\xff", "Permission denied"),
                sample("lossy", b"/c1/\xfe", "Permission denied"),
            ],
        },
    );
    w.seal().unwrap();
    let raws: Vec<Vec<u8>> = store
        .conn
        .prepare("select raw_path from scan_issues where run_id=?1 order by raw_path")
        .unwrap()
        .query_map([run], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(raws, vec![b"/c1/\xfe".to_vec(), b"/c1/\xff".to_vec()]);
}
