//! Read-only checks that decide whether a checkpoint may be resumed.
//!
//! A refusal here leaves the stored checkpoint unchanged. Withheld recheck,
//! missing-directory cleanup, and the status reopen can change the store, so
//! those steps stay in the resume walk.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::db::resume_store::StoredDir;
use crate::db::Store;
use crate::privacy::PrivacyMap;
use crate::rawpath::{parent as raw_parent, under};
use crate::resume::ResumeError;
use crate::scan::ScanOptions;
use crate::scan_worker::should_prune;
use crate::util::{current_process_identity, home_dir};

/// Return Ok when resume may start. Identity, status, container inputs,
/// floor, prune mode, root identity, and stored mounts are checked here.
pub fn resume_precheck(
    db_path: &Path,
    run_id: i64,
    opts: &ScanOptions,
    floor_bytes: u64,
) -> Result<(), ResumeError> {
    if current_process_identity().is_none() {
        return Err(ResumeError::IdentityUnavailable);
    }
    let store = Store::open(db_path).map_err(|_| ResumeError::Store)?;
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
        || manifest.engine_version != crate::ENGINE_VERSION
        || manifest.floor_bytes != crate::persist_scan::effective_floor(floor_bytes)
        || manifest.prune_mounts != opts.prune_mounts
    {
        return Err(ResumeError::Refused);
    }
    if fs::metadata(&opts.root)
        .map(|metadata| !metadata.is_dir())
        .unwrap_or(true)
    {
        return Err(ResumeError::Refused);
    }
    let dirs = store.stored_dirs(run_id).map_err(|_| ResumeError::Store)?;
    if !mounts_ok(&store, run_id, opts, &dirs)? {
        return Err(ResumeError::Refused);
    }
    Ok(())
}

/// Stored mounts are unchanged and nothing was mounted inside a finished folder.
fn mounts_ok(
    store: &Store,
    run_id: i64,
    opts: &ScanOptions,
    dirs: &[StoredDir],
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
