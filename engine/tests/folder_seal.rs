//! A checkpointed seal must store folder totals for every folder, not only
//! the last batch of 512.
//!
//! The fixture creates more folders than one `DbMsg::Folders` batch. Each
//! folder holds one file, so a missing total is visible as a zero stored size.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use diskscan::resume::persist_checkpointed;
use diskscan::scan::ScanOptions;

const FOLDERS: usize = 520;

fn scratch() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tmp/engine-tests")
        .join(format!("folder-seal-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

#[test]
fn checkpointed_seal_stores_every_folder_total() {
    let dir = scratch();
    let root = dir.join("tree");
    fs::create_dir(&root).unwrap();
    for i in 0..FOLDERS {
        let folder = root.join(format!("d{i:03}"));
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("f.bin"), b"abcd").unwrap();
    }
    let db = dir.join("index.sqlite3");
    let (stats, _, run_id) = persist_checkpointed(
        &ScanOptions {
            root: root.clone(),
            threads: 2,
            prune_mounts: true,
            slow_threshold_ms: 0,
        },
        &db,
        "folder-seal",
        1024,
        Arc::new(AtomicBool::new(false)),
        Arc::new(Mutex::new(std::collections::HashSet::new())),
        |_| {},
    )
    .expect("persist");
    assert!(stats.complete, "fixture scan should seal");
    let stored = folders_with_totals(&db, run_id);
    assert_eq!(stored, FOLDERS as i64);
    let _ = fs::remove_dir_all(&dir);
}

/// Count sealed directory rows whose stored logical total is the file size.
fn folders_with_totals(db: &Path, run_id: i64) -> i64 {
    let conn = rusqlite::Connection::open(db).unwrap();
    let snap: i64 = conn
        .query_row(
            "select id from snapshots where run_id=?1 and complete=1",
            [run_id],
            |r| r.get(0),
        )
        .unwrap();
    conn.query_row(
        "select count(*) from entries
         where snapshot_id=?1 and kind='dir' and folder_logical=4",
        [snap],
        |r| r.get(0),
    )
    .unwrap()
}
