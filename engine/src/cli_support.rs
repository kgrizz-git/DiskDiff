//! Library entry points used by `diskscan-cli`.
//!
//! The CLI binary cannot call crate-private persist helpers, so these
//! functions run the shared persist pipeline and find a resumable run.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use crate::db::Store;
use crate::incomplete_read::lookup;
use crate::persist_run::{owner_ready, run_persist, PersistStart};
use crate::scan::{ScanOptions, ScanStats};

/// True when a persist scan cannot record this process as the owner.
pub fn owner_identity_missing() -> bool {
    !owner_ready()
}

/// Run one persist scan through the shared pipeline. Folder totals and
/// `root_total` are stored when the scan seals.
pub fn cli_persist(
    opts: &ScanOptions,
    db_path: &str,
    container_id: &str,
    cancel: Arc<AtomicBool>,
    skip: Arc<Mutex<HashSet<PathBuf>>>,
) -> Result<ScanStats, String> {
    if !owner_ready() {
        return Err("persist scan did not start: owner identity is unavailable".into());
    }
    let start = PersistStart {
        db_path: PathBuf::from(db_path),
        container_id: container_id.to_string(),
        floor_bytes: 10 << 20,
        full_keep: 2,
        tail_cap: 3,
        root: crate::rawpath::normalize_root(opts.root.clone()),
        prune_mounts: opts.prune_mounts,
    };
    let busy = Store::open(&start.db_path)
        .and_then(|store| store.other_running_blocks(&start.container_id, 0))
        .unwrap_or(false);
    if busy {
        return Err("persist scan refused: a scan of this container is still running".into());
    }
    let (stats, _, outcome) = run_persist(opts, start, cancel, skip, None);
    if outcome.run_id == 0 {
        return Err("persist scan did not start".into());
    }
    if outcome.persisted < 0 {
        return Err("persist scan failed to write the store".into());
    }
    Ok(stats)
}

/// Run id of the newest usable checkpoint for this root and container.
/// A running checkpoint is refused and is not discarded.
pub fn cli_resume_run(db_path: &str, root: &str, container_id: &str) -> Result<i64, String> {
    let root = crate::rawpath::normalize_root(root);
    let found = lookup(
        Path::new(db_path),
        Some(root.as_os_str().as_encoded_bytes()),
        Some(container_id),
    )
    .map_err(|_| "resume refused: store error".to_string())?
    .ok_or_else(|| "resume refused: no matching checkpoint".to_string())?;
    if found.blocked || found.status == "running" {
        return Err("resume refused: checkpoint is still running".into());
    }
    let store = Store::open(Path::new(db_path)).map_err(|_| "resume refused: store error")?;
    let target = store
        .resume_target(found.run_id)
        .map_err(|_| "resume refused: store error")?
        .ok_or_else(|| "resume refused: no matching checkpoint".to_string())?;
    if target.container_id != container_id {
        return Err("resume refused: container does not match".into());
    }
    Ok(found.run_id)
}
