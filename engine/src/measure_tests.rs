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
    let added = |items: &[DiskMeasure]| items.iter().map(|i| i.added_ondisk).collect::<Vec<_>>();
    assert_eq!(added(&items), [items[0].ondisk, 0, 0]);
    assert_eq!(total.added_ondisk, total.ondisk);

    // The same items count the same bytes with the nested one first.
    let (own, big) = (a.join("own"), a.join("big"));
    let (items, again) = run(&[own.clone(), b.clone(), a.clone()]);
    assert_eq!(again, total);
    assert_eq!(added(&items), [items[0].ondisk, items[1].ondisk, 0]);

    // Repeated paths count once but still get a result each.
    let (items, total) = run(&[own.clone(), own, big]);
    assert_eq!(items[0].logical, items[1].logical);
    assert_eq!((items[1].added_ondisk, total.logical), (0, 45_000));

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
    let check = || {
        let (items, total) = run(&[orig.clone(), copy.clone()]);
        assert_eq!((items[0].ondisk, items[1].ondisk), (1 << 20, 1 << 20));
        assert_eq!((total.logical, total.ondisk), (1 << 20, 1 << 20));
        assert_eq!((total.shared, total.partial), (1, 0));
    };
    check();
    // Clones are recognized in a folder that may be entered but not listed.
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o300)).unwrap();
    check();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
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
    let (items, total) = run(&[link.clone(), dir.join("gone")]);
    assert!(items[0].logical < 1_000);
    assert_eq!((items[0].partial, items[1].partial), (0, 1));
    assert_eq!(total.partial, 1);

    // The link's target is not part of it, so a path through it counts.
    let (items, total) = run(&[link.clone(), link.join("f")]);
    assert_eq!(items[1].logical, 50_000);
    assert_eq!(total.logical, items[0].logical + 50_000);
    fs::remove_dir_all(&dir).unwrap();
}
