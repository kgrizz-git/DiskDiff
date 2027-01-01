//! Folder total tests: counting basis, partial marking and selection caps.

use super::*;
use crate::scan::{scan_with_folders, ScanOptions};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

fn entry(path: &str, kind: Kind, size: u64) -> Entry {
    Entry {
        path: path.as_bytes().to_vec(),
        dev: 1,
        ino: 1,
        clone_id: 0,
        kind,
        nlink: 1,
        size_logical: size,
        size_ondisk: size,
        birth_ns: 0,
        mtime_ns: 0,
        ctime_ns: 0,
        dataless: false,
        sparse: false,
        mount_point: false,
    }
}

fn by_path(tree: &FolderTree) -> HashMap<String, (u64, u64, bool)> {
    tree.folders()
        .chain([tree.root_total()])
        .map(|f| {
            (
                String::from_utf8(f.entry.path).unwrap(),
                (f.entry.size_logical, f.entry.size_ondisk, f.partial),
            )
        })
        .collect()
}

#[test]
fn shared_groups_count_once_per_folder() {
    let tree = Mutex::new(FolderTree::new(b"/r".to_vec()));
    let mut seen = Seen::default();
    let (a, b, deep) = {
        let mut t = tree.lock().unwrap();
        let a = t.add(0, &entry("/r/a", Kind::Dir, 0), false, false);
        let b = t.add(0, &entry("/r/b", Kind::Dir, 0), false, false);
        (
            a,
            b,
            t.add(a, &entry("/r/a/deep", Kind::Dir, 0), false, false),
        )
    };
    for id in [0, a, b, deep] {
        let mut sums = DirSums::new(&tree, id);
        sums.complete = true;
        if id == b {
            sums.add(&entry("/r/b/plain", Kind::File, 7));
        }
    }
    // One inode with three names: twice below /r/a, once in /r/b.
    let link = Entry {
        nlink: 3,
        ino: 9,
        ..entry("/x", Kind::File, 100)
    };
    assert_eq!(seen.record(&link, Some(a)), (true, true));
    assert_eq!(seen.record(&link, Some(deep)), (false, true));
    assert_eq!(seen.record(&link, Some(b)), (false, true));
    // Two clones with distinct inodes, both in /r/b.
    for ino in [20, 21] {
        let clone = Entry {
            clone_id: 5,
            ino,
            ..entry("/y", Kind::File, 1000)
        };
        assert_eq!(seen.record(&clone, Some(b)), (true, ino == 20));
    }
    let mut tree = tree.into_inner().unwrap();
    tree.finish(&mut seen);
    let t = by_path(&tree);
    assert_eq!(t["/r/a/deep"], (100, 100, false));
    assert_eq!(t["/r/a"], (100, 100, false));
    assert_eq!(t["/r/b"], (1107, 1107, false));
    // The parent holds the link group once, not twice.
    assert_eq!(t["/r"], (1107, 1107, false));
}

#[test]
fn partial_marks_only_the_affected_branch() {
    let tree = Mutex::new(FolderTree::new(b"/".to_vec()));
    let (ok, bad, mount) = {
        let mut t = tree.lock().unwrap();
        (
            t.add(0, &entry("/ok", Kind::Dir, 0), false, false),
            t.add(0, &entry("/bad", Kind::Dir, 0), false, false),
            t.add(0, &entry("/mnt", Kind::Dir, 0), false, true),
        )
    };
    assert_ne!(bad, mount);
    for id in [0, ok] {
        DirSums::new(&tree, id).complete = true;
    }
    let mut tree = tree.into_inner().unwrap();
    tree.finish(&mut Seen::default());
    let t = by_path(&tree);
    assert!(!t["/ok"].2);
    assert!(t["/bad"].2, "never read");
    assert!(t["/mnt"].2, "its contents were not read");
    assert!(t["/"].2);
}

#[test]
fn a_mounted_volume_is_out_of_scope_for_its_parent() {
    let tree = Mutex::new(FolderTree::new(b"/Volumes".to_vec()));
    let drive = entry("/Volumes/usb", Kind::Dir, 0);
    tree.lock().unwrap().add(0, &drive, false, true);
    DirSums::new(&tree, 0).complete = true;
    let mut tree = tree.into_inner().unwrap();
    tree.finish(&mut Seen::default());
    let t = by_path(&tree);
    assert_eq!(t["/Volumes/usb"], (0, 0, true));
    assert_eq!(t["/Volumes"], (0, 0, false));
}

/// A directory read without clone IDs files an inode by its links alone.
#[test]
fn link_and_clone_groups_of_one_inode_are_merged() {
    let mut tree = FolderTree::new(b"/r".to_vec());
    let plain = tree.add(0, &entry("/r/plain", Kind::Dir, 0), false, false);
    let bulk = tree.add(0, &entry("/r/bulk", Kind::Dir, 0), false, false);
    let other = tree.add(0, &entry("/r/other", Kind::Dir, 0), false, false);
    let file = |ino, nlink, clone_id| Entry {
        ino,
        nlink,
        clone_id,
        ..entry("/x", Kind::File, 100)
    };
    let mut seen = Seen::default();
    seen.record(&file(1, 2, 0), Some(plain));
    seen.record(&file(2, 1, 5), Some(bulk));
    seen.record(&file(1, 2, 5), Some(bulk));
    // The replaced group stays reachable through the inode.
    seen.record(&file(1, 2, 0), Some(plain));
    tree.finish(&mut seen);
    let t = by_path(&tree);
    for folder in ["/r", "/r/plain", "/r/bulk"] {
        assert_eq!(t[folder].0, 100, "{folder}");
    }
    let shared = |id| tree.total(id).shared;
    assert!(shared(0) && shared(plain) && shared(bulk) && !shared(other));
}

#[test]
fn private_folders_are_not_listed_but_mark_their_parent() {
    let tree = Mutex::new(FolderTree::new(b"/Users".to_vec()));
    let bob = tree
        .lock()
        .unwrap()
        .add(0, &entry("/Users/bob", Kind::Dir, 0), true, false);
    DirSums::new(&tree, 0).complete = true;
    {
        let mut sums = DirSums::new(&tree, bob);
        sums.complete = true;
        sums.withheld = true;
    }
    let mut tree = tree.into_inner().unwrap();
    tree.finish(&mut Seen::default());
    assert_eq!(tree.folders().count(), 0);
    assert!(tree.root_total().partial);
}

#[test]
fn top_folders_unions_size_and_recency() {
    let mut tree = FolderTree::new(b"/r".to_vec());
    for (name, birth) in [("old", 1), ("mid", 2), ("new", 3)] {
        let mut e = entry(&format!("/r/{name}"), Kind::Dir, 0);
        e.birth_ns = birth;
        tree.add(0, &e, false, false);
    }
    tree.nodes[1].ondisk = 50;
    let names = |limit| -> Vec<String> {
        tree.top_folders(limit)
            .into_iter()
            .map(|f| String::from_utf8(f.entry.path).unwrap())
            .collect()
    };
    assert_eq!(names(1), ["/r/old", "/r/new"]);
    assert_eq!(names(10), ["/r/old", "/r/mid", "/r/new"]);
    assert_eq!(tree.visible_count(), 3);
}

#[test]
fn visible_count_sees_folders_the_union_left_out() {
    let mut tree = FolderTree::new(b"/r".to_vec());
    // Largest and newest are the same two folders, so the union has length 2
    // even though a third folder was left out.
    for (name, birth, size) in [("small", 1, 1), ("mid", 2, 50), ("big", 3, 100)] {
        let mut e = entry(&format!("/r/{name}"), Kind::Dir, 0);
        e.birth_ns = birth;
        tree.add(0, &e, false, false);
        let id = tree.nodes.len() - 1;
        tree.nodes[id].ondisk = size;
    }
    assert_eq!(tree.top_folders(2).len(), 2);
    assert_eq!(tree.visible_count(), 3);
}

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tmp/engine-tests")
        .join(format!("folders-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

fn walk(dir: &Path, cancel: bool, skip: Option<PathBuf>) -> HashMap<String, (u64, u64, bool)> {
    let opts = ScanOptions {
        root: dir.to_path_buf(),
        threads: 4,
        prune_mounts: true,
        slow_threshold_ms: 0,
    };
    // Cancel up front: a small tree can be fully read before a mid-scan cancel.
    let flag = Arc::new(AtomicBool::new(cancel));
    let skip = Arc::new(Mutex::new(HashSet::from_iter(skip)));
    let (_, tree) = scan_with_folders(&opts, flag, skip, |_| {});
    by_path(&tree)
}

#[test]
fn walked_totals_match_the_tree() {
    let dir = scratch("walk");
    let at = |p: &str| dir.join(p);
    let key = |p: &str| at(p).to_str().unwrap().to_string();
    fs::create_dir_all(at("a/b")).unwrap();
    fs::create_dir_all(at("c/empty")).unwrap();
    fs::write(at("a/one"), vec![1u8; 10_000]).unwrap();
    fs::write(at("a/b/two"), vec![1u8; 20_000]).unwrap();
    fs::hard_link(at("a/one"), at("c/one-link")).unwrap();
    let t = walk(&dir, false, None);
    assert_eq!(t[&key("a/b")].0, 20_000);
    assert_eq!(t[&key("a")].0, 30_000);
    assert_eq!(
        t[&key("c")].0,
        10_000,
        "a link counts in full in its folder"
    );
    assert_eq!(t[&key("c/empty")], (0, 0, false));
    let root = t[dir.to_str().unwrap()];
    assert_eq!(root.0, 30_000, "and once in the common parent");
    assert!(root.1 >= 28_000 && !root.2);

    // A skipped folder is a lower bound, and so is everything above it.
    let t = walk(&dir, false, Some(at("a/b")));
    assert_eq!(t[&key("a/b")], (0, 0, true));
    assert_eq!((t[&key("a")].0, t[&key("a")].2), (10_000, true));
    assert!(!t[&key("c")].2);

    // A folder the cancelled scan never read is not claimed as exact.
    assert!(walk(&dir, true, None)[dir.to_str().unwrap()].2);
    fs::remove_dir_all(&dir).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn walked_clones_count_once_per_folder() {
    let dir = scratch("clones");
    fs::create_dir_all(dir.join("x")).unwrap();
    fs::create_dir_all(dir.join("y")).unwrap();
    fs::write(dir.join("x/orig"), vec![7u8; 1 << 20]).unwrap();
    for to in ["x/copy", "y/copy"] {
        let status = std::process::Command::new("/bin/cp")
            .arg("-c")
            .arg(dir.join("x/orig"))
            .arg(dir.join(to))
            .status()
            .unwrap();
        assert!(status.success());
    }
    let t = walk(&dir, false, None);
    for folder in [dir.join("x"), dir.join("y"), dir.clone()] {
        assert_eq!(t[folder.to_str().unwrap()], (1 << 20, 1 << 20, false));
    }
    fs::remove_dir_all(&dir).unwrap();
}

fn shared(ino: u64, nlink: u64, clone_id: u64) -> Entry {
    Entry {
        ino,
        nlink,
        clone_id,
        ..entry("/r/f", Kind::File, 10)
    }
}

#[test]
fn a_restored_later_sighting_counts_when_the_first_is_gone() {
    let mut seen = Seen::default();
    // The second name of a hardlink, and the second file of a clone pair.
    seen.replay(&shared(1, 2, 0), None, false, true);
    seen.replay(&shared(2, 1, 7), None, true, false);
    // Two later names of one removed file still count once.
    seen.replay(&shared(3, 3, 0), None, false, true);
    seen.replay(&shared(3, 3, 0), None, false, true);
    assert_eq!(
        seen.claim_orphans(),
        Orphaned {
            ondisk: 20,
            deduped: 30,
            links: 2,
        }
    );
    assert_eq!(seen.claim_orphans(), Orphaned::default());
}

#[test]
fn a_first_sighting_the_walk_saw_again_is_not_counted_twice() {
    let mut seen = Seen::default();
    seen.replay(&shared(1, 2, 0), None, false, true);
    seen.replay(&shared(2, 1, 7), None, true, false);
    assert_eq!(seen.record(&shared(1, 2, 0), None), (true, true));
    assert_eq!(seen.record(&shared(4, 1, 7), None), (true, true));
    assert_eq!(seen.claim_orphans(), Orphaned::default());
}

#[test]
fn mixed_clone_id_orphan_counts_when_first_link_is_gone() {
    let mut seen = Seen::default();
    // The first inode sighting had no clone ID and was in a removed folder.
    // The surviving name was first to report the clone but did not add bytes.
    seen.replay(&shared(1, 2, 7), None, false, true);
    seen.replay(&shared(2, 1, 7), None, true, false);
    assert_eq!(
        seen.claim_orphans(),
        Orphaned {
            ondisk: 10,
            deduped: 10,
            links: 1,
        }
    );
    assert_eq!(seen.claim_orphans(), Orphaned::default());
}

#[test]
fn mixed_clone_id_with_counted_link_does_not_add_bytes() {
    let mut seen = Seen::default();
    seen.replay(&shared(1, 2, 0), None, true, true);
    seen.replay(&shared(1, 2, 7), None, false, true);
    seen.replay(&shared(2, 1, 7), None, true, false);
    assert_eq!(seen.claim_orphans(), Orphaned::default());
}

#[test]
fn mixed_clone_id_after_first_link_is_seen_again_has_no_orphan() {
    let mut seen = Seen::default();
    seen.replay(&shared(1, 2, 7), None, false, true);
    assert_eq!(seen.record(&shared(1, 2, 0), None), (true, true));
    assert_eq!(seen.claim_orphans(), Orphaned::default());
}
