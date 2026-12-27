//! Store error type (kept out of `db.rs` for the file-size policy).

use std::fmt;

#[derive(Debug)]
pub enum StoreError {
    Sqlite(rusqlite::Error),
    /// The database was written by a newer engine (NFR-007: fail, never
    /// destroy the source).
    FutureSchema {
        found: i64,
        supported: i64,
    },
    /// Only complete scans can become baselines (FR-015/FR-023).
    IncompleteSnapshot(i64),
    /// No snapshot with that id.
    SnapshotNotFound(i64),
    /// A persist scan cannot record this process as the run owner.
    OwnerIdentityUnavailable,
    /// Another run for this container is still running.
    ScanAlreadyRunning,
    /// The checkpoint commit or finish lost to discard, or the run cannot
    /// accept that write.
    CheckpointRejected,
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Sqlite(e) => write!(f, "sqlite: {e}"),
            StoreError::FutureSchema { found, supported } => write!(
                f,
                "database schema version {found} is newer than this engine supports ({supported}); refusing to modify it"
            ),
            StoreError::IncompleteSnapshot(id) => {
                write!(f, "snapshot {id} is not complete; it cannot become a baseline")
            }
            StoreError::SnapshotNotFound(id) => write!(f, "snapshot {id} does not exist"),
            StoreError::OwnerIdentityUnavailable => {
                write!(f, "persist scan did not start: owner identity is unavailable")
            }
            StoreError::ScanAlreadyRunning => {
                write!(f, "persist scan refused: a scan of this container is still running")
            }
            StoreError::CheckpointRejected => {
                write!(f, "checkpoint write refused")
            }
        }
    }
}

impl std::error::Error for StoreError {}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError::Sqlite(e)
    }
}
