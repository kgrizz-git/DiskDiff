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

    // A missing item marks the total before and after its folder.
    let gone = dir.join("gone");
    for paths in [[dir.clone(), gone.clone()], [gone, dir.clone()]] {
        assert_eq!(run(&paths).1.partial, 1, "{paths:?}");
    }

    // The link's target is not part of it, so a path through it counts.
    let (items, total) = run(&[link.clone(), link.join("f")]);
    assert_eq!(items[1].logical, 50_000);
    assert_eq!(total.logical, items[0].logical + 50_000);

    // A path through a link belongs to the folder that really holds it,
    // whether that is inside the selected folder or outside it.
    let holder = dir.join("holder");
    fs::create_dir(&holder).unwrap();
    let out = holder.join("out");
    std::os::unix::fs::symlink(&target, &out).unwrap();
    let small = run(std::slice::from_ref(&holder)).1.logical;
    let all = run(std::slice::from_ref(&dir)).1.logical;
    assert!(small < 1_000 && all < 52_000);
    for (folder, via, expected) in [
        (&dir, link.join("f"), all),
        (&target, link.join("f"), 50_000),
        (&holder, out.join("f"), small + 50_000),
    ] {
        for paths in [[folder.clone(), via.clone()], [via, folder.clone()]] {
            assert_eq!(run(&paths).1.logical, expected, "{paths:?}");
        }
    }
    fs::remove_dir_all(&dir).unwrap();
}

/// Each path adds its own bytes unless a selected folder's walk reached it.
#[test]
fn folders_do_not_cover_mounted_volumes_below_them() {
    let sums = |ondisk| Sums {
        ondisk,
        ..Sums::default()
    };
    let [top, sub, mount, deep] = ["/t", "/t/sub", "/t/sub/mnt", "/t/sub/mnt/d"].map(Path::new);
    // The mount is outside `top` and `sub`, and holds `deep`.
    let items = [(top, 100), (sub, 60), (mount, 1_000), (deep, 300)];
    for start in 0..4 {
        for reverse in [false, true] {
            let mut order = items;
            order.rotate_left(start);
            if reverse {
                order.reverse();
            }
            let mut selection = Selection {
                folders: [top, sub, mount, deep].into(),
                mounts: [mount].into(),
                ..Selection::default()
            };
            let added: u64 = order.map(|(p, n)| selection.add(p, &sums(n))).iter().sum();
            assert_eq!((added, selection.total.sizes().1), (1_100, 1_100));
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_walk_reports_the_mounts_it_skipped() {
    let (_, mounts) = walk(Path::new("/System/Volumes"));
    assert!(mounts.contains(&PathBuf::from("/System/Volumes/Data")));
}

/// Other users' files stay out of the callback, and a readable walk is still
/// complete. The measured size must be labeled a lower bound.
#[test]
fn withheld_entries_make_a_measurement_partial() {
    let shared = Path::new("/Users/Shared");
    let pid = std::process::id();
    let dir = (0..)
        .find_map(|attempt| {
            let candidate = shared.join(format!("DiskDiffMeasure-{pid}-{attempt}"));
            match fs::create_dir(&candidate) {
                Ok(()) => Some(candidate),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => None,
                Err(err) => panic!("create {}: {err}", candidate.display()),
            }
        })
        .unwrap();
    let _guard = SharedMeasure(dir.clone());
    fs::write(dir.join("secret.bin"), vec![1u8; 4096]).unwrap();
    let (_, total) = run(std::slice::from_ref(&dir));
    assert_eq!(total.logical, 0, "withheld bytes must not enter the total");
    assert_eq!(total.partial, 1);
}

struct SharedMeasure(PathBuf);

impl Drop for SharedMeasure {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn relative_paths_count_like_absolute_ones() {
    // Tests run in the crate folder, where `src` is a bare relative name.
    let (dir, file) = (PathBuf::from("src"), PathBuf::from("src/measure.rs"));
    let alone = run(std::slice::from_ref(&dir)).1;
    assert!(alone.logical > 0);
    let absolute = dir.canonicalize().unwrap();
    for paths in [
        [dir.clone(), file.clone()],
        [file, dir.clone()],
        [dir.clone(), absolute],
    ] {
        assert_eq!(run(&paths).1.logical, alone.logical, "{paths:?}");
    }
    let above = PathBuf::from("src/..");
    let whole = run(std::slice::from_ref(&above)).1.logical;
    for paths in [[above.clone(), dir.clone()], [dir, above]] {
        assert_eq!(run(&paths).1.logical, whole, "{paths:?}");
    }
}
