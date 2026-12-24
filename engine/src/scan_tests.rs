//! Walker tests (kept out of scan.rs for the file-size policy).

use super::*;

#[test]
fn other_users_paths_are_hidden_from_details() {
    use crate::rules::is_other_users_path;
    let home = b"/Users/alice";
    assert!(is_other_users_path(b"/Users/bob", home));
    assert!(is_other_users_path(b"/Users/bob/Public/file.txt", home));
    assert!(is_other_users_path(
        b"/System/Volumes/Data/Users/bob/file",
        home
    ));
    assert!(!is_other_users_path(
        b"/System/Volumes/Data/Users/alice/file",
        home
    ));
    assert!(!is_other_users_path(b"/Users/alice/Documents/a", home));
    assert!(!is_other_users_path(b"/Users", home));
    assert!(!is_other_users_path(b"/Volumes/Ext/file", home));
    assert!(is_other_users_path(
        b"/System/Volumes/Data/private/var/root/file",
        home
    ));
    assert!(is_other_users_path(b"/Users/Shared", home));
    assert!(is_other_users_path(b"/private/var/root/a", home));
    assert!(is_other_users_path(b"/var/root", home));
}

#[test]
fn mount_pruning_decision() {
    let mut mounts = HashSet::new();
    mounts.insert((7u64, 42u64));
    // The authoritative mount-status flag prunes even when dev matches.
    assert!(should_prune(true, true, 1, 1, 2, &mounts));
    // Device change (firmlink-free mount) prunes.
    assert!(should_prune(true, false, 2, 1, 3, &mounts));
    // Same-device mount root identity prunes.
    assert!(should_prune(true, false, 7, 7, 42, &mounts));
    // A firmlink (same device, unknown identity) is walked.
    assert!(!should_prune(true, false, 1, 1, 9, &mounts));
    // Disabled pruning crosses everything.
    assert!(!should_prune(false, true, 2, 1, 3, &mounts));
}

#[test]
fn skip_set_prunes_a_subtree() {
    use std::sync::atomic::AtomicBool;
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tmp/engine-tests")
        .join(format!("skip-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("keep")).unwrap();
    fs::create_dir_all(dir.join("drop")).unwrap();
    fs::write(dir.join("keep/a"), b"x").unwrap();
    fs::write(dir.join("drop/b"), b"x").unwrap();
    let skip = Arc::new(Mutex::new(HashSet::from([dir.join("drop")])));
    let opts = ScanOptions {
        root: dir.clone(),
        threads: 2,
        prune_mounts: true,
        slow_threshold_ms: 0,
    };
    let stats = scan_with_skip(&opts, Arc::new(AtomicBool::new(false)), skip, |_e| {});
    assert!(stats.skipped_dirs >= 1);
    // keep, keep/a and the drop directory itself; nothing below drop.
    assert_eq!(stats.entries, 3);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn skip_set_does_not_prune_prefix_sibling() {
    use std::sync::atomic::AtomicBool;
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tmp/engine-tests")
        .join(format!("skip-sibling-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("Docs")).unwrap();
    fs::create_dir_all(dir.join("Documents")).unwrap();
    fs::write(dir.join("Docs/a"), b"x").unwrap();
    fs::write(dir.join("Documents/b"), b"x").unwrap();
    let skip = Arc::new(Mutex::new(HashSet::from([dir.join("Docs")])));
    let opts = ScanOptions {
        root: dir.clone(),
        threads: 2,
        prune_mounts: true,
        slow_threshold_ms: 0,
    };
    let stats = scan_with_skip(&opts, Arc::new(AtomicBool::new(false)), skip, |_e| {});
    assert!(stats.skipped_dirs >= 1);
    // Docs and Documents plus Documents/b; nothing below Docs.
    assert_eq!(stats.entries, 3);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn skipping_an_active_directory_counts_once() {
    use std::sync::atomic::AtomicBool;
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tmp/engine-tests")
        .join(format!("skip-active-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    for i in 0..4000 {
        fs::write(dir.join(format!("f{i}")), b"x").unwrap();
    }
    let skip = Arc::new(Mutex::new(HashSet::new()));
    let skip_in_cb = Arc::clone(&skip);
    let root = dir.clone();
    let mut seen = 0u64;
    let opts = ScanOptions {
        root: dir.clone(),
        threads: 2,
        prune_mounts: true,
        slow_threshold_ms: 0,
    };
    let stats = scan_with_skip(&opts, Arc::new(AtomicBool::new(false)), skip, move |_e| {
        seen += 1;
        if seen == 1 {
            skip_in_cb.lock().unwrap().insert(root.clone());
        }
    });
    assert_eq!(stats.skipped_dirs, 1, "one skip, counted once");
    assert!(stats.entries < 4000, "the rest of the directory is skipped");
    fs::remove_dir_all(&dir).unwrap();
}
