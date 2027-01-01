//! Resume edge cases: a cancel on the last batch, a skipped scan root, and the
//! capped read of a saved checkpoint.

mod common;

use std::ffi::{c_void, CString};
use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use common::*;
use diskscan::resume::{persist_checkpointed, resume_scan};
use diskscan::{
    diskscan_checkpoint_entries, diskscan_resume_start, diskscan_scan_free, diskscan_scan_wait,
    DiskEntry, DiskOptions, DiskStats,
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

extern "C" fn keep_names(entries: *const DiskEntry, n: usize, user: *mut c_void) -> i32 {
    let names = unsafe { &mut *(user as *mut Vec<String>) };
    for i in 0..n {
        let entry = unsafe { &*entries.add(i) };
        let bytes =
            unsafe { std::slice::from_raw_parts(entry.path as *const u8, entry.path_len as usize) };
        let path = String::from_utf8_lossy(bytes);
        names.push(path.rsplit('/').next().unwrap_or_default().to_string());
    }
    0
}

fn saved_names(db: &Path, run: i64, limit: u32) -> (Vec<String>, u64) {
    let db_c = CString::new(db.to_str().unwrap()).unwrap();
    let mut names: Vec<String> = Vec::new();
    let (mut total, mut incomplete) = (0u64, 0i32);
    let user = &mut names as *mut Vec<String> as *mut c_void;
    let read = unsafe {
        diskscan_checkpoint_entries(
            db_c.as_ptr(),
            run,
            limit,
            Some(keep_names),
            user,
            &mut total,
            &mut incomplete,
        )
    };
    assert_eq!((read, incomplete), (0, 1));
    names.sort();
    (names, total)
}

#[test]
fn a_capped_read_keeps_the_largest_and_newest_files() {
    let dir = Scratch::new("capped-read");
    let root = dir.0.join("tree");
    fs::create_dir_all(root.join("held")).unwrap();
    write(&root.join("largest"), 8 * FLOOR as usize);
    write(&root.join("middle"), 2 * FLOOR as usize);
    // A symlink is stored whatever its size, so a tree can hold any number.
    std::os::unix::fs::symlink("middle", root.join("newest")).unwrap();
    let db = dir.0.join("index.db");
    let stored = "select count(*) >= 3 from entries where kind<>'dir'".to_string();
    let run = interrupt(&root, &db, &root.join("held"), &[stored]);

    let (names, total) = saved_names(&db, run, 1);
    assert_eq!(names, ["largest", "newest"]);
    assert_eq!(total, 3);

    let (all, count) = saved_names(&db, run, 0);
    assert_eq!(all, ["held", "largest", "middle", "newest"]);
    assert_eq!(count, 4);
}
