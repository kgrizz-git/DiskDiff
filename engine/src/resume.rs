//! Resume a checkpointed incomplete scan on the same run and snapshot.
//!
//! Resume is refused while the run is still running, when owner identity
//! cannot be recorded, or when the root identity, mounts, or checkpoint
//! do not match. A refused resume leaves the stored checkpoint unchanged.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};

use crate::db::Store;
use crate::entry::Entry;
use crate::folder_totals::FolderTree;
use crate::persist::{self, PersistConfig};
use crate::privacy::PrivacyMap;
use crate::resume_walk::ResumeWalk;
use crate::scan::{ScanOptions, ScanStats};
use crate::scan_drive::resume_drive;
use crate::scan_worker::should_prune;
use crate::util::{current_process_identity, home_dir};
use crate::DbMsg;

pub use crate::persist_scan::persist_checkpointed;

/// Why resume did not start or did not finish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResumeError {
    IdentityUnavailable,
    NotResumable,
    StillRunning,
    Refused,
    Store,
}

/// Resume `run_id` and stream visible entries to `emit`.
///
/// Retention uses the same defaults as a scan whose caller left the keep
/// counts at zero.
pub fn resume_scan<F>(
    db_path: &Path,
    run_id: i64,
    opts: &ScanOptions,
    floor_bytes: u64,
    cancel: Arc<AtomicBool>,
    skip: Arc<Mutex<HashSet<PathBuf>>>,
    emit: F,
) -> Result<(ScanStats, FolderTree), ResumeError>
where
    F: FnMut(&Entry) + Send + 'static,
{
    resume_scan_retained(db_path, run_id, opts, floor_bytes, 2, 3, cancel, skip, emit)
}

/// Resume with the caller's snapshot retention. `full_keep` and `tail_cap`
/// of zero keep the store defaults of 2 and 3.
#[allow(clippy::too_many_arguments)]
pub fn resume_scan_retained<F>(
    db_path: &Path,
    run_id: i64,
    opts: &ScanOptions,
    floor_bytes: u64,
    full_keep: usize,
    tail_cap: usize,
    cancel: Arc<AtomicBool>,
    skip: Arc<Mutex<HashSet<PathBuf>>>,
    mut emit: F,
) -> Result<(ScanStats, FolderTree), ResumeError>
where
    F: FnMut(&Entry) + Send + 'static,
{
    resume_precheck(db_path, run_id, opts, floor_bytes)?;
    let Some((pid, started)) = current_process_identity() else {
        return Err(ResumeError::IdentityUnavailable);
    };
    let mut store = Store::open(db_path).map_err(|_| ResumeError::Store)?;
    let target = store
        .resume_target(run_id)
        .map_err(|_| ResumeError::Store)?
        .ok_or(ResumeError::NotResumable)?;
    if target.status == "running" {
        return Err(ResumeError::StillRunning);
    }
    if !matches!(
        target.status.as_str(),
        "cancelled" | "partial" | "failed" | "interrupted"
    ) {
        return Err(ResumeError::NotResumable);
    }
    if store
        .other_running_blocks(&target.container_id, run_id)
        .map_err(|_| ResumeError::Store)?
    {
        return Err(ResumeError::Refused);
    }
    if !store
        .checkpoint_usable(run_id)
        .map_err(|_| ResumeError::Store)?
    {
        return Err(ResumeError::NotResumable);
    }
    let manifest = store
        .checkpoint_manifest(run_id)
        .map_err(|_| ResumeError::Store)?
        .ok_or(ResumeError::NotResumable)?;
    let root_bytes = opts.root.as_os_str().as_bytes();
    let Some((dev, uuid)) = crate::volume_id::root_identity(&opts.root) else {
        return Err(ResumeError::Refused);
    };
    if manifest.root != root_bytes
        || manifest.container_id != target.container_id
        || manifest.root_dev != dev
        || manifest.volume_uuid != uuid
        || manifest.engine_version != "diskscan 0.1.0"
        || manifest.floor_bytes != floor_bytes
        || manifest.prune_mounts != opts.prune_mounts
    {
        return Err(ResumeError::Refused);
    }
    if fs::metadata(&opts.root)
        .map(|m| !m.is_dir())
        .unwrap_or(true)
    {
        return Err(ResumeError::Refused);
    }
    let dirs = store.stored_dirs(run_id).map_err(|_| ResumeError::Store)?;
    if !mounts_ok(&store, run_id, opts, &dirs)? {
        return Err(ResumeError::Refused);
    }
    recheck_withheld(&mut store, run_id, target.snapshot_id, opts, &dirs)?;
    let dropped = drop_missing(&mut store, run_id, target.snapshot_id)?;
    let kept = kept_paths(&store, run_id)?;
    store
        .delete_unfinished_payload(run_id, target.snapshot_id, root_bytes, &kept)
        .map_err(|_| ResumeError::Store)?;
    let dirs = store.stored_dirs(run_id).map_err(|_| ResumeError::Store)?;
    let identities = store
        .stored_identities(run_id)
        .map_err(|_| ResumeError::Store)?;
    let skipped = (manifest.counters.skipped as u64).saturating_sub(dropped);
    let seed = crate::resume_restore::restore_seed(
        &store,
        target.snapshot_id,
        run_id,
        root_bytes,
        floor_bytes,
        &dirs,
        &identities,
        skipped,
    )?;
    let resume = Arc::new(ResumeWalk {
        completed: dirs
            .iter()
            .filter(|d| d.state == "completed")
            .map(|d| d.path.clone())
            .collect(),
        skipped: dirs
            .iter()
            .filter(|d| d.state == "skipped")
            .map(|d| d.path.clone())
            .collect(),
    });
    if !store
        .reopen_checkpoint(run_id, pid, started)
        .map_err(|_| ResumeError::Store)?
    {
        return Err(ResumeError::Refused);
    }
    let snap = target.snapshot_id;
    let (tx, rx) = sync_channel::<DbMsg>(64);
    let cfg = PersistConfig {
        db_path: db_path.to_path_buf(),
        container_id: target.container_id,
        floor_bytes,
        full_keep: if full_keep == 0 { 2 } else { full_keep },
        tail_cap: if tail_cap == 0 { 3 } else { tail_cap },
        root: opts.root.clone(),
        prune_mounts: opts.prune_mounts,
        checkpointed: true,
    };
    let ids = identities.clone();
    let db = std::thread::spawn(move || persist::continue_snapshot(cfg, rx, run_id, snap, &ids));
    let entry_tx = tx.clone();
    let note_tx = tx.clone();
    let (mut stats, tree) = resume_drive(
        opts,
        Arc::clone(&cancel),
        skip,
        floor_bytes,
        resume,
        seed,
        move |e| {
            let _ = entry_tx.send(DbMsg::Visible(e.clone()));
            emit(e);
        },
        move |note| {
            let _ = note_tx.send(DbMsg::Note(note));
        },
    );
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        stats.cancelled = true;
        stats.complete = false;
    }
    if stats.complete {
        crate::folders_abi::store_folders(&tree, &tx);
    }
    let _ = tx.send(DbMsg::Finish {
        seal: stats.complete,
        cancelled: stats.cancelled,
        unreadable: stats.unreadable as i64,
        physical_ondisk: stats.ondisk_deduped,
        mount_boundaries: stats.mount_boundaries,
        slow_dirs: stats.slow_dirs as i64,
        hidden_logical: 0,
        entries: stats.entries as i64,
        logical: stats.logical_bytes as i64,
        ondisk: stats.ondisk_deduped as i64,
        skipped: stats.skipped_dirs as i64,
        issues: stats.issues.clone(),
    });
    drop(tx);
    let _ = db.join();
    Ok((stats, tree))
}

pub use crate::resume_check::resume_precheck;

fn kept_paths(store: &Store, run_id: i64) -> Result<Vec<Vec<u8>>, ResumeError> {
    Ok(store
        .stored_dirs(run_id)
        .map_err(|_| ResumeError::Store)?
        .into_iter()
        .filter(|d| d.state == "completed" || d.state == "skipped")
        .map(|d| d.path)
        .collect())
}

pub(crate) fn mounts_ok(
    store: &Store,
    run_id: i64,
    opts: &ScanOptions,
    dirs: &[crate::db::resume_store::StoredDir],
) -> Result<bool, ResumeError> {
    if !opts.prune_mounts {
        return Ok(true);
    }
    let stored = store
        .stored_mounts(run_id)
        .map_err(|_| ResumeError::Store)?;
    let table = crate::mounts::mount_table();
    let roots = crate::mounts::mount_roots();
    for mount in &stored {
        let path = PathBuf::from(OsStr::from_bytes(&mount.path));
        let Ok(md) = fs::symlink_metadata(&path) else {
            return Ok(false);
        };
        let stored_canon = canon_bytes(&mount.path);
        let current = table
            .iter()
            .find(|row| row.path == mount.path || canon_bytes(&row.path) == stored_canon);
        if !md.is_dir()
            || md.dev() as i64 != mount.dev
            || md.ino() as i64 != mount.ino
            || current.is_some_and(|row| row.dev as i64 != mount.dev || row.ino as i64 != mount.ino)
        {
            return Ok(false);
        }
        let parent_dev = path
            .parent()
            .and_then(|p| fs::metadata(p).ok())
            .map(|m| m.dev())
            .unwrap_or(0);
        // Recheck the same prune rule the scan used. A literal mount-point
        // flag would make this test unable to fail.
        let mount_point = current.is_some() || roots.contains(&(md.dev(), md.ino()));
        if !should_prune(true, mount_point, md.dev(), parent_dev, md.ino(), &roots) {
            return Ok(false);
        }
    }
    let completed: HashSet<Vec<u8>> = dirs
        .iter()
        .filter(|d| d.state == "completed")
        .filter_map(|d| canon_bytes(&d.path))
        .collect();
    let Some(root) = canon_bytes(opts.root.as_os_str().as_bytes()) else {
        return Ok(false);
    };
    let stored_canon: HashSet<Vec<u8>> = stored
        .iter()
        .filter_map(|mount| canon_bytes(&mount.path))
        .collect();
    for mount in table {
        let Some(path) = canon_bytes(&mount.path) else {
            continue;
        };
        if path == root || !under(&path, &root) {
            continue;
        }
        let parent = raw_parent(&path);
        // The scan root is always re-listed, so a mount under the root is
        // rediscovered and is not required to stay in the stored set.
        let parent_done = parent != root.as_slice() && completed.contains(parent);
        if parent_done && !stored_canon.contains(&path) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn canon_bytes(path: &[u8]) -> Option<Vec<u8>> {
    let path = PathBuf::from(OsStr::from_bytes(path));
    fs::canonicalize(path)
        .ok()
        .map(|canon| canon.as_os_str().as_bytes().to_vec())
}

fn recheck_withheld(
    store: &mut Store,
    run_id: i64,
    snapshot_id: i64,
    opts: &ScanOptions,
    dirs: &[crate::db::resume_store::StoredDir],
) -> Result<(), ResumeError> {
    let privacy = PrivacyMap::resolve(&opts.root);
    let home = home_dir().as_bytes();
    let completed: Vec<Vec<u8>> = dirs
        .iter()
        .filter(|d| d.state == "completed")
        .map(|d| d.path.clone())
        .collect();
    for dir in &completed {
        let found = withheld_dirs(dir, &privacy, home, opts.prune_mounts);
        let matches = store
            .digest_matches(run_id, dir, &found)
            .map_err(|_| ResumeError::Store)?;
        let mounts_match = !opts.prune_mounts
            || withheld_mount_count(dir, &privacy, home) == stored_mount_count(store, run_id, dir)?;
        if !matches || !mounts_match {
            uncomplete_ancestors(store, run_id, snapshot_id, dir, opts)?;
        }
    }
    Ok(())
}

fn stored_mount_count(store: &Store, run_id: i64, dir: &[u8]) -> Result<i64, ResumeError> {
    let deltas = store
        .stored_deltas(run_id)
        .map_err(|_| ResumeError::Store)?;
    Ok(deltas
        .iter()
        .find(|delta| delta.path == dir)
        .map(|delta| delta.mount_boundaries)
        .unwrap_or(0))
}

/// Mount boundaries the scan would attribute to this visible directory,
/// including mounts found while listing its withheld descendants.
fn withheld_mount_count(dir: &[u8], privacy: &PrivacyMap, home: &[u8]) -> i64 {
    let roots = crate::mounts::mount_roots();
    let mut count = 0;
    let mut stack = vec![dir.to_vec()];
    while let Some(cur) = stack.pop() {
        let path = PathBuf::from(OsStr::from_bytes(&cur));
        let Ok(parent_md) = fs::symlink_metadata(&path) else {
            continue;
        };
        let Ok(rd) = fs::read_dir(&path) else {
            continue;
        };
        for ent in rd.flatten() {
            let child = ent.path();
            let Ok(md) = fs::symlink_metadata(&child) else {
                continue;
            };
            if !md.is_dir() {
                continue;
            }
            let bytes = child.as_os_str().as_bytes().to_vec();
            let hidden = privacy.hide_details(&bytes, home);
            // A visible child directory is listed on its own. Its mounts belong
            // to that child, not to this completed directory.
            if !hidden && cur.as_slice() != dir {
                continue;
            }
            let pruned = should_prune(true, false, md.dev(), parent_md.dev(), md.ino(), &roots);
            if pruned {
                count += 1;
                continue;
            }
            if hidden {
                stack.push(bytes);
            }
        }
    }
    count
}

fn withheld_dirs(
    dir: &[u8],
    privacy: &PrivacyMap,
    home: &[u8],
    prune_mounts: bool,
) -> Vec<(Vec<u8>, u64, u64)> {
    let roots = crate::mounts::mount_roots();
    let mut out = Vec::new();
    let mut stack = vec![dir.to_vec()];
    while let Some(cur) = stack.pop() {
        let path = PathBuf::from(OsStr::from_bytes(&cur));
        let Ok(parent_md) = fs::symlink_metadata(&path) else {
            continue;
        };
        let Ok(rd) = fs::read_dir(&path) else {
            continue;
        };
        for ent in rd.flatten() {
            let child = ent.path();
            let Ok(md) = fs::symlink_metadata(&child) else {
                continue;
            };
            if !md.is_dir() {
                continue;
            }
            let bytes = child.as_os_str().as_bytes().to_vec();
            if !privacy.hide_details(&bytes, home) {
                continue;
            }
            out.push((bytes.clone(), md.dev(), md.ino()));
            // The scan does not descend into a pruned mount.
            if should_prune(
                prune_mounts,
                false,
                md.dev(),
                parent_md.dev(),
                md.ino(),
                &roots,
            ) {
                continue;
            }
            stack.push(bytes);
        }
    }
    out
}

fn uncomplete_ancestors(
    store: &mut Store,
    run_id: i64,
    snapshot_id: i64,
    dir: &[u8],
    opts: &ScanOptions,
) -> Result<(), ResumeError> {
    let root = opts.root.as_os_str().as_bytes();
    let chain = visible_chain(dir, root);
    store
        .uncomplete_chain(run_id, snapshot_id, &chain)
        .map_err(|_| ResumeError::Store)?;
    Ok(())
}

/// `dir` and each visible ancestor, up to and including the scan root.
fn visible_chain(dir: &[u8], root: &[u8]) -> Vec<Vec<u8>> {
    let mut chain = vec![dir.to_vec()];
    let mut parent = dir.to_vec();
    while parent.as_slice() != root {
        parent = raw_parent(&parent).to_vec();
        if parent.is_empty() {
            break;
        }
        chain.push(parent.clone());
    }
    chain
}

fn drop_missing(store: &mut Store, run_id: i64, snapshot_id: i64) -> Result<u64, ResumeError> {
    let dirs = store.stored_dirs(run_id).map_err(|_| ResumeError::Store)?;
    let mut dropped_skips = 0;
    for dir in dirs {
        if dir.state != "completed" && dir.state != "skipped" {
            let path = PathBuf::from(OsStr::from_bytes(&dir.path));
            let ok = fs::symlink_metadata(&path)
                .map(|m| m.is_dir())
                .unwrap_or(false);
            if !ok {
                store
                    .delete_missing_subtree(run_id, snapshot_id, &dir.path)
                    .map_err(|_| ResumeError::Store)?;
            }
            continue;
        }
        let path = PathBuf::from(OsStr::from_bytes(&dir.path));
        let same = fs::symlink_metadata(&path)
            .ok()
            .filter(|m| m.is_dir())
            .is_some_and(|m| dir.dev == Some(m.dev() as i64) && dir.ino == Some(m.ino() as i64));
        if same {
            continue;
        }
        if dir.state == "skipped" {
            dropped_skips += 1;
        }
        let root = store
            .checkpoint_manifest(run_id)
            .ok()
            .flatten()
            .map(|m| m.root)
            .unwrap_or_default();
        let parent = raw_parent(&dir.path);
        let ancestors = if parent.is_empty() {
            Vec::new()
        } else {
            visible_chain(parent, &root)
        };
        // The missing directory and every ancestor change in one transaction,
        // so a crash cannot leave a completed parent above a deleted child.
        store
            .drop_missing_chain(run_id, snapshot_id, &dir.path, &ancestors)
            .map_err(|_| ResumeError::Store)?;
    }
    Ok(dropped_skips)
}

fn under(path: &[u8], root: &[u8]) -> bool {
    path.len() > root.len() && path.starts_with(root) && path.get(root.len()) == Some(&b'/')
}

fn raw_parent(path: &[u8]) -> &[u8] {
    match path.iter().rposition(|b| *b == b'/') {
        Some(0) => &path[..1],
        Some(i) => &path[..i],
        None => &[],
    }
}
