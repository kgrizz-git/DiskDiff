//! Resume edge cases: a cancel on the last batch, and a skipped scan root.

mod common;

use std::ffi::{c_void, CString};
use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use common::*;
use diskscan::resume::{persist_checkpointed, resume_scan};
use diskscan::{
    diskscan_resume_start, diskscan_scan_free, diskscan_scan_wait, DiskEntry, DiskOptions,
    DiskStats,
};

/// Ask for a cancel from every batch.
extern "C" fn refuse(_entries: *const DiskEntry, _n: usize, _user: *mut c_void) -> i32 {
    1
}

fn resume_through_abi(root: &Path, db: &Path, run: i64) -> DiskStats {
    let root_c = CString::new(root.to_str().unwrap()).unwrap();
    let db_c = CString::new(db.to_str().unwrap()).unwrap();
    let container = CString::new("c").unwrap();
    let opts = DiskOptions {
        root: root_c.as_ptr(),
        threads: 2,
        prune_mounts: 1,
        db_path: db_c.as_ptr(),
        container_id: container.as_ptr(),
        floor_bytes: FLOOR,
        full_keep: 0,
        tail_cap: 0,
    };
    let mut handle = std::ptr::null_mut();
    let started = unsafe {
        diskscan_resume_start(&opts, run, Some(refuse), std::ptr::null_mut(), &mut handle)
    };
    assert_eq!(started, 0);
    let mut stats = DiskStats::default();
    assert_eq!(unsafe { diskscan_scan_wait(handle, &mut stats) }, 0);
    unsafe { diskscan_scan_free(handle) };
    stats
}

#[test]
fn a_cancel_from_the_last_batch_keeps_a_resumed_run_unsealed() {
    let dir = Scratch::new("tail-cancel");
    let root = dir.0.join("tree");
    fs::create_dir_all(root.join("held")).unwrap();
    write(&root.join("top"), 10);
    write(&root.join("held/inside"), 10);
    let db = dir.0.join("index.db");
    let run = interrupt(&root, &db, &root.join("held"), &[discovered("held")]);

    // Fewer entries than one batch, so the callback only ever sees the tail.
    let stats = resume_through_abi(&root, &db, run);
    assert_eq!((stats.cancelled, stats.complete), (1, 0));
    assert_eq!(stats.persisted, 0);

    let again = resume(&root, &db, run).expect("resume after the cancel");
    assert!(again.complete);
}

#[test]
fn a_skipped_root_stays_empty_after_resume() {
    let dir = Scratch::new("skip-root");
    let root = dir.0.join("tree");
    fs::create_dir(&root).unwrap();
    write(&root.join("top"), 10);
    let db = dir.0.join("index.db");
    let skip = no_skip();
    skip.lock().unwrap().insert(root.clone());
    let (first, _, run) = persist_checkpointed(
        &opts(&root),
        &db,
        "c",
        FLOOR,
        Arc::new(AtomicBool::new(false)),
        skip,
        |_| {},
    )
    .expect("skipped scan");
    let (resumed, _) = resume_scan(
        &db,
        run,
        &opts(&root),
        FLOOR,
        Arc::new(AtomicBool::new(false)),
        no_skip(),
        |_| panic!("a skipped root must not be listed again"),
    )
    .expect("resume");
    assert_eq!(
        (resumed.entries, resumed.dirs, resumed.skipped_dirs),
        (first.entries, first.dirs, 1)
    );
    assert!(!resumed.complete);
}
