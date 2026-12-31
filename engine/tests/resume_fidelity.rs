//! A resumed scan must store what an uninterrupted scan of the same tree
//! stores: rows, per-folder totals, rollups, and both size totals.

mod common;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;

use common::*;
use diskscan::db::Store;
use diskscan::resume::ResumeError;

fn clone_file(from: &Path, to: &Path) {
    let status = Command::new("cp")
        .arg("-c")
        .arg(from)
        .arg(to)
        .status()
        .unwrap();
    assert!(status.success(), "clonefile");
}

/// Shared files that cross the boundary between the finished `done` tree and
/// the unfinished `held` tree: hardlinks and clones, below and above the floor,
/// and AppleDouble files.
fn shared_tree(root: &Path) {
    let done = root.join("done");
    let held = root.join("held");
    fs::create_dir_all(done.join("sub")).unwrap();
    fs::create_dir_all(held.join("nested")).unwrap();

    write(&root.join("top.txt"), 100);
    write(&done.join("plain"), 3_000);
    write(&done.join("sub/deep"), 200_000);

    write(&done.join("small"), 5_000);
    fs::hard_link(done.join("small"), held.join("small-link")).unwrap();
    write(&done.join("big"), 64 * 1024);
    fs::hard_link(done.join("big"), held.join("big-link")).unwrap();

    write(&done.join("clone-small"), 6_000);
    clone_file(&done.join("clone-small"), &held.join("clone-small"));
    write(&done.join("clone-big"), 80 * 1024);
    clone_file(&done.join("clone-big"), &held.join("clone-big"));
    // Two clones inside one folder, and one in a finished subfolder.
    clone_file(&done.join("clone-big"), &done.join("sub/clone-big"));
    clone_file(&done.join("clone-big"), &done.join("clone-big-again"));

    write(&done.join("._meta"), 4_096);
    fs::hard_link(done.join("._meta"), held.join("._meta")).unwrap();
    write(&done.join("._large"), 32 * 1024);

    write(&held.join("own"), 7_000);
    write(&held.join("nested/leaf"), 90 * 1024);
}

/// Interrupt inside `held/nested`, so `held` has flushed rows but no mark.
fn interrupt_in_held(root: &Path, db: &Path) -> i64 {
    interrupt(
        root,
        db,
        &root.join("held/nested"),
        &[completed("done"), discovered("nested")],
    )
}

#[test]
fn shared_files_keep_every_folder_total() {
    let dir = Scratch::new("fidelity-shared");
    let root = dir.0.join("tree");
    shared_tree(&root);
    let db = dir.0.join("index.db");
    let run = interrupt_in_held(&root, &db);
    assert_eq!(count(&db, &completed("held")), 0);

    let resumed = resume(&root, &db, run).expect("resume");
    let full_db = dir.0.join("full.db");
    let (full, full_run) = full_scan(&root, &full_db);
    assert_same_scan(&resumed, &db, run, &full, &full_db, full_run);
    assert_eq!(folder_flags(&db, run), folder_flags(&full_db, full_run));
}

#[test]
fn a_deleted_unfinished_directory_leaves_nothing_behind() {
    let dir = Scratch::new("fidelity-deleted");
    let root = dir.0.join("tree");
    shared_tree(&root);
    let db = dir.0.join("index.db");
    let run = interrupt_in_held(&root, &db);
    let flushed = "select count(*) from entries where path like '%/held/%'";
    assert!(count(&db, flushed) > 0, "held rows were not checkpointed");

    fs::remove_dir_all(root.join("held")).unwrap();
    let resumed = resume(&root, &db, run).expect("resume");
    assert_eq!(count(&db, flushed), 0);
    let full_db = dir.0.join("full.db");
    let (full, full_run) = full_scan(&root, &full_db);
    assert_same_scan(&resumed, &db, run, &full, &full_db, full_run);
}

#[test]
fn an_unfinished_directory_replaced_by_a_symlink_is_not_followed() {
    let dir = Scratch::new("fidelity-symlink");
    let root = dir.0.join("tree");
    shared_tree(&root);
    let db = dir.0.join("index.db");
    let run = interrupt_in_held(&root, &db);

    fs::remove_dir_all(root.join("held")).unwrap();
    symlink(root.join("done"), root.join("held")).unwrap();
    let resumed = resume(&root, &db, run).expect("resume");
    assert_eq!(
        count(
            &db,
            "select count(*) from entries where path like '%/held/%'"
        ),
        0
    );
    let full_db = dir.0.join("full.db");
    let (full, full_run) = full_scan(&root, &full_db);
    assert_same_scan(&resumed, &db, run, &full, &full_db, full_run);
}

#[test]
fn a_rollup_regains_bytes_whose_first_sighting_was_removed() {
    let dir = Scratch::new("fidelity-rollup");
    let root = dir.0.join("tree");
    // One thread lists directories in the order the root returns them. The
    // first one owns the shared file's bytes, and it is the one removed.
    fs::create_dir_all(&root).unwrap();
    fs::create_dir(root.join("one")).unwrap();
    fs::create_dir(root.join("two")).unwrap();
    let order: Vec<_> = fs::read_dir(&root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    let (gone, kept) = (order[0].clone(), order[1].clone());
    fs::create_dir(gone.join("nested")).unwrap();
    write(&gone.join("small"), 5_000);
    fs::hard_link(gone.join("small"), kept.join("small")).unwrap();
    write(&kept.join("own"), 100);
    // An older month in the same folder. The bytes must not move into it.
    let touched = Command::new("touch")
        .args(["-t", "202001150000"])
        .arg(kept.join("own"))
        .status()
        .unwrap();
    assert!(touched.success());
    let db = dir.0.join("index.db");
    let kept_name = kept.file_name().unwrap().to_str().unwrap();
    let run = interrupt_with(1, &root, &db, &gone.join("nested"), &[completed(kept_name)]);
    let kept_bytes = format!(
        "select sum(total_ondisk) from small_file_rollups where parent_path like '%/{kept_name}'"
    );
    assert_eq!(
        count(&db, &kept_bytes),
        4_096,
        "the removed folder counted the shared file first"
    );

    fs::remove_dir_all(&gone).unwrap();
    let resumed = resume(&root, &db, run).expect("resume");
    assert_eq!(count(&db, &kept_bytes), 4_096 + 8_192);
    let old_month = format!("{kept_bytes} and created_bucket like '2020-%'");
    assert_eq!(count(&db, &old_month), 4_096);
    let full_db = dir.0.join("full.db");
    let (full, full_run) = full_scan(&root, &full_db);
    assert_same_scan(&resumed, &db, run, &full, &full_db, full_run);
}

#[test]
fn every_identity_mismatch_refuses_and_keeps_the_checkpoint() {
    let dir = Scratch::new("fidelity-identity");
    let root = dir.0.join("tree");
    shared_tree(&root);
    let db = dir.0.join("index.db");
    let run = interrupt_in_held(&root, &db);
    let conn = rusqlite::Connection::open(&db).unwrap();
    let manifest = || -> String {
        conn.query_row(
            "select resume_json from scan_runs where id=?1",
            [run],
            |r| r.get(0),
        )
        .unwrap()
    };
    let original = manifest();
    let set = |text: &str| {
        conn.execute(
            "update scan_runs set resume_json=?2 where id=?1",
            rusqlite::params![run, text],
        )
        .unwrap();
    };
    for field in [
        "root_hex",
        "container_id",
        "root_dev",
        "volume_uuid",
        "engine_version",
        "floor_bytes",
        "prune_mounts",
    ] {
        let changed = with_other_value(&original, field);
        assert_ne!(changed, original, "{field}");
        set(&changed);
        assert_eq!(
            resume(&root, &db, run).err(),
            Some(ResumeError::Refused),
            "{field}"
        );
        assert_eq!(manifest(), changed, "{field} changed the checkpoint");
        assert_eq!(
            count(
                &db,
                "select count(*) from scan_runs where status='cancelled'"
            ),
            1,
            "{field}"
        );
    }
    set(&original);
    assert!(resume(&root, &db, run).expect("resume").complete);
}

#[test]
fn a_lost_store_secret_makes_the_checkpoint_unusable() {
    let dir = Scratch::new("fidelity-secret");
    let root = dir.0.join("tree");
    shared_tree(&root);
    let db = dir.0.join("index.db");
    let run = interrupt_in_held(&root, &db);
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute("delete from cp_secret", [])
        .unwrap();
    assert_eq!(
        resume(&root, &db, run).err(),
        Some(ResumeError::NotResumable)
    );
    assert!(!Store::open(&db).unwrap().checkpoint_usable(run).unwrap());
}

#[test]
fn a_changed_withheld_mount_count_rewalks_the_directory() {
    let dir = Scratch::new("fidelity-mount-count");
    let root = dir.0.join("tree");
    shared_tree(&root);
    let db = dir.0.join("index.db");
    let run = interrupt_in_held(&root, &db);
    // What a mount that has since gone from below `done` would have stored.
    let changed = rusqlite::Connection::open(&db)
        .unwrap()
        .execute(
            "update cp_withheld_agg set mount_boundaries=1
             where path like cast('%/done' as blob)",
            [],
        )
        .unwrap();
    assert_eq!(changed, 1);
    let resumed = resume(&root, &db, run).expect("resume");
    assert_eq!(resumed.mount_boundaries, 0);
    let full_db = dir.0.join("full.db");
    let (full, full_run) = full_scan(&root, &full_db);
    assert_same_scan(&resumed, &db, run, &full, &full_db, full_run);
}

/// The manifest with one identity field replaced by a different value.
fn with_other_value(manifest: &str, field: &str) -> String {
    let key = format!("\"{field}\":");
    let start = manifest.find(&key).expect(field) + key.len();
    let end = start + manifest[start..].find([',', '}']).expect(field);
    let value = &manifest[start..end];
    let other = if field == "root_hex" {
        "\"2f\"".to_string()
    } else if value.starts_with('"') {
        "\"other\"".to_string()
    } else if value == "true" {
        "false".to_string()
    } else {
        format!("{value}1")
    };
    format!("{}{other}{}", &manifest[..start], &manifest[end..])
}
