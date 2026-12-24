//! Trash measurement tests.

use super::*;
use std::fs;

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tmp/engine-tests")
        .join(format!("measure-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

fn run(paths: &[PathBuf]) -> (Vec<DiskMeasure>, DiskMeasure) {
    let raw: Vec<Vec<u8>> = paths
        .iter()
        .map(|p| p.as_os_str().as_bytes().to_vec())
        .collect();
    measure(&raw)
}

#[test]
fn selection_counts_shared_and_nested_content_once() {
    let dir = scratch("shared");
    let (a, b) = (dir.join("a"), dir.join("b"));
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    fs::write(a.join("big"), vec![1u8; 40_000]).unwrap();
    fs::write(a.join("own"), vec![1u8; 5_000]).unwrap();
    fs::hard_link(a.join("big"), b.join("big-link")).unwrap();

    let (items, total) = run(&[a.clone(), b.clone(), a.join("own")]);
    assert_eq!(items[0].logical, 45_000);
    assert_eq!(items[1].logical, 40_000);
    assert_eq!(items[2].logical, 5_000);
    assert_eq!(total.logical, 45_000);
    assert!(total.ondisk > 0 && total.ondisk < items[0].ondisk + items[1].ondisk);
    assert_eq!((items[0].shared, items[2].shared), (1, 0));
    assert_eq!(total.partial, 0);

    // Directly selected links share their group with folders too.
    let (_, total) = run(&[b.join("big-link"), a]);
    assert_eq!(total.logical, 45_000);
    fs::remove_dir_all(&dir).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn directly_selected_clones_count_once() {
    let dir = scratch("clones");
    let (orig, copy) = (dir.join("orig"), dir.join("copy"));
    fs::write(&orig, vec![3u8; 1 << 20]).unwrap();
    let status = std::process::Command::new("/bin/cp")
        .arg("-c")
        .args([&orig, &copy])
        .status()
        .unwrap();
    assert!(status.success());
    let (items, total) = run(&[orig, copy]);
    assert_eq!(items[0].ondisk, 1 << 20);
    assert_eq!(items[1].ondisk, 1 << 20);
    assert_eq!((total.logical, total.ondisk), (1 << 20, 1 << 20));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn symlinks_are_not_followed_and_missing_paths_are_partial() {
    let dir = scratch("links");
    let target = dir.join("target");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("f"), vec![1u8; 50_000]).unwrap();
    let link = dir.join("link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let (items, total) = run(&[link, dir.join("gone")]);
    assert!(items[0].logical < 1_000);
    assert_eq!((items[0].partial, items[1].partial), (0, 1));
    assert_eq!(total.partial, 1);
    fs::remove_dir_all(&dir).unwrap();
}
