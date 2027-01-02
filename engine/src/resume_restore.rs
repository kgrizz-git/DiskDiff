//! Rebuild the folder tree, shared-file set, and counters before a resumed walk.
//!
//! Counters come from rows that survived payload deletion. Completed and
//! user-skipped directories are counted here because the resumed listing
//! does not count them again. Unfinished directories are left out, because
//! the resumed listing rediscovers them. Directory sizes stay zero, matching
//! the scan. Folder nodes receive own bytes only.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use crate::db::resume_store::StoredDir;
use crate::db::{CheckpointIdentity, Store, WithheldDelta};
use crate::entry::{Entry, Kind};
use crate::folder_totals::{FolderTree, Seen};
use crate::rawpath::parent as parent_of;
use crate::resume::ResumeError;
use crate::scan::ScanStats;
use crate::scan_drive::ResumeSeed;

/// Restore tree, seen-set, counters, and issues from the rows resume kept.
#[allow(clippy::too_many_arguments)]
pub(crate) fn restore_seed(
    store: &Store,
    snapshot_id: i64,
    run_id: i64,
    root: &[u8],
    floor: u64,
    dirs: &[StoredDir],
    identities: &[CheckpointIdentity],
    skipped: u64,
) -> Result<ResumeSeed, ResumeError> {
    let mut tree = FolderTree::new(root.to_vec());
    let mounts = store
        .stored_mounts(run_id)
        .map_err(|_| ResumeError::Store)?;
    let entries = store
        .snapshot_entries(snapshot_id)
        .map_err(|_| ResumeError::Store)?;
    restore_dirs(&mut tree, root, dirs, &mounts, &entries);
    let deltas = store
        .stored_deltas(run_id)
        .map_err(|_| ResumeError::Store)?;
    let subfloor = store
        .stored_subfloor(run_id)
        .map_err(|_| ResumeError::Store)?;
    let rollups = store
        .rollup_file_counts(snapshot_id)
        .map_err(|_| ResumeError::Store)?;
    let issues = store
        .stored_issues(run_id)
        .map_err(|_| ResumeError::Store)?;
    let kept = kept_set(dirs);
    let mut stats = ScanStats {
        skipped_dirs: skipped,
        ..ScanStats::default()
    };
    let mut own: HashMap<Vec<u8>, (u64, u64)> = HashMap::new();
    count_kept_dirs(&mut stats, root, dirs);
    count_kept_mounts(&mut stats, dirs, &mounts, &kept);
    count_entries(&mut stats, &mut own, &entries, &kept);
    count_subfloor(&mut stats, &mut own, &subfloor, &rollups, identities, floor);
    let mut seen = Seen::default();
    replay_identities(&mut seen, &tree, identities, &mut stats);
    let hidden = apply_deltas(&mut stats, &deltas);
    apply_own_bytes(&mut tree, dirs, &own, &deltas);
    let root_path = PathBuf::from(OsStr::from_bytes(root));
    let dev = std::fs::metadata(&root_path)
        .map(|m| {
            use std::os::unix::fs::MetadataExt;
            m.dev()
        })
        .unwrap_or(0);
    Ok(ResumeSeed {
        tree,
        seen,
        stats,
        queued: vec![(root_path, dev, FolderTree::ROOT)],
        issues,
        hidden_logical: hidden,
    })
}

fn kept_set(dirs: &[StoredDir]) -> HashMap<Vec<u8>, ()> {
    dirs.iter()
        .filter(|d| d.state == "completed" || d.state == "skipped")
        .map(|d| (d.path.clone(), ()))
        .collect()
}

fn restore_dirs(
    tree: &mut FolderTree,
    root: &[u8],
    dirs: &[StoredDir],
    mounts: &[crate::db::MountRow],
    entries: &[Entry],
) {
    let mount_paths: HashSet<&[u8]> = mounts.iter().map(|m| m.path.as_slice()).collect();
    // A kept directory is not listed again, so its times come from its row.
    let stamps: HashMap<&[u8], &Entry> = entries
        .iter()
        .filter(|e| e.kind == Kind::Dir)
        .map(|e| (e.path.as_slice(), e))
        .collect();
    let mut ordered = dirs.to_vec();
    ordered.sort_by_key(|d| d.path.len());
    for dir in ordered {
        if dir.path == root {
            continue;
        }
        ensure_ancestors(tree, root, &dir.path);
        let parent_path = parent_of(&dir.path);
        let parent = tree.id_of(parent_path).unwrap_or(FolderTree::ROOT);
        let mut entry = dir_entry(&dir);
        if let Some(stored) = stamps.get(dir.path.as_slice()) {
            entry.birth_ns = stored.birth_ns;
            entry.mtime_ns = stored.mtime_ns;
            entry.ctime_ns = stored.ctime_ns;
            entry.nlink = stored.nlink;
            entry.dataless = stored.dataless;
        }
        let mount_point = mount_paths.contains(dir.path.as_slice());
        tree.add_or_reuse(parent, &entry, false, mount_point);
    }
}

fn ensure_ancestors(tree: &mut FolderTree, root: &[u8], path: &[u8]) {
    let mut parent = parent_of(path).to_vec();
    let mut missing = Vec::new();
    while parent != root && !parent.is_empty() && tree.id_of(&parent).is_none() {
        if parent_of(&parent) == parent.as_slice() {
            break;
        }
        missing.push(parent.clone());
        parent = parent_of(&parent).to_vec();
    }
    for ancestor in missing.into_iter().rev() {
        let parent_path = parent_of(&ancestor);
        let parent_id = tree.id_of(parent_path).unwrap_or(FolderTree::ROOT);
        let entry = Entry {
            path: ancestor,
            kind: Kind::Dir,
            ..blank_entry()
        };
        let id = tree.add_or_reuse(parent_id, &entry, false, false);
        tree.mark_partial(id);
    }
}

fn count_kept_dirs(stats: &mut ScanStats, root: &[u8], dirs: &[StoredDir]) {
    for dir in dirs {
        if dir.path != root && (dir.state == "completed" || dir.state == "skipped") {
            stats.entries += 1;
            stats.dirs += 1;
        }
    }
}

/// A mount under a kept directory is not listed again, so restore counts it.
fn count_kept_mounts(
    stats: &mut ScanStats,
    dirs: &[StoredDir],
    mounts: &[crate::db::MountRow],
    kept: &HashMap<Vec<u8>, ()>,
) {
    let mount_paths: HashSet<&[u8]> = mounts.iter().map(|m| m.path.as_slice()).collect();
    for dir in dirs {
        if dir.state == "completed" || dir.state == "skipped" {
            continue;
        }
        if !mount_paths.contains(dir.path.as_slice()) {
            continue;
        }
        if kept.contains_key(parent_of(&dir.path)) {
            stats.entries += 1;
            stats.dirs += 1;
        }
    }
}

fn count_entries(
    stats: &mut ScanStats,
    own: &mut HashMap<Vec<u8>, (u64, u64)>,
    entries: &[Entry],
    kept: &HashMap<Vec<u8>, ()>,
) {
    for entry in entries {
        if entry.kind == Kind::Dir {
            continue;
        }
        let parent = parent_of(&entry.path).to_vec();
        // Root children and unfinished-directory children are deleted before
        // this rebuild. A leftover row outside a kept directory is rediscovered.
        if !kept.contains_key(&parent) {
            continue;
        }
        if entry.kind == Kind::File && (entry.nlink > 1 || entry.clone_id != 0) {
            continue;
        }
        add_visible(stats, entry);
        let slot = own.entry(parent).or_insert((0, 0));
        slot.0 += entry.size_logical;
        slot.1 += entry.size_ondisk;
    }
}

fn count_subfloor(
    stats: &mut ScanStats,
    own: &mut HashMap<Vec<u8>, (u64, u64)>,
    subfloor: &[crate::db::SubfloorSum],
    rollups: &[(String, i64)],
    identities: &[CheckpointIdentity],
    floor: u64,
) {
    let counts: HashMap<&str, i64> = rollups.iter().map(|(p, n)| (p.as_str(), *n)).collect();
    // Shared small files are counted from their identity rows instead.
    let mut shared_small: HashMap<&[u8], i64> = HashMap::new();
    for id in identities {
        let small = !id.withheld
            && (id.logical as u64) < floor
            && !apple_double(id.raw_path.as_deref().unwrap_or(&[]));
        if let Some(folder) = id.ancestor_path.as_deref().filter(|_| small) {
            *shared_small.entry(folder).or_insert(0) += 1;
        }
    }
    for sum in subfloor {
        stats.logical_bytes += sum.logical as u64;
        stats.ondisk_bytes += sum.ondisk as u64;
        stats.ondisk_deduped += sum.ondisk as u64;
        let slot = own.entry(sum.path.clone()).or_insert((0, 0));
        slot.0 += sum.logical as u64;
        slot.1 += sum.ondisk as u64;
        let encoded = crate::writer::encode_path(&sum.path);
        let rolled = counts.get(encoded.as_str()).copied().unwrap_or(0);
        let shared_small = shared_small.get(sum.path.as_slice()).copied().unwrap_or(0);
        let files = (rolled - shared_small).max(0) as u64;
        stats.files += files;
        stats.entries += files;
    }
}

fn replay_identities(
    seen: &mut Seen,
    tree: &FolderTree,
    identities: &[CheckpointIdentity],
    stats: &mut ScanStats,
) {
    for id in identities {
        let entry = Entry {
            path: id.raw_path.clone().unwrap_or_default(),
            dev: id.dev as u64,
            ino: id.ino as u64,
            clone_id: id.clone_id as u64,
            kind: Kind::File,
            nlink: id.nlink as u64,
            size_logical: id.logical as u64,
            size_ondisk: id.ondisk as u64,
            ..blank_entry()
        };
        let folder = if id.withheld {
            None
        } else {
            id.ancestor_path.as_deref().and_then(|p| tree.id_of(p))
        };
        seen.replay(&entry, folder, id.scan_first_inode, id.scan_first_clone);
        // The walk counts a private duplicate link too, and the orphan pass
        // subtracts it again if it turns out to be the only sighting left.
        if !id.scan_first_inode {
            stats.hardlinks_deduped += 1;
        }
        if id.withheld {
            continue;
        }
        stats.entries += 1;
        stats.files += 1;
        stats.logical_bytes += id.logical as u64;
        if id.scan_first_inode {
            stats.ondisk_bytes += id.ondisk as u64;
        }
        if id.scan_first_inode && id.scan_first_clone {
            stats.ondisk_deduped += id.ondisk as u64;
        }
    }
}

fn apply_deltas(stats: &mut ScanStats, deltas: &[WithheldDelta]) -> i64 {
    let mut hidden = 0;
    for delta in deltas {
        hidden += delta.hidden_logical;
        stats.logical_bytes += delta.hidden_logical as u64;
        stats.ondisk_bytes += delta.du_ondisk as u64;
        stats.ondisk_deduped += delta.dedup_ondisk as u64;
        stats.files += delta.hidden_files as u64;
        stats.dirs += delta.hidden_dirs as u64;
        stats.symlinks += delta.hidden_symlinks as u64;
        stats.other += delta.hidden_others as u64;
        stats.entries +=
            (delta.hidden_files + delta.hidden_dirs + delta.hidden_symlinks + delta.hidden_others)
                as u64;
        stats.unreadable += delta.unreadable_count as u64;
        stats.slow_dirs += delta.slow_count as u64;
        stats.mount_boundaries += delta.mount_boundaries as u64;
    }
    hidden
}

fn apply_own_bytes(
    tree: &mut FolderTree,
    dirs: &[StoredDir],
    own: &HashMap<Vec<u8>, (u64, u64)>,
    deltas: &[WithheldDelta],
) {
    let by_path = deltas_by_path(deltas);
    for dir in dirs {
        // A skip can land mid-listing. Those flushed rows stay, so the
        // skipped node keeps the bytes the interrupted scan already counted.
        if dir.state != "completed" && dir.state != "skipped" {
            continue;
        }
        let Some(id) = tree.id_of(&dir.path) else {
            continue;
        };
        let (logical, ondisk) = own.get(&dir.path).copied().unwrap_or((0, 0));
        tree.set_own(id, logical, ondisk, false);
        // A live scan marks the folder partial for a withheld file, symlink,
        // or other entry, including a zero-byte one. A withheld directory
        // alone does not. Match that rule so a resumed seal agrees.
        let withheld = by_path.get(dir.path.as_slice()).is_some_and(|delta| {
            delta.hidden_logical != 0
                || delta.hidden_files != 0
                || delta.hidden_symlinks != 0
                || delta.hidden_others != 0
                || delta.unreadable_count != 0
        });
        if dir.state != "completed" || withheld {
            tree.mark_partial(id);
        }
    }
}

fn add_visible(stats: &mut ScanStats, entry: &Entry) {
    stats.entries += 1;
    stats.logical_bytes += entry.size_logical;
    stats.ondisk_bytes += entry.size_ondisk;
    stats.ondisk_deduped += entry.size_ondisk;
    match entry.kind {
        Kind::File => stats.files += 1,
        Kind::Dir => stats.dirs += 1,
        Kind::Symlink => stats.symlinks += 1,
        Kind::Other => stats.other += 1,
    }
}

fn dir_entry(dir: &StoredDir) -> Entry {
    Entry {
        path: dir.path.clone(),
        dev: dir.dev.unwrap_or(0) as u64,
        ino: dir.ino.unwrap_or(0) as u64,
        kind: Kind::Dir,
        ..blank_entry()
    }
}

fn blank_entry() -> Entry {
    Entry {
        path: Vec::new(),
        dev: 0,
        ino: 0,
        clone_id: 0,
        kind: Kind::Other,
        nlink: 0,
        size_logical: 0,
        size_ondisk: 0,
        birth_ns: 0,
        mtime_ns: 0,
        ctime_ns: 0,
        dataless: false,
        sparse: false,
        mount_point: false,
    }
}

fn apple_double(path: &[u8]) -> bool {
    path.rsplit(|b| *b == b'/')
        .next()
        .is_some_and(|name| name.starts_with(b"._"))
}

fn deltas_by_path(deltas: &[WithheldDelta]) -> HashMap<&[u8], &WithheldDelta> {
    deltas.iter().map(|d| (d.path.as_slice(), d)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A private second name whose visible first name was removed must leave
    /// the duplicate count at zero, not wrap it.
    #[test]
    fn a_private_duplicate_link_left_alone_counts_no_duplicate() {
        let identity = CheckpointIdentity {
            seq: 1,
            dev: 1,
            ino: 2,
            nlink: 2,
            clone_id: 0,
            logical: 5,
            ondisk: 4096,
            scan_first_inode: false,
            scan_first_clone: true,
            writer_first_inode: false,
            writer_first_clone: true,
            raw_path: None,
            ancestor_path: None,
            withheld: true,
        };
        let mut seen = Seen::default();
        let mut stats = ScanStats::default();
        let tree = FolderTree::new(b"/root".to_vec());
        replay_identities(&mut seen, &tree, &[identity], &mut stats);
        assert_eq!(stats.hardlinks_deduped, 1);
        assert_eq!((stats.files, stats.ondisk_bytes), (0, 0));

        let orphaned = seen.claim_orphans();
        assert_eq!(stats.hardlinks_deduped.checked_sub(orphaned.links), Some(0));
        assert_eq!(orphaned.ondisk, 4096);
    }
}
