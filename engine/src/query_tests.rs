//! WAL read-transaction regression for retained snapshot queries.

use super::*;
use std::ffi::CString;
use std::fs;
use std::path::PathBuf;

fn scratch() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tmp/engine-tests")
        .join(format!("query-wal-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn read_transaction_keeps_status_and_entries_consistent() {
    let dir = scratch();
    let db_path = dir.join("index.sqlite3");
    let root = dir.join("root");
    fs::create_dir(&root).unwrap();
    let entry_path = root.join("file.bin");
    let entry_text = entry_path.to_str().unwrap();
    // Keep the seeding writer connection open so the WAL and -shm files exist
    // while the read-only query connection opens.
    let writer = Connection::open(&db_path).unwrap();
    writer.pragma_update(None, "journal_mode", "WAL").unwrap();
    writer
        .execute_batch(
            "create table snapshots(id integer primary key, complete integer not null,
               entries_retained integer not null default 1);
             create table entries(snapshot_id integer, raw_path blob, path text,
               kind text, dev integer, ino integer, clone_id integer, nlink integer,
               size_logical integer, size_ondisk integer, birth integer, mtime integer,
               birth_ns integer, mtime_ns integer, folder_logical integer,
               folder_ondisk integer, folder_partial integer);
             insert into snapshots(id, complete, entries_retained) values(1, 1, 1);",
        )
        .unwrap();
    writer
        .execute(
            "insert into entries values(1, ?1, ?2, 'file', 1, 2, 0, 1, 4096, 4096,
             1700000000, 1700000000, 1700000000000000000, 1700000000000000000,
             null, null, null)",
            rusqlite::params![entry_text.as_bytes(), entry_text],
        )
        .unwrap();
    let db_c = CString::new(db_path.to_str().unwrap()).unwrap();
    let root_c = CString::new(root.to_str().unwrap()).unwrap();
    let opts = DiskQueryOptions {
        db_path: db_c.as_ptr(),
        root: root_c.as_ptr(),
        snapshot_id: 1,
        show_metadata: 1,
        show_likely_junk: 1,
        ..DiskQueryOptions::default()
    };
    let result = run_query_after_status(&opts, || {
        let mutator = Connection::open(&db_path).unwrap();
        mutator
            .execute_batch(
                "begin immediate;
                 delete from entries where snapshot_id=1;
                 update snapshots set entries_retained=0 where id=1;
                 commit;",
            )
            .unwrap();
    });
    let (entries, total) = match result {
        Ok(value) => value,
        Err(_) => panic!("pre-retention snapshot stays readable"),
    };
    assert_eq!(total, 1);
    assert_eq!(entries.len(), 1);
    assert!(matches!(run_query(&opts), Err(QueryError::BadArg)));
    drop(writer);
    let _ = fs::remove_dir_all(&dir);
}
