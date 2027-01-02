//! Checkpoint store tests for schema v8, commit, recovery, and seal.

use super::*;
use crate::entry::{Entry, Kind};
use crate::util::current_process_identity;

fn entry(path: &[u8], kind: Kind, size: u64) -> Entry {
    Entry {
        path: path.to_vec(),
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

fn manifest(root: &[u8]) -> CheckpointManifest {
    CheckpointManifest {
        version: 1,
        root: root.to_vec(),
        container_id: "c1".into(),
        root_dev: 7,
        volume_uuid: "UUID-1".into(),
        engine_version: "diskscan 0.1.0".into(),
        floor_bytes: 10 << 20,
        prune_mounts: true,
        counters: CheckpointCounters {
            entries: 1,
            logical: 4,
            ondisk: 4,
            unreadable: 0,
            slow: 0,
            skipped: 0,
            hidden_logical: 0,
            mount_boundaries: 0,
        },
    }
}

fn start(store: &mut Store) -> (i64, i64) {
    let run = store
        .begin_persist_run("c1", "v", "[]", 1, current_process_identity())
        .unwrap();
    let snap = store
        .insert_snapshot(run, "c1", 1, false, "v", "[]")
        .unwrap();
    (run, snap)
}

fn commit_for(run: i64, snap: i64, root: &[u8]) -> CheckpointCommit {
    CheckpointCommit {
        run_id: run,
        snapshot_id: snap,
        container_id: "c1".into(),
        manifest: manifest(root),
        entries: vec![entry(b"/c1/a", Kind::File, 4)],
        rollups: Vec::new(),
        issues: Vec::new(),
        dirs: vec![CheckpointDir {
            path: b"/c1/a".to_vec(),
            dev: Some(1),
            ino: Some(2),
            state: "open".into(),
        }],
        identities: Vec::new(),
        withheld: Vec::new(),
        subfloor: Vec::new(),
        mounts: Vec::new(),
        withheld_checks: Vec::new(),
        complete_dirs: Vec::new(),
        root_listed: true,
    }
}

fn status(store: &Store, run: i64) -> String {
    store
        .conn
        .query_row("select status from scan_runs where id=?1", [run], |r| {
            r.get(0)
        })
        .unwrap()
}

fn snap_count(store: &Store, snap: i64) -> i64 {
    store
        .conn
        .query_row("select count(*) from snapshots where id=?1", [snap], |r| {
            r.get(0)
        })
        .unwrap()
}

fn kill_owner(store: &Store, run: i64) {
    store
        .conn
        .execute(
            "update scan_runs set owner_pid=2000000000, owner_started=1 where id=?1",
            [run],
        )
        .unwrap();
}

#[test]
fn persist_scan_without_owner_identity_writes_nothing() {
    let mut store = Store::open_in_memory().unwrap();
    let err = store
        .begin_persist_run("c1", "v", "[]", 1, None)
        .unwrap_err();
    assert!(matches!(err, StoreError::OwnerIdentityUnavailable));
    let runs: i64 = store
        .conn
        .query_row("select count(*) from scan_runs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(runs, 0);
}

#[test]
fn second_running_scan_is_refused_before_the_first_checkpoint() {
    let mut store = Store::open_in_memory().unwrap();
    let (run, _snap) = start(&mut store);
    let err = store
        .begin_persist_run("c1", "v", "[]", 2, current_process_identity())
        .unwrap_err();
    assert!(matches!(err, StoreError::ScanAlreadyRunning));
    assert_eq!(status(&store, run), "running");
}

#[test]
fn checkpoint_commit_keeps_snapshot_on_partial_finish() {
    let mut store = Store::open_in_memory().unwrap();
    let (run, snap) = start(&mut store);
    assert!(store
        .commit_checkpoint(&commit_for(run, snap, b"/c1"))
        .unwrap());
    store
        .finish_incomplete_scan(run, snap, "partial", 0, 0, 2, &[])
        .unwrap();
    assert_eq!(snap_count(&store, snap), 1);
    assert_eq!(status(&store, run), "partial");
    let complete: i64 = store
        .conn
        .query_row("select complete from snapshots where id=?1", [snap], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(complete, 0);
}

#[test]
fn dead_running_checkpoint_becomes_interrupted() {
    let mut store = Store::open_in_memory().unwrap();
    let (run, snap) = start(&mut store);
    assert!(store
        .commit_checkpoint(&commit_for(run, snap, b"/c1"))
        .unwrap());
    kill_owner(&store, run);
    assert_eq!(store.reclaim_abandoned().unwrap(), 0);
    assert_eq!(status(&store, run), "interrupted");
    assert_eq!(snap_count(&store, snap), 1);
}

#[test]
fn reclaim_keeps_finished_cancelled_and_interrupted_checkpoints() {
    let mut store = Store::open_in_memory().unwrap();
    let (cancelled, cancelled_snap) = start(&mut store);
    assert!(store
        .commit_checkpoint(&commit_for(cancelled, cancelled_snap, b"/c1"))
        .unwrap());
    store
        .finish_incomplete_scan(cancelled, cancelled_snap, "cancelled", 0, 0, 2, &[])
        .unwrap();
    kill_owner(&store, cancelled);

    let interrupted = store.begin_scan_run("c2", "v", "[]", 3).unwrap();
    let interrupted_snap = store
        .insert_snapshot(interrupted, "c2", 3, false, "v", "[]")
        .unwrap();
    let mut payload = commit_for(interrupted, interrupted_snap, b"/c2");
    payload.container_id = "c2".into();
    payload.manifest.container_id = "c2".into();
    assert!(store.commit_checkpoint(&payload).unwrap());
    store
        .conn
        .execute(
            "update scan_runs set status='interrupted' where id=?1",
            [interrupted],
        )
        .unwrap();
    kill_owner(&store, interrupted);

    assert_eq!(store.reclaim_abandoned().unwrap(), 0);
    assert_eq!(status(&store, cancelled), "cancelled");
    assert_eq!(status(&store, interrupted), "interrupted");
    assert_eq!(snap_count(&store, cancelled_snap), 1);
    assert_eq!(snap_count(&store, interrupted_snap), 1);
}

#[test]
fn unknown_running_checkpoint_can_be_discarded_and_alive_cannot() {
    let mut store = Store::open_in_memory().unwrap();
    let (alive, alive_snap) = start(&mut store);
    assert!(store
        .commit_checkpoint(&commit_for(alive, alive_snap, b"/c1"))
        .unwrap());
    assert!(!store.discard_running_checkpoint(alive).unwrap());
    assert_eq!(snap_count(&store, alive_snap), 1);

    store
        .conn
        .execute(
            "update scan_runs set owner_pid=null, owner_started=null where id=?1",
            [alive],
        )
        .unwrap();
    assert!(store.discard_running_checkpoint(alive).unwrap());
    assert_eq!(snap_count(&store, alive_snap), 0);
    assert_eq!(status(&store, alive), "abandoned");
    assert!(!store
        .commit_checkpoint(&commit_for(alive, alive_snap, b"/c1"))
        .unwrap());
    let entries: i64 = store
        .conn
        .query_row(
            "select count(*) from entries where snapshot_id=?1",
            [alive_snap],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(entries, 0);
}

#[test]
fn discard_after_seal_leaves_the_sealed_snapshot() {
    let mut store = Store::open_in_memory().unwrap();
    let (run, snap) = start(&mut store);
    assert!(store
        .commit_checkpoint(&commit_for(run, snap, b"/c1"))
        .unwrap());
    let mut w = store.start_snapshot_writer(snap, "c1", 10 << 20);
    w.mark_complete();
    w.seal().unwrap();
    store
        .conn
        .execute(
            "update scan_runs set owner_pid=null, owner_started=null where id=?1",
            [run],
        )
        .unwrap();
    assert!(!store.discard_running_checkpoint(run).unwrap());
    let complete: i64 = store
        .conn
        .query_row("select complete from snapshots where id=?1", [snap], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(complete, 1);
    let meta: i64 = store
        .conn
        .query_row(
            "select count(*) from checkpoint_meta where run_id=?1",
            [run],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(meta, 0);
}

#[test]
fn new_scan_abandons_every_finished_checkpoint() {
    let mut store = Store::open_in_memory().unwrap();
    let (run, snap) = start(&mut store);
    assert!(store
        .commit_checkpoint(&commit_for(run, snap, b"/c1"))
        .unwrap());
    store
        .finish_incomplete_scan(run, snap, "cancelled", 0, 0, 2, &[])
        .unwrap();
    let next = store
        .begin_persist_run("c1", "v", "[]", 3, current_process_identity())
        .unwrap();
    assert_ne!(next, run);
    assert_eq!(status(&store, run), "abandoned");
    assert_eq!(snap_count(&store, snap), 0);
    let resume: Option<String> = store
        .conn
        .query_row(
            "select resume_json from scan_runs where id=?1",
            [run],
            |r| r.get(0),
        )
        .unwrap();
    assert!(resume.is_none());
}

#[test]
fn corrupt_payload_is_not_usable() {
    let mut store = Store::open_in_memory().unwrap();
    let (run, snap) = start(&mut store);
    assert!(store
        .commit_checkpoint(&commit_for(run, snap, b"/c1"))
        .unwrap());
    assert!(store.checkpoint_usable(run).unwrap());
    store
        .conn
        .execute(
            "update scan_runs set resume_json='not-json' where id=?1",
            [run],
        )
        .unwrap();
    assert!(!store.checkpoint_usable(run).unwrap());
}

#[test]
fn non_utf8_checkpoint_path_round_trips() {
    let mut store = Store::open_in_memory().unwrap();
    let (run, snap) = start(&mut store);
    let root = b"/c1/\xff".to_vec();
    let mut payload = commit_for(run, snap, &root);
    payload.dirs[0].path = root.clone();
    assert!(store.commit_checkpoint(&payload).unwrap());
    let got = store.checkpoint_manifest(run).unwrap().unwrap();
    assert_eq!(got.root, root);
    let stored: Vec<u8> = store
        .conn
        .query_row("select path from cp_dir where run_id=?1", [run], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(stored, root);
}

#[test]
fn checkpoint_stores_no_withheld_path_or_clear_digest() {
    let mut store = Store::open_in_memory().unwrap();
    let (run, snap) = start(&mut store);
    let withheld = b"/c1/secret-other".to_vec();
    let mut payload = commit_for(run, snap, b"/c1");
    payload.identities.push(CheckpointIdentity {
        seq: 1,
        dev: 1,
        ino: 9,
        nlink: 2,
        clone_id: 0,
        logical: 4,
        ondisk: 4,
        scan_first_inode: true,
        scan_first_clone: false,
        writer_first_inode: false,
        writer_first_clone: false,
        raw_path: Some(withheld.clone()),
        ancestor_path: Some(b"/c1".to_vec()),
        withheld: true,
    });
    payload.withheld_checks.push(WithheldCheck {
        dir_path: b"/c1".to_vec(),
        dirs: vec![(withheld.clone(), 3, 4)],
    });
    payload.withheld.push(WithheldDelta {
        path: b"/c1".to_vec(),
        hidden_logical: 4,
        du_ondisk: 4,
        dedup_ondisk: 4,
        hidden_files: 1,
        hidden_dirs: 0,
        hidden_symlinks: 0,
        hidden_others: 0,
        mount_boundaries: 0,
        unreadable_count: 0,
        slow_count: 0,
    });
    assert!(store.commit_checkpoint(&payload).unwrap());
    let paths = store.checkpoint_visible_paths(run).unwrap();
    assert!(!paths.iter().any(|p| p == &withheld));
    let raw: Option<Vec<u8>> = store
        .conn
        .query_row(
            "select raw_path from cp_identity where run_id=?1",
            [run],
            |r| r.get(0),
        )
        .unwrap();
    assert!(raw.is_none());
    let digest: String = store
        .conn
        .query_row(
            "select digest from cp_withheld where run_id=?1",
            [run],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(digest.len(), 64);
    assert!(!digest
        .as_bytes()
        .windows(withheld.len())
        .any(|w| w == withheld));
    let secret_reads: i64 = store
        .conn
        .query_row("select count(*) from cp_secret", [], |r| r.get(0))
        .unwrap();
    assert_eq!(secret_reads, 1);
}

#[test]
fn checkpoint_issues_keep_raw_path_and_relist_replaces_by_raw_path() {
    let mut store = Store::open_in_memory().unwrap();
    let (run, snap) = start(&mut store);
    let mut payload = commit_for(run, snap, b"/root");
    payload.dirs = vec![
        CheckpointDir {
            path: b"/root/done".to_vec(),
            dev: Some(1),
            ino: Some(3),
            state: "completed".into(),
        },
        CheckpointDir {
            path: b"/root/open".to_vec(),
            dev: None,
            ino: None,
            state: "open".into(),
        },
    ];
    payload.issues = vec![
        CheckpointIssue {
            path: "/root/open".into(),
            raw_path: b"/root/open".to_vec(),
            kind: "scan".into(),
            detail: "Permission denied".into(),
            skipped: 0,
        },
        CheckpointIssue {
            path: "/root/done".into(),
            raw_path: b"/root/done".to_vec(),
            kind: "non_utf8_path".into(),
            detail: "display=done".into(),
            skipped: 1,
        },
        CheckpointIssue {
            path: "lossy".into(),
            raw_path: b"/root/\xff".to_vec(),
            kind: "scan".into(),
            detail: "Permission denied".into(),
            skipped: 0,
        },
        CheckpointIssue {
            path: "lossy".into(),
            raw_path: b"/other/\xfe".to_vec(),
            kind: "scan".into(),
            detail: "Permission denied".into(),
            skipped: 0,
        },
    ];
    assert!(store.commit_checkpoint(&payload).unwrap());
    let raw: Vec<u8> = store
        .conn
        .query_row(
            "select raw_path from scan_issues where run_id=?1 and path='/root/open'",
            [run],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(raw, b"/root/open");
    let removed = store.replace_issues_for_relist(run, b"/root").unwrap();
    assert_eq!(removed, 2);
    let left: Vec<Vec<u8>> = store
        .conn
        .prepare("select raw_path from scan_issues where run_id=?1 order by raw_path")
        .unwrap()
        .query_map([run], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(left, vec![b"/other/\xfe".to_vec(), b"/root/done".to_vec()]);
}

#[path = "checkpoint_more_tests.rs"]
mod more;
