//! Integration tests for the scan engine (walker).
//!
//! The C ABI tests live in abi_integration.rs.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use diskscan::scan::{scan, ScanOptions};

fn scratch(name: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tmp/engine-tests")
        .join(format!(
            "{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn opts(root: &std::path::Path, threads: usize) -> ScanOptions {
    ScanOptions {
        root: root.to_path_buf(),
        threads,
        prune_mounts: true,
        slow_threshold_ms: 0,
    }
}

#[test]
fn counts_tree_and_dedupes_hardlinks_exactly() {
    let dir = scratch("tree");
    fs::write(dir.join("a.bin"), vec![0u8; 1 << 20]).unwrap();
    fs::write(dir.join("b.bin"), vec![0u8; 8192]).unwrap();
    fs::create_dir(dir.join("sub")).unwrap();
    fs::write(dir.join("sub/c.bin"), vec![0u8; 1234]).unwrap();
    fs::hard_link(dir.join("a.bin"), dir.join("a-link.bin")).unwrap();
    std::os::unix::fs::symlink(dir.join("a.bin"), dir.join("a-sym")).unwrap();

    let stats = scan(&opts(&dir, 4), Arc::new(AtomicBool::new(false)), |_e| {});
    assert_eq!(stats.entries, 6); // a, b, sub, sub/c, a-link, a-sym
    assert_eq!(stats.files, 4);
    assert_eq!(stats.dirs, 1);
    assert_eq!(stats.symlinks, 1);
    assert_eq!(stats.hardlinks_deduped, 1);
    // Both totals count the hardlinked inode once (as du does); there are no
    // clones here, so they agree.
    assert_eq!(stats.ondisk_bytes, stats.ondisk_deduped);
    assert!(stats.complete);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn does_not_follow_symlinked_directories() {
    let dir = scratch("symdir");
    let target = dir.join("target");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("inside"), b"x").unwrap();
    std::os::unix::fs::symlink(&target, dir.join("link")).unwrap();

    let stats = scan(&opts(&dir, 2), Arc::new(AtomicBool::new(false)), |_e| {});
    // target + inside + link = 3; following the symlink would double-count.
    assert_eq!(stats.entries, 3);
    assert_eq!(stats.symlinks, 1);
    assert_eq!(stats.dirs, 1);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn unreadable_directory_is_reported_and_incomplete() {
    let dir = scratch("unreadable");
    let locked = dir.join("locked");
    fs::create_dir(&locked).unwrap();
    fs::write(locked.join("hidden"), b"x").unwrap();
    let mut perms = fs::metadata(&locked).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o000);
    fs::set_permissions(&locked, perms).unwrap();

    let stats = scan(&opts(&dir, 2), Arc::new(AtomicBool::new(false)), |_e| {});
    assert!(stats.unreadable > 0);
    assert!(!stats.complete);
    assert!(
        stats
            .issues
            .iter()
            .any(|issue| issue.path.ends_with("locked")),
        "unreadable path must be recorded: {:?}",
        stats.issues
    );

    let mut perms = fs::metadata(&locked).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    fs::set_permissions(&locked, perms).unwrap();
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn cancels_from_callback_in_nested_tree() {
    let dir = scratch("cancel-nested");
    for d in 0..40 {
        let sub = dir.join(format!("d{d}"));
        fs::create_dir(&sub).unwrap();
        for f in 0..30 {
            fs::write(sub.join(format!("f{f}")), b"x").unwrap();
        }
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let c = Arc::clone(&cancel);
    let seen = Arc::new(AtomicU64::new(0));
    let s = Arc::clone(&seen);
    // 4 workers + nested dirs: exercises the condvar path the old code could deadlock on.
    let stats = scan(&opts(&dir, 4), cancel, move |_e| {
        if s.fetch_add(1, Ordering::Relaxed) + 1 >= 5 {
            c.store(true, Ordering::Relaxed);
        }
    });
    assert!(stats.cancelled);
    assert!(!stats.complete);
    assert!(seen.load(Ordering::Relaxed) < 40 * 30);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn panicking_callback_does_not_hang() {
    let dir = scratch("panic");
    for i in 0..50 {
        fs::write(dir.join(format!("f{i}")), b"x").unwrap();
    }
    // The panic unwinds through a worker; the scan must still return and
    // report itself as incomplete.
    let stats = scan(&opts(&dir, 4), Arc::new(AtomicBool::new(false)), |_e| {
        panic!("boom")
    });
    assert!(!stats.complete);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn symlinked_root_is_followed() {
    let dir = scratch("symlink-root");
    fs::create_dir_all(dir.join("real/sub")).unwrap();
    fs::write(dir.join("real/sub/f"), b"x").unwrap();
    let link = dir.join("link");
    std::os::unix::fs::symlink(dir.join("real"), &link).unwrap();
    let stats = scan(&opts(&link, 2), Arc::new(AtomicBool::new(false)), |_e| {});
    assert!(stats.entries >= 2, "{stats:?}");
    assert!(stats.complete);
    fs::remove_dir_all(&dir).unwrap();
}
