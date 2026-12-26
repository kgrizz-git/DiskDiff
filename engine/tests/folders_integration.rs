//! Folder totals through the C ABI: after a scan and in saved queries.

use std::collections::HashMap;
use std::ffi::{c_void, CString};
use std::fs;
use std::path::{Path, PathBuf};

use diskscan::{
    diskscan_measure, diskscan_query_entries, diskscan_scan_cancel, diskscan_scan_folders,
    diskscan_scan_folders_visible, diskscan_scan_free, diskscan_scan_start, diskscan_scan_wait,
    DiskEntry, DiskMeasure, DiskOptions, DiskQueryOptions, DiskStats,
};

type Rows = Vec<(String, u64, u8)>;

extern "C" fn collect(entries: *const DiskEntry, n: usize, user: *mut c_void) -> i32 {
    let rows = unsafe { &mut *(user as *mut Rows) };
    for i in 0..n {
        let e = unsafe { &*entries.add(i) };
        let path = unsafe { std::ffi::CStr::from_ptr(e.path) };
        rows.push((
            path.to_str().unwrap().to_string(),
            e.size_logical,
            e.folder_size,
        ));
    }
    0
}

extern "C" fn abort(_: *const DiskEntry, _: usize, _: *mut c_void) -> i32 {
    1
}

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tmp/engine-tests")
        .join(format!("{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

struct Scan {
    streamed: Rows,
    folders: Rows,
    stats: DiskStats,
}

fn scan(root: &Path, db: &Path) -> Scan {
    let root = CString::new(root.to_str().unwrap()).unwrap();
    let db = CString::new(db.to_str().unwrap()).unwrap();
    let container = CString::new("c1").unwrap();
    let opts = DiskOptions {
        root: root.as_ptr(),
        threads: 2,
        db_path: db.as_ptr(),
        container_id: container.as_ptr(),
        ..DiskOptions::default()
    };
    let mut out = Scan {
        streamed: Vec::new(),
        folders: Vec::new(),
        stats: DiskStats::default(),
    };
    let mut handle = std::ptr::null_mut();
    unsafe {
        let user = &mut out.streamed as *mut Rows as *mut c_void;
        assert_eq!(
            diskscan_scan_start(&opts, Some(collect), user, &mut handle),
            0
        );
        assert_eq!(diskscan_scan_wait(handle, &mut out.stats), 0);
        let user = &mut out.folders as *mut Rows as *mut c_void;
        let mut visible = 0u32;
        assert_eq!(
            diskscan_scan_folders_visible(handle, 0, Some(collect), user, &mut visible),
            0
        );
        assert_eq!(visible as usize, out.folders.len());
        // The shipped four-argument symbol still returns the same rows.
        out.folders.clear();
        assert_eq!(diskscan_scan_folders(handle, 0, Some(collect), user), 0);
        assert_eq!(visible as usize, out.folders.len());
        assert_eq!(
            diskscan_scan_folders_visible(handle, 0, Some(abort), user, std::ptr::null_mut()),
            -1
        );
        assert_eq!(diskscan_scan_folders(handle, 0, None, user), -1);
        diskscan_scan_free(handle);
    }
    out
}

fn query(root: &Path, db: &Path, snapshot: u64, floor: u64, exclude: &str) -> Rows {
    let root = CString::new(root.to_str().unwrap()).unwrap();
    let db = CString::new(db.to_str().unwrap()).unwrap();
    let exclude = CString::new(exclude).unwrap();
    let opts = DiskQueryOptions {
        db_path: db.as_ptr(),
        root: root.as_ptr(),
        snapshot_id: snapshot,
        size_floor: floor,
        size_basis: 1,
        kind_filter: 2,
        show_metadata: 1,
        exclude_hex: exclude.as_ptr(),
        ..DiskQueryOptions::default()
    };
    let mut rows = Rows::new();
    let mut total = 0;
    let user = &mut rows as *mut Rows as *mut c_void;
    assert_eq!(
        unsafe { diskscan_query_entries(&opts, Some(collect), user, &mut total) },
        0
    );
    assert_eq!(total as usize, rows.len());
    rows
}

fn hex(path: &Path) -> String {
    let text = path.to_str().unwrap();
    text.bytes().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn saved_queries_filter_and_sort_folders_by_descendants() {
    let dir = scratch("folder-query");
    let db = scratch("folder-query-db").join("index.sqlite3");
    fs::create_dir_all(dir.join("big/inner")).unwrap();
    fs::create_dir_all(dir.join("small")).unwrap();
    fs::write(dir.join("big/inner/f"), vec![1u8; 90_000]).unwrap();
    fs::write(dir.join("big/g"), vec![1u8; 10_000]).unwrap();
    fs::write(dir.join("small/h"), vec![1u8; 500]).unwrap();
    let at = |p: &str| dir.join(p).to_str().unwrap().to_string();

    let out = scan(&dir, &db);
    assert_eq!(out.stats.persisted, 1);
    // Streamed folders carry no size; the finished scan supplies it.
    assert!(out.streamed.iter().all(|r| r.2 == 0));
    let live: HashMap<_, _> = out.folders.iter().map(|r| (r.0.clone(), r.1)).collect();
    assert_eq!(live[&at("big")], 100_000);

    let snap = out.stats.snapshot_id;
    let all = query(&dir, &db, snap, 0, "");
    let expected = [
        (at("big"), 100_000, 1),
        (at("big/inner"), 90_000, 1),
        (at("small"), 500, 1),
    ];
    assert_eq!(all, expected);
    assert_eq!(query(&dir, &db, snap, 90_000, "").len(), 1);

    // A trashed subtree disappears and leaves its ancestors' totals.
    let inner = hex(&dir.join("big/inner"));
    let gone = format!("{inner} 90000 90000 0");
    let expected = [(at("big"), 10_000, 1), (at("small"), 500, 1)];
    assert_eq!(query(&dir, &db, snap, 0, &gone), expected);
    // Shared content may still exist elsewhere: a lower bound remains.
    let gone = format!("{inner} 90000 90000 1");
    assert_eq!(query(&dir, &db, snap, 0, &gone)[0], (at("big"), 10_000, 2));

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(db.parent().unwrap());
}

#[test]
fn shared_content_is_flagged_and_old_schemas_stay_readable() {
    let dir = scratch("folder-shared");
    let db = scratch("folder-shared-db").join("index.sqlite3");
    fs::create_dir_all(dir.join("links")).unwrap();
    fs::create_dir_all(dir.join("plain")).unwrap();
    fs::write(dir.join("links/a"), vec![1u8; 2_000]).unwrap();
    fs::hard_link(dir.join("links/a"), dir.join("links/b")).unwrap();
    fs::write(dir.join("plain/c"), vec![1u8; 1_000]).unwrap();
    let at = |p: &str| dir.join(p).to_str().unwrap().to_string();
    let out = scan(&dir, &db);
    let snap = out.stats.snapshot_id;
    let expected = [(at("links"), 2_000, 1 | 4), (at("plain"), 1_000, 1)];
    assert!(expected.iter().all(|row| out.folders.contains(row)));
    assert_eq!(query(&dir, &db, snap, 0, ""), expected);
    // Uncertainty is added without losing the shared mark.
    let gone = format!("{} 500 500 1", hex(&dir.join("links/a")));
    assert_eq!(
        query(&dir, &db, snap, 0, &gone)[0],
        (at("links"), 1_500, 2 | 4)
    );

    // Queries never migrate, so a v6 database has no folder columns.
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch(
            "alter table entries drop column folder_logical;
             alter table entries drop column folder_ondisk;
             alter table entries drop column folder_partial;
             pragma user_version = 6;",
        )
        .unwrap();
    let old = query(&dir, &db, snap, 0, "");
    assert_eq!(old.len(), 2);
    assert!(old.iter().all(|r| (r.1, r.2) == (0, 0)));

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(db.parent().unwrap());
}

#[test]
fn incomplete_scans_still_return_folder_totals() {
    use std::os::unix::fs::PermissionsExt;
    if unsafe { geteuid() } == 0 {
        return; // root reads everything
    }
    let dir = scratch("folder-partial");
    let db = scratch("folder-partial-db").join("index.sqlite3");
    fs::create_dir_all(dir.join("open")).unwrap();
    fs::create_dir_all(dir.join("mixed/locked")).unwrap();
    fs::write(dir.join("open/f"), vec![1u8; 3_000]).unwrap();
    fs::write(dir.join("mixed/g"), vec![1u8; 4_000]).unwrap();
    let locked = dir.join("mixed/locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let out = scan(&dir, &db);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!((out.stats.complete, out.stats.persisted), (0, 0));
    let at = |p: &str| dir.join(p).to_str().unwrap().to_string();
    assert!(out.folders.contains(&(at("open"), 3_000, 1)));
    assert!(out.folders.contains(&(at("mixed"), 4_000, 2)));
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(db.parent().unwrap());
}

extern "C" {
    fn geteuid() -> u32;
}

#[test]
fn bad_arguments_are_rejected() {
    let mut item = DiskMeasure::default();
    let mut total = DiskMeasure::default();
    unsafe {
        let null = std::ptr::null_mut();
        assert_eq!(diskscan_scan_folders(null, 0, Some(abort), null.cast()), -1);
        assert_eq!(
            diskscan_scan_folders_visible(null, 0, Some(abort), null.cast(), null.cast()),
            -1
        );
        assert_eq!(diskscan_scan_cancel(null), -1);
        assert_eq!(
            diskscan_measure(std::ptr::null(), 1, &mut item, &mut total),
            -1
        );
        let paths = [std::ptr::null()];
        assert_eq!(
            diskscan_measure(paths.as_ptr(), 1, &mut item, &mut total),
            -1
        );
        let here = CString::new(env!("CARGO_MANIFEST_DIR")).unwrap();
        let paths = [here.as_ptr()];
        assert_eq!(
            diskscan_measure(paths.as_ptr(), 1, &mut item, &mut total),
            0
        );
        assert!(item.logical > 0 && item == total);
    }
}
