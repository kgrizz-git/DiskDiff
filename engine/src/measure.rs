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
use crate::scan::{scan, ScanOptions};

type GroupKey = (bool, u64, u64);

#[derive(Default)]
struct Sums {
    logical: u64,
    ondisk: u64,
    groups: HashMap<GroupKey, (u64, u64)>,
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
        *g = (g.0.max(size.0), g.1.max(size.1));
    }

    fn merge(&mut self, other: &Sums) {
        self.logical = self.logical.saturating_add(other.logical);
        self.ondisk = self.ondisk.saturating_add(other.ondisk);
        self.partial |= other.partial;
        for (key, size) in &other.groups {
            self.add_group(*key, *size);
        }
    }

    fn result(&self) -> DiskMeasure {
        let (logical, ondisk) = self
            .groups
            .values()
            .fold((self.logical, self.ondisk), |t, g| {
                (t.0.saturating_add(g.0), t.1.saturating_add(g.1))
            });
        DiskMeasure {
            logical,
            ondisk,
            partial: self.partial.into(),
            shared: (!self.groups.is_empty()).into(),
        }
    }
}

fn walk(dir: &Path) -> Sums {
    let sums = Arc::new(Mutex::new(Sums::default()));
    let sink = Arc::clone(&sums);
    let opts = ScanOptions {
        root: dir.to_path_buf(),
        threads: 4,
        prune_mounts: true,
        slow_threshold_ms: 0,
    };
    let stats = scan(&opts, Arc::new(AtomicBool::new(false)), move |e| {
        sink.lock().unwrap_or_else(|p| p.into_inner()).add(e);
    });
    let mut out = std::mem::take(&mut *sums.lock().unwrap_or_else(|p| p.into_inner()));
    out.partial = !stats.complete;
    out
}

/// Clone IDs come only from a bulk directory read, so look the wanted files up
/// through their parents, stopping once all are found.
#[cfg(target_os = "macos")]
fn bulk_files(files: &[PathBuf]) -> HashMap<PathBuf, Entry> {
    use std::cell::RefCell;

    let mut by_parent: HashMap<&Path, HashSet<&Path>> = HashMap::new();
    for f in files {
        if let Some(parent) = f.parent() {
            by_parent.entry(parent).or_default().insert(f);
        }
    }
    let mut found = HashMap::new();
    let mut buf = Vec::new();
    for (parent, wanted) in by_parent {
        let left = RefCell::new(wanted);
        let stop = || left.borrow().is_empty();
        let cancel = AtomicBool::new(false);
        // Errors are fine here: missing files fall back to lstat.
        let _ = crate::bulk::read_dir(parent, &mut buf, &cancel, &stop, false, |e| {
            let path = Path::new(OsStr::from_bytes(&e.path));
            if left.borrow_mut().remove(path) {
                found.insert(path.to_path_buf(), e);
            }
        });
    }
    found
}

#[cfg(not(target_os = "macos"))]
fn bulk_files(_files: &[PathBuf]) -> HashMap<PathBuf, Entry> {
    HashMap::new()
}

/// Per-path results plus the total for the whole selection.
pub(crate) fn measure(raw: &[Vec<u8>]) -> (Vec<DiskMeasure>, DiskMeasure) {
    let paths: Vec<PathBuf> = raw
        .iter()
        .map(|p| PathBuf::from(OsStr::from_bytes(p)))
        .collect();
    // A selected symlink is moved itself, so it is never followed.
    let metadata: Vec<_> = paths
        .iter()
        .map(|p| std::fs::symlink_metadata(p).ok())
        .collect();
    let files: Vec<PathBuf> = paths
        .iter()
        .zip(&metadata)
        .filter(|(_, md)| md.as_ref().is_some_and(|m| m.is_file()))
        .map(|(p, _)| p.clone())
        .collect();
    let bulk = bulk_files(&files);
    let selected: HashSet<&Path> = paths.iter().map(PathBuf::as_path).collect();
    let mut total = Sums::default();
    let mut items = Vec::with_capacity(paths.len());
    for (path, md) in paths.iter().zip(&metadata) {
        let sums = match md {
            Some(md) if md.is_dir() => walk(path),
            Some(md) => {
                let mut one = Sums::default();
                match bulk.get(path) {
                    Some(e) => one.add(e),
                    None => one.add(&Entry::from_metadata(path, md)),
                }
                one
            }
            None => Sums {
                partial: true,
                ..Sums::default()
            },
        };
        // Items inside another selected folder are already part of it.
        if !path.ancestors().skip(1).any(|a| selected.contains(a)) {
            total.merge(&sums);
        }
        items.push(sums.result());
    }
    (items, total.result())
}

#[cfg(test)]
#[path = "measure_tests.rs"]
mod tests;
