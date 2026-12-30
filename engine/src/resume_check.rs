//! Read-only checks that decide whether a checkpoint may be resumed.
//!
//! A refusal here leaves the stored checkpoint unchanged. Withheld recheck,
//! missing-directory cleanup, and the status reopen can change the store, so
//! those steps stay in the resume walk.

use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use crate::db::Store;
use crate::resume::{mounts_ok, ResumeError};
use crate::scan::ScanOptions;
use crate::util::current_process_identity;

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
        || manifest.floor_bytes != floor_bytes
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
