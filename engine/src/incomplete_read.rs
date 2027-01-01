//! Read a checkpointed incomplete snapshot without treating it as complete.
//!
//! Lookup returns the newest usable checkpoint whose root identity still
//! matches. The partial-row read and the folder-total read hide other-user
//! paths and label the result incomplete. Neither read seals the snapshot
//! or makes `diskscan_query_entries` accept it.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::db::resume_store::StoredDir;
use crate::db::{CheckpointIdentity, Store, WithheldDelta};
use crate::entry::{Entry, Kind};
use crate::folder_totals::{FolderTotal, FolderTree, Seen};
use crate::privacy::PrivacyMap;
use crate::rawpath::parent as parent_of;
use crate::util::{home_dir, owner_liveness, OwnerLiveness};
use std::collections::HashSet;

/// One usable incomplete checkpoint.
pub(crate) struct FoundCheckpoint {
    pub run_id: i64,
    pub snapshot_id: i64,
    pub root: Vec<u8>,
    pub status: String,
    pub blocked: bool,
    pub floor_bytes: u64,
    pub prune_mounts: bool,
    pub entries: u64,
    pub logical_bytes: u64,
    pub ondisk_bytes: u64,
    pub unreadable: u64,
    pub skipped_dirs: u64,
}

/// Newest usable checkpoint. `root` limits the search to that stored root.
/// `container` limits the search to that container. A null root returns the
/// newest checkpoint whose identity still matches.
pub(crate) fn lookup(
    db_path: &Path,
    root: Option<&[u8]>,
    container: Option<&str>,
) -> Result<Option<FoundCheckpoint>, ()> {
    let root = root.map(|bytes| {
        crate::rawpath::normalize_root(OsStr::from_bytes(bytes))
            .into_os_string()
            .into_encoded_bytes()
    });
    let root = root.as_deref();
    let store = Store::open(db_path).map_err(|_| ())?;
    let candidates = store.incomplete_checkpoints().map_err(|_| ())?;
    for candidate in candidates {
        let Some(found) = usable_match(&store, candidate, root, container)? else {
            continue;
        };
        return Ok(Some(found));
    }
    Ok(None)
}

fn usable_match(
    store: &Store,
    candidate: crate::db::IncompleteCheckpoint,
    root: Option<&[u8]>,
    container: Option<&str>,
) -> Result<Option<FoundCheckpoint>, ()> {
    if container.is_some_and(|want| want != candidate.container_id) {
        return Ok(None);
    }
    if !store.checkpoint_usable(candidate.run_id).map_err(|_| ())? {
        return Ok(None);
    }
    let Some(manifest) = store
        .checkpoint_manifest(candidate.run_id)
        .map_err(|_| ())?
    else {
        return Ok(None);
    };
    if root.is_some_and(|want| want != manifest.root.as_slice()) {
        return Ok(None);
    }
    if manifest.container_id != candidate.container_id {
        return Ok(None);
    }
    if manifest.engine_version != crate::ENGINE_VERSION {
        return Ok(None);
    }
    let path = PathBuf::from(OsStr::from_bytes(&manifest.root));
    let Some((dev, uuid)) = crate::volume_id::root_identity(&path) else {
        return Ok(None);
    };
    if manifest.root_dev != dev || manifest.volume_uuid != uuid {
        return Ok(None);
    }
    let blocked = candidate.status == "running"
        && owner_liveness(candidate.pid, candidate.started) != OwnerLiveness::Dead;
    Ok(Some(FoundCheckpoint {
        run_id: candidate.run_id,
        snapshot_id: candidate.snapshot_id,
        root: manifest.root,
        status: candidate.status,
        blocked,
        floor_bytes: manifest.floor_bytes,
        prune_mounts: manifest.prune_mounts,
        entries: manifest.counters.entries.max(0) as u64,
        logical_bytes: manifest.counters.logical.max(0) as u64,
        ondisk_bytes: manifest.counters.ondisk.max(0) as u64,
        unreadable: manifest.counters.unreadable.max(0) as u64,
        skipped_dirs: manifest.counters.skipped.max(0) as u64,
    }))
}

/// Visible stored rows for an incomplete checkpoint, with other-user paths
/// removed. A `limit` of 0 gives every row. Otherwise only the `limit` largest
/// and `limit` newest rows that are not directories are read. The second value
/// is the number of rows they were chosen from.
pub(crate) fn partial_rows(
    db_path: &Path,
    run_id: i64,
    limit: u32,
) -> Result<(Vec<Entry>, u64), i32> {
    let store = Store::open(db_path).map_err(|_| -3)?;
    let _read = store.read_transaction().map_err(|_| -3)?;
    let target = incomplete_target(&store, run_id)?;
    let manifest = store
        .checkpoint_manifest(run_id)
        .map_err(|_| -3)?
        .ok_or(-4)?;
    let privacy = PrivacyMap::resolve(&PathBuf::from(OsStr::from_bytes(&manifest.root)));
    let home = home_dir().as_bytes();
    let (mut rows, mut total) = if limit == 0 {
        (store.snapshot_entries(target).map_err(|_| -3)?, 0)
    } else {
        store
            .largest_and_newest_files(target, limit)
            .map_err(|_| -3)?
    };
    rows.retain(|entry| !privacy.hide_details(&entry.path, home));
    if limit == 0 {
        total = rows.len() as u64;
    }
    Ok((rows, total))
}

/// Folder totals recomputed from the checkpoint, labeled by the caller as incomplete.
pub(crate) fn partial_folders(
    db_path: &Path,
    run_id: i64,
    limit: usize,
) -> Result<(Vec<FolderTotal>, usize), i32> {
    let store = Store::open(db_path).map_err(|_| -3)?;
    // A resume may be writing, so every read below has to see the same commit.
    let read = store.read_transaction().map_err(|_| -3)?;
    let snapshot_id = incomplete_target(&store, run_id)?;
    let manifest = store
        .checkpoint_manifest(run_id)
        .map_err(|_| -3)?
        .ok_or(-4)?;
    let dirs = store.stored_dirs(run_id).map_err(|_| -3)?;
    let identities = store.stored_identities(run_id).map_err(|_| -3)?;
    // Only directory rows are kept. The others are summed as they are read, so
    // memory follows the folder count and not the file count.
    let mut dir_rows = Vec::new();
    let mut own = HashMap::new();
    store
        .for_each_entry(snapshot_id, |entry| {
            if entry.kind == Kind::Dir {
                dir_rows.push(entry);
            } else {
                add_own(&mut own, &entry);
            }
        })
        .map_err(|_| -3)?;
    let deltas = store.stored_deltas(run_id).map_err(|_| -3)?;
    let subfloor = store.stored_subfloor(run_id).map_err(|_| -3)?;
    let mounts = store.stored_mounts(run_id).map_err(|_| -3)?;
    drop(read);
    let privacy = PrivacyMap::resolve(&PathBuf::from(OsStr::from_bytes(&manifest.root)));
    let home = home_dir().as_bytes();
    let mut tree = FolderTree::new(manifest.root.clone());
    restore_dirs(
        &mut tree,
        &manifest.root,
        &dirs,
        &mounts,
        &dir_rows,
        &privacy,
        home,
    );
    for sum in &subfloor {
        let slot = own.entry(sum.path.clone()).or_insert((0, 0));
        slot.0 += sum.logical as u64;
        slot.1 += sum.ondisk as u64;
    }
    apply_own(&mut tree, &dirs, &own, &deltas);
    let mut seen = Seen::default();
    replay(&mut seen, &tree, &identities);
    tree.finish(&mut seen);
    let rows: Vec<FolderTotal> = tree
        .top_folders(limit)
        .into_iter()
        .filter(|folder| !privacy.hide_details(&folder.entry.path, home))
        .collect();
    Ok((rows, tree.visible_count()))
}

fn incomplete_target(store: &Store, run_id: i64) -> Result<i64, i32> {
    let target = store.resume_target(run_id).map_err(|_| -3)?.ok_or(-4)?;
    if !store.checkpoint_usable(run_id).map_err(|_| -3)? {
        return Err(-4);
    }
    Ok(target.snapshot_id)
}

fn restore_dirs(
    tree: &mut FolderTree,
    root: &[u8],
    dirs: &[StoredDir],
    mounts: &[crate::db::MountRow],
    entries: &[Entry],
    privacy: &PrivacyMap,
    home: &[u8],
) {
    let stamps: HashMap<&[u8], &Entry> = entries
        .iter()
        .filter(|entry| entry.kind == Kind::Dir)
        .map(|entry| (entry.path.as_slice(), entry))
        .collect();
    let mount_paths: HashSet<&[u8]> = mounts.iter().map(|row| row.path.as_slice()).collect();
    let mut ordered = dirs.to_vec();
    ordered.sort_by_key(|dir| dir.path.len());
    for dir in ordered {
        if dir.path == root {
            continue;
        }
        ensure_ancestors(tree, root, &dir.path, &stamps, privacy, home);
        let parent = tree.id_of(parent_of(&dir.path)).unwrap_or(FolderTree::ROOT);
        let mut entry = Entry {
            path: dir.path.clone(),
            dev: dir.dev.unwrap_or(0) as u64,
            ino: dir.ino.unwrap_or(0) as u64,
            kind: Kind::Dir,
            ..blank()
        };
        if let Some(stored) = stamps.get(dir.path.as_slice()) {
            entry.birth_ns = stored.birth_ns;
            entry.mtime_ns = stored.mtime_ns;
            entry.ctime_ns = stored.ctime_ns;
            entry.nlink = stored.nlink;
            entry.dataless = stored.dataless;
        }
        let mount = mount_paths.contains(dir.path.as_slice());
        let hidden = privacy.hide_details(&dir.path, home);
        tree.add_or_reuse(parent, &entry, hidden, mount);
    }
}

fn ensure_ancestors(
    tree: &mut FolderTree,
    root: &[u8],
    path: &[u8],
    stamps: &HashMap<&[u8], &Entry>,
    privacy: &PrivacyMap,
    home: &[u8],
) {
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
        let parent_id = tree.id_of(parent_of(&ancestor)).unwrap_or(FolderTree::ROOT);
        let mut entry = Entry {
            path: ancestor.clone(),
            kind: Kind::Dir,
            ..blank()
        };
        if let Some(stored) = stamps.get(ancestor.as_slice()) {
            entry.birth_ns = stored.birth_ns;
            entry.mtime_ns = stored.mtime_ns;
            entry.ctime_ns = stored.ctime_ns;
            entry.dev = stored.dev;
            entry.ino = stored.ino;
        }
        let hidden = privacy.hide_details(&ancestor, home);
        let id = tree.add_or_reuse(parent_id, &entry, hidden, false);
        tree.mark_partial(id);
    }
}

/// Add one stored row to its folder's own bytes. This includes an unfinished
/// folder whose rows were saved before the stop. Shared files are left to the
/// identity replay.
fn add_own(own: &mut HashMap<Vec<u8>, (u64, u64)>, entry: &Entry) {
    if entry.kind == Kind::Dir
        || (entry.kind == Kind::File && (entry.nlink > 1 || entry.clone_id != 0))
    {
        return;
    }
    let slot = own.entry(parent_of(&entry.path).to_vec()).or_insert((0, 0));
    slot.0 += entry.size_logical;
    slot.1 += entry.size_ondisk;
}

fn apply_own(
    tree: &mut FolderTree,
    dirs: &[StoredDir],
    own: &HashMap<Vec<u8>, (u64, u64)>,
    deltas: &[WithheldDelta],
) {
    let by_path = deltas_by_path(deltas);
    for dir in dirs {
        let Some(id) = tree.id_of(&dir.path) else {
            continue;
        };
        let (logical, ondisk) = own.get(&dir.path).copied().unwrap_or((0, 0));
        tree.set_own(id, logical, ondisk, false);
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

fn replay(seen: &mut Seen, tree: &FolderTree, identities: &[CheckpointIdentity]) {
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
            ..blank()
        };
        let folder = if id.withheld {
            None
        } else {
            id.ancestor_path
                .as_deref()
                .and_then(|path| tree.id_of(path))
        };
        seen.replay(&entry, folder, id.scan_first_inode, id.scan_first_clone);
    }
}

fn blank() -> Entry {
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

fn deltas_by_path(deltas: &[WithheldDelta]) -> HashMap<&[u8], &WithheldDelta> {
    deltas.iter().map(|d| (d.path.as_slice(), d)).collect()
}
