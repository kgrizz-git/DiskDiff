//! Checkpoint events produced by the scan and consumed by the persist thread.
//!
//! Notes travel on the same channel as entries, so a directory completion
//! cannot overtake that directory's child entries.

use crate::db::{CheckpointIdentity, MountRow, WithheldDelta};
use crate::issues::ScanIssue;

/// One directory observation. `state` is `open`, `completed`, `skipped`, or `listed`.
#[derive(Clone, Debug)]
pub struct DirNote {
    pub path: Vec<u8>,
    pub dev: Option<i64>,
    pub ino: Option<i64>,
    pub state: String,
}

/// Scan-side checkpoint event. Hidden paths never appear here.
#[derive(Clone, Debug)]
pub enum CheckpointNote {
    Dir(DirNote),
    Identity(CheckpointIdentity),
    Withheld(WithheldDelta),
    Mount(MountRow),
    Issue(ScanIssue),
    /// Withheld directories under one visible directory, for the keyed digest.
    WithheldCheck {
        dir_path: Vec<u8>,
        dirs: Vec<(Vec<u8>, u64, u64)>,
    },
    Subfloor {
        path: Vec<u8>,
        logical: i64,
        ondisk: i64,
    },
    /// The listed scan root finished its own listing.
    RootListed,
    /// Notes that must be committed in the same transaction.
    Batch(Vec<CheckpointNote>),
}
