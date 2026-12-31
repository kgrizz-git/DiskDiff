//! Resume a checkpointed incomplete scan on the same run and snapshot.
//!
//! Resume is refused while the run is still running, when owner identity
//! cannot be recorded, or when the root identity, mounts, or checkpoint
//! do not match. A refused resume leaves the stored checkpoint unchanged.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};

use crate::db::{CheckpointCounters, CheckpointIdentity, Store};
use crate::entry::Entry;
use crate::folder_totals::FolderTree;
use crate::persist::{self, PersistConfig};
use crate::privacy::PrivacyMap;
use crate::rawpath::{parent as raw_parent, under};
use crate::resume_walk::ResumeWalk;
use crate::scan::{ScanOptions, ScanStats};
use crate::scan_drive::{resume_drive, ResumeSeed};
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
    emit: F,
) -> Result<(ScanStats, FolderTree), ResumeError>
where
    F: FnMut(&Entry) + Send + 'static,
{
    let claim = claim_resume(db_path, run_id, opts, floor_bytes)?;
    let done = run_claimed(claim, full_keep, tail_cap, cancel, skip, emit, || {})?;
    if !done.saved {
        return Err(ResumeError::Store);
    }
    Ok((done.stats, done.tree))
}

/// A run this process has reopened and now owns. No stored row has changed
/// apart from the run's status and owner.
pub(crate) struct ResumeClaim {
    db_path: PathBuf,
    run_id: i64,
    snapshot_id: i64,
    container_id: String,
    prior_status: String,
    root_opts: ScanOptions,
    floor_bytes: u64,
    /// The connection that claimed the run. The walk writes through it, so no
    /// later open can fail and leave the run marked as running.
    store: Option<Store>,
}

/// A finished resumed walk. `saved` is false when the store write failed.
pub(crate) struct ResumeDone {
    pub stats: ScanStats,
    pub tree: FolderTree,
    pub saved: bool,
}

/// Check the checkpoint and reopen its run. Only one caller can win, so no
/// other resume can change these rows afterwards.
pub(crate) fn claim_resume(
    db_path: &Path,
    run_id: i64,
    opts: &ScanOptions,
    floor_bytes: u64,
) -> Result<ResumeClaim, ResumeError> {
    let root_opts = ScanOptions {
        root: crate::rawpath::normalize_root(opts.root.clone()),
        threads: opts.threads,
        prune_mounts: opts.prune_mounts,
        slow_threshold_ms: opts.slow_threshold_ms,
    };
    resume_precheck(db_path, run_id, &root_opts, floor_bytes)?;
    let Some((pid, started)) = current_process_identity() else {
        return Err(ResumeError::IdentityUnavailable);
    };
    let mut store = Store::open(db_path).map_err(|_| ResumeError::Store)?;
    let target = store
        .resume_target(run_id)
        .map_err(|_| ResumeError::Store)?
        .ok_or(ResumeError::NotResumable)?;
    if !store
        .reopen_checkpoint(run_id, pid, started)
        .map_err(|_| ResumeError::Store)?
    {
        return Err(ResumeError::Refused);
    }
    Ok(ResumeClaim {
        db_path: db_path.to_path_buf(),
        run_id,
        snapshot_id: target.snapshot_id,
        container_id: target.container_id,
        prior_status: target.status,
        root_opts,
        floor_bytes,
        store: Some(store),
    })
}

/// State rebuilt from the checkpoint before the walk restarts.
struct Prepared {
    seed: ResumeSeed,
    resume: ResumeWalk,
    identities: Vec<CheckpointIdentity>,
}

/// Walk the unfinished directories of a claimed run.
pub(crate) fn run_claimed<F>(
    mut claim: ResumeClaim,
    full_keep: usize,
    tail_cap: usize,
    cancel: Arc<AtomicBool>,
    skip: Arc<Mutex<HashSet<PathBuf>>>,
    mut emit: F,
    flush: impl FnOnce(),
) -> Result<ResumeDone, ResumeError>
where
    F: FnMut(&Entry) + Send + 'static,
{
    let mut store = claim.store.take().ok_or(ResumeError::Store)?;
    let prepared = match prepare(&mut store, &claim) {
        Ok(prepared) => prepared,
        Err(err) => {
            // Hand the checkpoint back, so it can be resumed again.
            let _ = store.release_checkpoint(claim.run_id, &claim.prior_status);
            return Err(err);
        }
    };
    let Prepared {
        seed,
        resume,
        identities,
    } = prepared;
    let counters = CheckpointCounters {
        entries: seed.stats.entries as i64,
        logical: seed.stats.logical_bytes as i64,
        ondisk: seed.stats.ondisk_deduped as i64,
        unreadable: seed.stats.unreadable as i64,
        slow: seed.stats.slow_dirs as i64,
        skipped: seed.stats.skipped_dirs as i64,
        hidden_logical: seed.hidden_logical,
        mount_boundaries: seed.stats.mount_boundaries as i64,
    };
    let opts = &claim.root_opts;
    let (run_id, snap, floor_bytes) = (claim.run_id, claim.snapshot_id, claim.floor_bytes);
    let (tx, rx) = sync_channel::<DbMsg>(64);
    let cfg = PersistConfig {
        db_path: claim.db_path.clone(),
        container_id: claim.container_id.clone(),
        floor_bytes,
        full_keep: if full_keep == 0 { 2 } else { full_keep },
        tail_cap: if tail_cap == 0 { 3 } else { tail_cap },
        root: opts.root.clone(),
        prune_mounts: opts.prune_mounts,
        checkpointed: true,
    };
    let db = std::thread::spawn(move || {
        persist::continue_snapshot(store, cfg, rx, run_id, snap, &identities, counters)
    });
    let entry_tx = tx.clone();
    let note_tx = tx.clone();
    let (mut stats, tree) = resume_drive(
        opts,
        Arc::clone(&cancel),
        skip,
        floor_bytes,
        Arc::new(resume),
        seed,
        move |e| {
            let _ = entry_tx.send(DbMsg::Visible(e.clone()));
            emit(e);
        },
        move |note| {
            let _ = note_tx.send(DbMsg::Note(note));
        },
    );
    // A caller that batches entries hands over its last batch here, so that a
    // cancel it asks for still keeps the run from sealing.
    flush();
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
    let saved = matches!(db.join(), Ok(Ok(_)));
    Ok(ResumeDone { stats, tree, saved })
}

/// Drop what changed on disk since the checkpoint and rebuild the walk state.
fn prepare(store: &mut Store, claim: &ResumeClaim) -> Result<Prepared, ResumeError> {
    let (run_id, snapshot_id, opts) = (claim.run_id, claim.snapshot_id, &claim.root_opts);
    let root_bytes = opts.root.as_os_str().as_bytes();
    let dirs = store.stored_dirs(run_id).map_err(|_| ResumeError::Store)?;
    recheck_withheld(store, run_id, snapshot_id, opts, &dirs)?;
    drop_missing(store, run_id, snapshot_id, root_bytes)?;
    let kept = kept_paths(store, run_id)?;
    store
        .delete_unfinished_payload(run_id, snapshot_id, root_bytes, &kept)
        .map_err(|_| ResumeError::Store)?;
    let dirs = store.stored_dirs(run_id).map_err(|_| ResumeError::Store)?;
    let identities = store
        .stored_identities(run_id)
        .map_err(|_| ResumeError::Store)?;
    // The stored rows are the truth: a skip is counted when its row exists,
    // which also covers a crash before the manifest was rewritten.
    let skipped = dirs.iter().filter(|d| d.state == "skipped").count() as u64;
    let seed = crate::resume_restore::restore_seed(
        store,
        snapshot_id,
        run_id,
        root_bytes,
        claim.floor_bytes,
        &dirs,
        &identities,
        skipped,
    )?;
    let paths = |state: &str| {
        dirs.iter()
            .filter(|d| d.state == state)
            .map(|d| d.path.clone())
            .collect()
    };
    let resume = ResumeWalk {
        completed: paths("completed"),
        skipped: paths("skipped"),
    };
    Ok(Prepared {
        seed,
        resume,
        identities,
    })
}

pub use crate::resume_check::resume_precheck;

fn kept_paths(store: &Store, run_id: i64) -> Result<HashSet<Vec<u8>>, ResumeError> {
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
    // Another user's mount is never stored. The withheld checks cover it.
    let privacy = PrivacyMap::resolve(&opts.root);
    let home = home_dir().as_bytes();
    for mount in table {
        if privacy.hide_details(&mount.path, home) {
            continue;
        }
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
    let mount_counts: HashMap<Vec<u8>, i64> = store
        .stored_deltas(run_id)
        .map_err(|_| ResumeError::Store)?
        .into_iter()
        .map(|delta| (delta.path, delta.mount_boundaries))
        .collect();
    let roots = crate::mounts::mount_roots();
    for dir in &completed {
        let found = withheld_dirs(dir, &privacy, home, opts.prune_mounts, &roots);
        let matches = store
            .digest_matches(run_id, dir, &found)
            .map_err(|_| ResumeError::Store)?;
        let mounts_match = !opts.prune_mounts
            || withheld_mount_count(dir, &privacy, home, &roots)
                == mount_counts.get(dir).copied().unwrap_or(0);
        if !matches || !mounts_match {
            uncomplete_ancestors(store, run_id, snapshot_id, dir, opts)?;
        }
    }
    Ok(())
}

/// Mount boundaries the scan would attribute to this visible directory,
/// including mounts found while listing its withheld descendants.
fn withheld_mount_count(
    dir: &[u8],
    privacy: &PrivacyMap,
    home: &[u8],
    roots: &HashSet<(u64, u64)>,
) -> i64 {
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
            let pruned = should_prune(true, false, md.dev(), parent_md.dev(), md.ino(), roots);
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
    roots: &HashSet<(u64, u64)>,
) -> Vec<(Vec<u8>, u64, u64)> {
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
                roots,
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
        let next = raw_parent(&parent);
        if next.is_empty() || next == parent.as_slice() {
            break;
        }
        parent = next.to_vec();
        chain.push(parent.clone());
    }
    chain
}

fn drop_missing(
    store: &mut Store,
    run_id: i64,
    snapshot_id: i64,
    root: &[u8],
) -> Result<(), ResumeError> {
    let mut dirs = store.stored_dirs(run_id).map_err(|_| ResumeError::Store)?;
    dirs.sort_by_key(|d| d.path.len());
    let mut removed: Vec<Vec<u8>> = Vec::new();
    for dir in dirs {
        if removed.iter().any(|gone| under(&dir.path, gone)) {
            continue;
        }
        if dir.state != "completed" && dir.state != "skipped" {
            let path = PathBuf::from(OsStr::from_bytes(&dir.path));
            let ok = fs::symlink_metadata(&path)
                .map(|m| m.is_dir())
                .unwrap_or(false);
            if !ok {
                store
                    .delete_missing_subtree(run_id, snapshot_id, &dir.path)
                    .map_err(|_| ResumeError::Store)?;
                removed.push(dir.path);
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
        let parent = raw_parent(&dir.path);
        let ancestors = if parent.is_empty() {
            Vec::new()
        } else {
            visible_chain(parent, root)
        };
        // The missing directory and every ancestor change in one transaction,
        // so a crash cannot leave a completed parent above a deleted child.
        store
            .drop_missing_chain(run_id, snapshot_id, &dir.path, &ancestors)
            .map_err(|_| ResumeError::Store)?;
        removed.push(dir.path);
    }
    Ok(())
}
