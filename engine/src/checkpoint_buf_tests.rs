//! Unit tests for checkpoint buffering and shared-file rollup recovery.

use super::*;

fn buf() -> CheckpointBuf {
    CheckpointBuf::new(CheckpointSpec {
        run_id: 1,
        snapshot_id: 1,
        container_id: "c".into(),
        root: b"/r".to_vec(),
        root_dev: 1,
        volume_uuid: "u".into(),
        engine_version: "e".into(),
        floor_bytes: 1,
        prune_mounts: true,
    })
}

fn file(i: usize) -> Entry {
    Entry {
        path: format!("/r/{i}").into_bytes(),
        dev: 1,
        ino: i as u64,
        clone_id: 0,
        kind: Kind::File,
        nlink: 1,
        size_logical: 10,
        size_ondisk: 10,
        birth_ns: 0,
        mtime_ns: 0,
        ctime_ns: 0,
        dataless: false,
        sparse: false,
        mount_point: false,
    }
}

fn mixed_identity(
    ino: i64,
    clone_id: i64,
    first_inode: bool,
    first_clone: bool,
) -> CheckpointIdentity {
    CheckpointIdentity {
        seq: ino,
        dev: 1,
        ino,
        nlink: 2,
        clone_id,
        logical: 10,
        ondisk: 10,
        scan_first_inode: first_inode,
        scan_first_clone: first_clone,
        writer_first_inode: first_inode,
        writer_first_clone: first_clone,
        raw_path: Some(format!("/r/{ino}").into_bytes()),
        ancestor_path: Some(b"/r".to_vec()),
        withheld: false,
    }
}

#[test]
fn mixed_clone_id_rollup_orphan_gets_its_bytes() {
    let mut buf = buf();
    buf.spec.floor_bytes = 100;
    buf.seed_writer(&[mixed_identity(1, 7, false, true)]);
    let topups = buf.orphan_rollup_bytes();
    assert_eq!(topups.len(), 1);
    assert_eq!(topups[0].ondisk, 10);
    assert!(buf.orphan_rollup_bytes().is_empty());
}

#[test]
fn mixed_clone_id_rollup_with_retained_first_link_gets_no_topup() {
    let mut buf = buf();
    buf.spec.floor_bytes = 100;
    buf.seed_writer(&[
        mixed_identity(1, 0, true, true),
        mixed_identity(1, 7, false, true),
    ]);
    assert!(buf.orphan_rollup_bytes().is_empty());
}

#[test]
fn a_commit_is_due_at_the_row_limit() {
    let mut buf = buf();
    for i in 1..COMMIT_ROWS {
        buf.push_entry(file(i));
    }
    assert!(!buf.due());
    buf.push_entry(file(COMMIT_ROWS));
    assert!(buf.due());
}

#[test]
fn non_utf8_samples_stop_at_the_cap_including_stored_ones() {
    let mut buf = buf();
    buf.seed_non_utf8(NON_UTF8_CAP - 1);
    for i in 0..3 {
        let mut entry = file(i);
        entry.path.push(0xff);
        buf.push_entry(entry);
    }
    assert_eq!(buf.issues.len(), 1);
}

#[test]
fn a_commit_is_due_after_the_interval() {
    let mut buf = buf();
    buf.push_entry(file(1));
    assert!(!buf.due());
    buf.last_commit = Instant::now() - COMMIT_EVERY;
    assert!(buf.due());
}

#[test]
fn mixed_clone_id_rollup_when_first_link_is_seen_again_has_no_topup() {
    let mut buf = buf();
    buf.spec.floor_bytes = 100;
    buf.seed_writer(&[mixed_identity(1, 7, false, true)]);
    let mut first = file(1);
    first.nlink = 2;
    buf.push_entry(first);
    assert!(buf.orphan_rollup_bytes().is_empty());
}
