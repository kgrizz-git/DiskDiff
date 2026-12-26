//! Fresh size of a Trash selection (FR-042), read from disk rather than taken
//! from the last scan. Uses the folder-size basis: each hardlink or clone
//! group counts once per item, and once across the whole selection.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use crate::abi_types::DiskMeasure;
use crate::entry::{Entry, Kind};
use crate::scan::{scan_with_folders, ScanOptions};

type GroupKey = (bool, u64, u64);

#[derive(Default)]
struct Sums {
    logical: u64,
    ondisk: u64,
    groups: HashMap<GroupKey, (u64, u64)>,
    /// Sum over `groups`.
    grouped: (u64, u64),
    partial: bool,
}

impl Sums {
    fn add(&mut self, e: &Entry) {
        if e.kind == Kind::Dir {
            return;
        }
        // All hardlinks of a cloned inode share its clone ID, so the clone
        // group already covers them.
        let key = if e.kind != Kind::File {
            None
        } else if e.clone_id != 0 {
            Some((true, e.dev, e.clone_id))
        } else if e.nlink > 1 {
            Some((false, e.dev, e.ino))
        } else {
            None
        };
        match key {
            Some(key) => self.add_group(key, (e.size_logical, e.size_ondisk)),
            None => {
                self.logical = self.logical.saturating_add(e.size_logical);
                self.ondisk = self.ondisk.saturating_add(e.size_ondisk);
            }
        }
    }

    fn add_group(&mut self, key: GroupKey, size: (u64, u64)) {
        let g = self.groups.entry(key).or_default();
        let grown = (g.0.max(size.0), g.1.max(size.1));
        self.grouped.0 = self.grouped.0.saturating_add(grown.0 - g.0);
        self.grouped.1 = self.grouped.1.saturating_add(grown.1 - g.1);
        *g = grown;
    }

    /// Add `other`, with `own` as its unshared bytes not counted before.
    fn merge(&mut self, other: &Sums, own: (u64, u64)) {
        self.logical = self.logical.saturating_add(own.0);
        self.ondisk = self.ondisk.saturating_add(own.1);
        self.partial |= other.partial;
        for (key, size) in &other.groups {
            self.add_group(*key, *size);
        }
    }

    /// (logical, on-disk) with every shared group counted once.
    fn sizes(&self) -> (u64, u64) {
        (
            self.logical.saturating_add(self.grouped.0),
            self.ondisk.saturating_add(self.grouped.1),
        )
    }

    fn result(&self, added_ondisk: u64) -> DiskMeasure {
        let (logical, ondisk) = self.sizes();
        DiskMeasure {
            logical,
            ondisk,
            added_ondisk,
            partial: self.partial.into(),
            shared: (!self.groups.is_empty()).into(),
        }
    }
}

/// One selected folder, plus the mount points its walk did not enter.
fn walk(dir: &Path) -> (Sums, Vec<PathBuf>) {
    let sums = Arc::new(Mutex::new(Sums::default()));
    let sink = Arc::clone(&sums);
    let opts = ScanOptions {
        root: dir.to_path_buf(),
        threads: 4,
        prune_mounts: true,
        slow_threshold_ms: 0,
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let (stats, folders) = scan_with_folders(&opts, cancel, Arc::default(), move |e| {
        sink.lock().unwrap_or_else(|p| p.into_inner()).add(e);
    });
    let mut out = std::mem::take(&mut *sums.lock().unwrap_or_else(|p| p.into_inner()));
    // Privacy withholding drops entries from the callback and leaves
    // `stats.complete` true when every directory was readable. The folder
    // tree already marks those missing bytes, so the total stays a lower bound.
    out.partial = !stats.complete || folders.root_total().partial;
    let mounts = folders
        .mount_points()
        .map(|p| PathBuf::from(OsStr::from_bytes(&p)))
        .collect();
    (out, mounts)
}

/// One selected non-folder.
#[cfg(target_os = "macos")]
fn single(path: &Path, _md: &std::fs::Metadata) -> Sums {
    let mut one = Sums::default();
    match crate::bulk::read_one(path) {
        Ok(e) => one.add(&e),
        // lstat has no clone ID, so its size could count a clone twice. Leave
        // the item out: the total stays a true lower bound.
        Err(_) => one.partial = true,
    }
    one
}

#[cfg(not(target_os = "macos"))]
fn single(path: &Path, md: &std::fs::Metadata) -> Sums {
    let mut one = Sums::default();
    one.add(&Entry::from_metadata(path, md));
    one
}

/// The selection so far. Every path counts once, inside the outermost
/// selected folder whose walk reaches it, whichever of the two comes first.
#[derive(Default)]
struct Selection<'a> {
    folders: HashSet<&'a Path>,
    /// Mount points that the walks of selected folders did not enter.
    mounts: HashSet<&'a Path>,
    done: HashSet<&'a Path>,
    /// Unshared bytes already counted below a folder that comes later.
    counted_below: HashMap<&'a Path, (u64, u64)>,
    total: Sums,
}

impl<'a> Selection<'a> {
    /// The selected folders whose walks include `path`. A walk stops at mount
    /// points, so folders above one do not.
    fn covering(&self, path: &'a Path) -> Vec<&'a Path> {
        let mut found = Vec::new();
        if self.mounts.contains(path) {
            return found;
        }
        for above in path.ancestors().skip(1) {
            if self.folders.contains(above) {
                found.push(above);
            }
            if self.mounts.contains(above) {
                break;
            }
        }
        found
    }

    /// Returns the on-disk bytes `path` adds to the selection.
    fn add(&mut self, path: &'a Path, sums: &Sums) -> u64 {
        // An incomplete item marks the total even when its bytes do not count
        // again, so the mark does not depend on the order.
        self.total.partial |= sums.partial;
        let above = self.covering(path);
        if !self.done.insert(path) || above.iter().any(|a| self.done.contains(a)) {
            return 0;
        }
        let below = self.counted_below.get(path).copied().unwrap_or_default();
        let own = (
            sums.logical.saturating_sub(below.0),
            sums.ondisk.saturating_sub(below.1),
        );
        for folder in above {
            let below = self.counted_below.entry(folder).or_default();
            *below = (below.0.saturating_add(own.0), below.1.saturating_add(own.1));
        }
        let before = self.total.sizes().1;
        self.total.merge(sums, own);
        self.total.sizes().1.saturating_sub(before)
    }
}

/// `path` with symlinks above its last component resolved, so that one item
/// has one path. The item itself is never followed.
fn located(path: &Path) -> PathBuf {
    match (path.parent(), path.file_name()) {
        // A bare name has an empty parent, which cannot be canonicalized.
        (Some(parent), Some(name)) => match Path::new(".").join(parent).canonicalize() {
            Ok(parent) => parent.join(name),
            Err(_) => path.to_path_buf(),
        },
        // "/", "." and "..", which are never symlinks themselves.
        _ => path.canonicalize().unwrap_or_else(|_| path.to_path_buf()),
    }
}

/// Per-path results plus the total for the whole selection.
pub(crate) fn measure(raw: &[Vec<u8>]) -> (Vec<DiskMeasure>, DiskMeasure) {
    let paths: Vec<PathBuf> = raw
        .iter()
        .map(|p| located(Path::new(OsStr::from_bytes(p))))
        .collect();
    // A selected symlink is moved itself, so it is never followed.
    let metadata: Vec<_> = paths
        .iter()
        .map(|p| std::fs::symlink_metadata(p).ok())
        .collect();
    // Walk everything first: a path's place in the selection depends on where
    // the walks of the folders above it stopped, also when those come later.
    let mut mounts = Vec::new();
    let measured: Vec<Sums> = paths
        .iter()
        .zip(&metadata)
        .map(|(path, md)| match md {
            Some(md) if md.is_dir() => {
                let (sums, skipped) = walk(path);
                mounts.extend(skipped);
                sums
            }
            Some(md) => single(path, md),
            None => Sums {
                partial: true,
                ..Sums::default()
            },
        })
        .collect();
    let mut selection = Selection {
        folders: paths
            .iter()
            .zip(&metadata)
            .filter(|(_, md)| md.as_ref().is_some_and(|m| m.is_dir()))
            .map(|(p, _)| p.as_path())
            .collect(),
        mounts: mounts.iter().map(PathBuf::as_path).collect(),
        ..Selection::default()
    };
    let mut items = Vec::with_capacity(paths.len());
    for (path, sums) in paths.iter().zip(&measured) {
        let added = selection.add(path, sums);
        items.push(sums.result(added));
    }
    let total = selection.total;
    let all = total.sizes().1;
    (items, total.result(all))
}

#[cfg(test)]
#[path = "measure_tests.rs"]
mod tests;
