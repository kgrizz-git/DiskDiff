//! Alias-root privacy: other-user details stay hidden through scan, persist,
//! and saved query. Scratch lives under the repo `tmp/` directory.

use std::ffi::{c_void, CString};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use diskscan::scan::{scan, ScanOptions};
use diskscan::{
    diskscan_query_entries, diskscan_scan_free, diskscan_scan_start, diskscan_scan_wait, DiskEntry,
    DiskOptions, DiskQueryOptions, DiskStats,
};

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tmp/engine-tests")
        .join(format!("privacy-int-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn opts(root: &Path) -> ScanOptions {
    ScanOptions {
        root: root.to_path_buf(),
        threads: 2,
        prune_mounts: true,
        slow_threshold_ms: 0,
    }
}

fn collect_scan(root: &Path) -> (diskscan::scan::ScanStats, Vec<Vec<u8>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let out = Arc::clone(&seen);
    let stats = scan(&opts(root), Arc::new(AtomicBool::new(false)), move |e| {
        out.lock().unwrap().push(e.path.clone());
    });
    let paths = seen.lock().unwrap().clone();
    (stats, paths)
}

fn contains_bytes(paths: &[Vec<u8>], needle: &[u8]) -> bool {
    paths
        .iter()
        .any(|p| p.windows(needle.len()).any(|w| w == needle))
}

extern "C" fn ignore_cb(_: *const DiskEntry, _: usize, _: *mut c_void) -> i32 {
    0
}

#[derive(Default)]
struct Rows(Vec<Vec<u8>>);

extern "C" fn on_row(entries: *const DiskEntry, n: usize, user: *mut c_void) -> i32 {
    let rows = unsafe { &mut *(user as *mut Rows) };
    for i in 0..n {
        let e = unsafe { &*entries.add(i) };
        let path = if e.path_len == 0 || e.path.is_null() {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(e.path as *const u8, e.path_len as usize) }.to_vec()
        };
        rows.0.push(path);
    }
    0
}

fn persist_scan(root: &Path, db: &Path) -> DiskStats {
    let root_c = CString::new(root.to_str().unwrap()).unwrap();
    let db_c = CString::new(db.to_str().unwrap()).unwrap();
    let container = CString::new("privacy").unwrap();
    let o = DiskOptions {
        root: root_c.as_ptr(),
        threads: 2,
        prune_mounts: 1,
        db_path: db_c.as_ptr(),
        container_id: container.as_ptr(),
        floor_bytes: 1,
        full_keep: 2,
        tail_cap: 3,
    };
    let mut handle = std::ptr::null_mut();
    assert_eq!(
        unsafe { diskscan_scan_start(&o, Some(ignore_cb), std::ptr::null_mut(), &mut handle) },
        0
    );
    let mut stats = DiskStats::default();
    assert_eq!(unsafe { diskscan_scan_wait(handle, &mut stats) }, 0);
    unsafe { diskscan_scan_free(handle) };
    stats
}

fn query_paths(db: &Path, root: &str, snap: u64) -> (Vec<Vec<u8>>, u64, i32) {
    let db_c = CString::new(db.to_str().unwrap()).unwrap();
    let root_c = CString::new(root).unwrap();
    let opts = DiskQueryOptions {
        db_path: db_c.as_ptr(),
        root: root_c.as_ptr(),
        snapshot_id: snap,
        show_metadata: 1,
        show_likely_junk: 1,
        ..DiskQueryOptions::default()
    };
    let mut ctx = Rows::default();
    let mut total = 0u64;
    let rc = unsafe {
        diskscan_query_entries(
            &opts,
            Some(on_row),
            &mut ctx as *mut Rows as *mut c_void,
            &mut total,
        )
    };
    (ctx.0, total, rc)
}

struct SharedFixture {
    dir: PathBuf,
}

impl SharedFixture {
    fn create(tag: &str, locked: bool) -> Self {
        let shared = Path::new("/Users/Shared");
        let pid = std::process::id();
        let fixture = (0..)
            .find_map(|attempt| {
                let candidate = shared.join(format!("DiskDiffPrivacy-{tag}-{pid}-{attempt}"));
                match fs::create_dir(&candidate) {
                    Ok(()) => Some(Self { dir: candidate }),
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => None,
                    Err(err) => panic!("create {}: {err}", candidate.display()),
                }
            })
            .unwrap();
        let dir = &fixture.dir;
        fs::write(dir.join("secret.txt"), b"hidden").unwrap();
        if locked {
            fs::create_dir(dir.join("locked")).unwrap();
            let mut perms = fs::metadata(dir.join("locked")).unwrap().permissions();
            perms.set_mode(0o000);
            fs::set_permissions(dir.join("locked"), perms).unwrap();
        }
        fixture
    }
}

impl Drop for SharedFixture {
    fn drop(&mut self) {
        let locked = self.dir.join("locked");
        if locked.exists() {
            if let Ok(meta) = fs::metadata(&locked) {
                let mut perms = meta.permissions();
                perms.set_mode(0o755);
                let _ = fs::set_permissions(&locked, perms);
            }
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn direct_shared_scan_hides_details_but_counts() {
    let fixture = SharedFixture::create("direct", true);
    let (stats, paths) = collect_scan(&fixture.dir);
    assert!(stats.entries > 0, "aggregates still count Shared entries");
    assert!(
        paths.is_empty(),
        "direct Shared details must stay hidden: {paths:?}"
    );
    assert!(
        stats.issues.is_empty(),
        "Shared issue samples must stay hidden: {:?}",
        stats.issues
    );
}

#[test]
fn symlink_root_onto_shared_hides_callback_issues_persist_and_query() {
    let fixture = SharedFixture::create("alias", true);
    let work = scratch("shared-alias");
    let alias = work.join("alias");
    std::os::unix::fs::symlink(&fixture.dir, &alias).unwrap();

    let (stats, paths) = collect_scan(&alias);
    assert!(stats.entries > 0, "aggregates still count followed Shared");
    assert!(
        !contains_bytes(&paths, b"secret.txt") && !contains_bytes(&paths, b"/Users/Shared"),
        "alias callback leaked Shared details: {paths:?}"
    );
    assert!(
        stats.issues.is_empty(),
        "alias issue samples leaked: {:?}",
        stats.issues
    );
    fs::remove_dir_all(&work).unwrap();
}

#[test]
fn symlink_root_onto_shared_persist_and_query_omit_details() {
    let fixture = SharedFixture::create("persist", false);
    let work = scratch("shared-persist");
    let alias = work.join("alias");
    std::os::unix::fs::symlink(&fixture.dir, &alias).unwrap();
    let db_dir = scratch("shared-persist-db");
    let db = db_dir.join("index.sqlite3");
    let persisted = persist_scan(&alias, &db);
    assert_eq!(persisted.persisted, 1, "readable Shared alias should seal");
    let (rows, total, rc) = query_paths(&db, alias.to_str().unwrap(), persisted.snapshot_id);
    assert_eq!(rc, 0);
    assert_eq!(total, 0);
    assert!(rows.is_empty(), "saved query leaked {rows:?}");
    fs::remove_dir_all(&work).unwrap();
    fs::remove_dir_all(&db_dir).unwrap();
}

#[test]
fn current_user_alias_streams_raw_alias_paths() {
    let work = scratch("home-alias");
    let real = work.join("real");
    fs::create_dir(&real).unwrap();
    fs::write(real.join("note.txt"), b"visible").unwrap();
    let alias = work.join("alias");
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    let (stats, paths) = collect_scan(&alias);
    assert!(stats.entries >= 1);
    let alias_bytes = alias.as_os_str().as_encoded_bytes();
    assert!(
        paths.iter().any(|p| p.starts_with(alias_bytes)),
        "current-user alias must stream raw alias paths: {paths:?}"
    );
    fs::remove_dir_all(&work).unwrap();
}

#[test]
fn unresolvable_root_hides_scan_details_and_saved_query() {
    let missing_parent = scratch("missing-parent");
    let missing = missing_parent.join("does-not-exist");
    let seen = Arc::new(AtomicU64::new(0));
    let count = Arc::clone(&seen);
    let stats = scan(
        &opts(&missing),
        Arc::new(AtomicBool::new(false)),
        move |_e| {
            count.fetch_add(1, Ordering::Relaxed);
        },
    );
    assert_eq!(seen.load(Ordering::Relaxed), 0);
    assert!(
        stats.issues.is_empty(),
        "unresolvable root must hide issue details: {:?}",
        stats.issues
    );

    let work = scratch("unresolvable-query");
    fs::write(work.join("keep.txt"), b"abc").unwrap();
    let db_dir = scratch("unresolvable-query-db");
    let db = db_dir.join("index.sqlite3");
    let persisted = persist_scan(&work, &db);
    assert_eq!(persisted.persisted, 1);
    let gone = work.join("no-such-query-root");
    let (rows, total, rc) = query_paths(&db, gone.to_str().unwrap(), persisted.snapshot_id);
    assert_eq!(rc, 0);
    assert_eq!(total, 0);
    assert!(rows.is_empty());
    fs::remove_dir_all(&work).unwrap();
    fs::remove_dir_all(&db_dir).unwrap();
    fs::remove_dir_all(&missing_parent).unwrap();
}

#[test]
fn mapping_boundary_does_not_treat_prefix_sibling_as_child() {
    let work = scratch("boundary");
    fs::create_dir(work.join("a")).unwrap();
    fs::write(work.join("a").join("in-a.txt"), b"a").unwrap();
    fs::create_dir(work.join("ab")).unwrap();
    fs::write(work.join("ab").join("in-ab.txt"), b"b").unwrap();
    let (stats, paths) = collect_scan(&work.join("a"));
    assert!(stats.entries >= 1);
    assert!(paths.iter().any(|p| p.ends_with(b"in-a.txt")));
    assert!(!paths.iter().any(|p| p.ends_with(b"in-ab.txt")));
    fs::remove_dir_all(&work).unwrap();
}
