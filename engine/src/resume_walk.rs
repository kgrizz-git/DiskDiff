//! Directories a resumed walk must keep.
//!
//! A completed or user-skipped child discovered while re-listing its parent
//! stays as stored. The walk does not count it again or descend into it.

use std::collections::HashSet;

/// Completed and skipped directory paths restored from a checkpoint.
#[derive(Default)]
pub struct ResumeWalk {
    pub completed: HashSet<Vec<u8>>,
    pub skipped: HashSet<Vec<u8>>,
}

impl ResumeWalk {
    /// True when this child directory is already completed or user-skipped.
    pub fn keep_child(&self, path: &[u8]) -> bool {
        self.completed.contains(path) || self.skipped.contains(path)
    }

    /// True when this directory's skip was restored and must not be recounted.
    pub fn kept_skip(&self, path: &[u8]) -> bool {
        self.skipped.contains(path)
    }
}
