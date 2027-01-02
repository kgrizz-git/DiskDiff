//! Scan-side checkpoint collector.
//!
//! A directory is completed only after its listing finished and every child
//! subtree finished, including withheld children. Hidden paths stay in this
//! collector and are not sent onward. Notes are queued on the entry channel
//! so the persist thread sees a directory's entries before its completion.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex};

use crate::checkpoint_note::{CheckpointNote, DirNote};
use crate::db::{CheckpointIdentity, MountRow, WithheldDelta};
use crate::entry::{Entry, Kind};
use crate::issues::ScanIssue;

/// Message on the scan's internal channel.
pub(crate) enum ScanMsg {
    Entry(Entry),
    Note(CheckpointNote),
}

struct DirState {
    parent: Option<Vec<u8>>,
    hidden: bool,
    listing_done: bool,
    subtree_done: bool,
    skipped: bool,
    /// Child directories whose subtree has not finished.
    open: usize,
    /// Visible mount points listed here, stored when this directory is.
    mounts: Vec<MountRow>,
    dev: u64,
    ino: u64,
    delta: WithheldDelta,
    withheld_dirs: Vec<(Vec<u8>, u64, u64)>,
    sub_logical: i64,
    sub_ondisk: i64,
}

struct Inner {
    dirs: HashMap<Vec<u8>, DirState>,
    seq: i64,
    root: Vec<u8>,
}

/// Shared collector for one checkpointed scan.
pub(crate) struct CheckpointScan {
    inner: Mutex<Inner>,
    tx: SyncSender<ScanMsg>,
    floor: u64,
    pub hidden_logical: AtomicI64,
}

impl CheckpointScan {
    pub(crate) fn new(root: Vec<u8>, floor: u64, tx: SyncSender<ScanMsg>) -> Arc<Self> {
        let mut dirs = HashMap::new();
        dirs.insert(
            root.clone(),
            DirState {
                parent: None,
                hidden: false,
                listing_done: false,
                subtree_done: false,
                skipped: false,
                open: 0,
                mounts: Vec::new(),
                dev: 0,
                ino: 0,
                delta: empty_delta(&root),
                withheld_dirs: Vec::new(),
                sub_logical: 0,
                sub_ondisk: 0,
            },
        );
        Arc::new(Self {
            inner: Mutex::new(Inner { dirs, seq: 0, root }),
            tx,
            floor,
            hidden_logical: AtomicI64::new(0),
        })
    }

    fn send(&self, note: CheckpointNote) {
        let _ = self.tx.send(ScanMsg::Note(note));
    }

    /// Record a discovered directory and, when it is visible, store its row.
    pub(crate) fn discover_dir(
        &self,
        parent: &[u8],
        path: &[u8],
        dev: u64,
        ino: u64,
        hidden: bool,
    ) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(parent_state) = inner.dirs.get_mut(parent) {
            parent_state.open += 1;
        }
        inner.dirs.insert(
            path.to_vec(),
            DirState {
                parent: Some(parent.to_vec()),
                hidden,
                listing_done: false,
                subtree_done: false,
                skipped: false,
                open: 0,
                mounts: Vec::new(),
                dev,
                ino,
                delta: empty_delta(path),
                withheld_dirs: Vec::new(),
                sub_logical: 0,
                sub_ondisk: 0,
            },
        );
        if hidden {
            if let Some(owner) = visible_owner(&inner, parent) {
                if let Some(state) = inner.dirs.get_mut(&owner) {
                    state.withheld_dirs.push((path.to_vec(), dev, ino));
                    state.delta.hidden_dirs += 1;
                }
            }
            return;
        }
        drop(inner);
        self.send(CheckpointNote::Dir(DirNote {
            path: path.to_vec(),
            dev: Some(dev as i64),
            ino: Some(ino as i64),
            state: "open".into(),
        }));
    }

    /// A mount-pruned child is not walked. Its subtree is done immediately.
    pub(crate) fn mount_child(&self, parent: &[u8], entry: &Entry, hidden: bool) {
        // Bulk listing can report the covered directory. Resume checks the
        // mount point with lstat, so the stored identity is the lstat identity.
        let (dev, ino) = mount_identity(&entry.path).unwrap_or((entry.dev, entry.ino));
        self.discover_dir(parent, &entry.path, dev, ino, hidden);
        if !hidden {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(state) = inner.dirs.get_mut(parent) {
                state.mounts.push(MountRow {
                    path: entry.path.clone(),
                    dev: dev as i64,
                    ino: ino as i64,
                });
            }
        }
        self.note_mount_count(parent, hidden);
        self.finish_subtree(&entry.path);
    }

    fn note_mount_count(&self, listed: &[u8], hidden_listing: bool) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let owner = if hidden_listing {
            visible_owner(&inner, listed)
        } else {
            Some(listed.to_vec())
        };
        if let Some(owner) = owner {
            if let Some(state) = inner.dirs.get_mut(&owner) {
                state.delta.mount_boundaries += 1;
            }
        }
    }

    /// User skip. The directory is not walked and is not completed.
    pub(crate) fn skipped(&self, path: &[u8], dev: u64, ino: u64, hidden: bool) {
        {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(state) = inner.dirs.get_mut(path) {
                state.skipped = true;
                state.dev = dev;
                state.ino = ino;
            }
        }
        if hidden {
            // A private skip cannot be persisted by path. Closing it would
            // let its visible ancestor become completed, and resume could
            // forget the skip and seal without ever walking this subtree.
            // Keep the ancestor unfinished so resume re-lists it instead.
            return;
        }
        self.send(CheckpointNote::Dir(DirNote {
            path: path.to_vec(),
            dev: Some(dev as i64),
            ino: Some(ino as i64),
            state: "skipped".into(),
        }));
        self.finish_subtree(path);
    }

    /// Listing ended. `complete` is false when the read stopped early.
    pub(crate) fn listing_finished(&self, path: &[u8], complete: bool) {
        if !complete {
            return;
        }
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(state) = inner.dirs.get_mut(path) {
            state.listing_done = true;
        }
        drop(inner);
        self.try_finish(path);
    }

    fn finish_subtree(&self, path: &[u8]) {
        let parent = {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(state) = inner.dirs.get_mut(path) {
                state.listing_done = true;
            }
            close_subtree(&mut inner, path)
        };
        if let Some(parent) = parent {
            self.try_finish(&parent);
        }
    }

    fn try_finish(&self, path: &[u8]) {
        let parent = {
            let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            let ready = inner
                .dirs
                .get(path)
                .is_some_and(|s| s.listing_done && !s.subtree_done && s.open == 0);
            if !ready {
                return;
            }
            let parent = close_subtree(&mut inner, path);
            let is_root = path == inner.root.as_slice();
            let Some(state) = inner.dirs.get_mut(path) else {
                return;
            };
            let mut notes = Vec::new();
            if !state.hidden && !state.skipped {
                notes.push(if is_root {
                    CheckpointNote::RootListed
                } else {
                    CheckpointNote::Dir(DirNote {
                        path: path.to_vec(),
                        dev: Some(state.dev as i64),
                        ino: Some(state.ino as i64),
                        state: "completed".into(),
                    })
                });
                notes.push(CheckpointNote::Withheld(state.delta.clone()));
                notes.push(CheckpointNote::WithheldCheck {
                    dir_path: path.to_vec(),
                    dirs: std::mem::take(&mut state.withheld_dirs),
                });
                notes.push(CheckpointNote::Subfloor {
                    path: path.to_vec(),
                    logical: state.sub_logical,
                    ondisk: state.sub_ondisk,
                });
                notes.extend(
                    std::mem::take(&mut state.mounts)
                        .into_iter()
                        .map(CheckpointNote::Mount),
                );
            }
            // Queued under the lock: a parent cannot become ready until this
            // child is closed, so its completion is queued after this one.
            if !notes.is_empty() {
                self.send(CheckpointNote::Batch(notes));
            }
            parent
        };
        if let Some(parent) = parent {
            self.try_finish(&parent);
        }
    }

    /// Count one listing error or slow directory on the nearest visible owner.
    pub(crate) fn listing_event(&self, listed: &[u8], unreadable: bool, slow: bool) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let hidden = inner.dirs.get(listed).is_some_and(|s| s.hidden);
        let owner = if hidden {
            visible_owner(&inner, listed)
        } else {
            Some(listed.to_vec())
        };
        if let Some(owner) = owner {
            if let Some(state) = inner.dirs.get_mut(&owner) {
                if unreadable {
                    state.delta.unreadable_count += 1;
                }
                if slow {
                    state.delta.slow_count += 1;
                }
            }
        }
    }

    /// Record a shared-file sighting in scan order.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn identity(
        &self,
        entry: &Entry,
        hidden: bool,
        folder: Option<&[u8]>,
        scan_first_inode: bool,
        scan_first_clone: bool,
    ) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.seq += 1;
        let seq = inner.seq;
        let ancestor = if hidden {
            // Never store a withheld folder path. Walk up to the nearest
            // visible directory, starting from the file's own path.
            let _ = folder;
            visible_owner(&inner, &entry.path)
        } else {
            folder.map(|f| f.to_vec())
        };
        drop(inner);
        self.send(CheckpointNote::Identity(CheckpointIdentity {
            seq,
            dev: entry.dev as i64,
            ino: entry.ino as i64,
            nlink: entry.nlink as i64,
            clone_id: entry.clone_id as i64,
            logical: entry.size_logical as i64,
            ondisk: entry.size_ondisk as i64,
            scan_first_inode,
            scan_first_clone,
            writer_first_inode: false,
            writer_first_clone: false,
            raw_path: if hidden {
                None
            } else {
                Some(entry.path.clone())
            },
            ancestor_path: ancestor,
            withheld: hidden,
        }));
    }

    /// Add one hidden entry to the nearest visible ancestor's delta.
    pub(crate) fn hidden_entry(&self, entry: &Entry, du: u64, dedup: u64) {
        self.hidden_logical
            .fetch_add(entry.size_logical as i64, Ordering::Relaxed);
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let Some(owner) = visible_owner(&inner, &entry.path) else {
            return;
        };
        let Some(state) = inner.dirs.get_mut(&owner) else {
            return;
        };
        state.delta.hidden_logical += entry.size_logical as i64;
        state.delta.du_ondisk += du as i64;
        state.delta.dedup_ondisk += dedup as i64;
        match entry.kind {
            Kind::File => state.delta.hidden_files += 1,
            Kind::Dir => {}
            Kind::Symlink => state.delta.hidden_symlinks += 1,
            Kind::Other => state.delta.hidden_others += 1,
        }
    }

    /// Visible non-shared sub-floor file owned by `folder`.
    pub(crate) fn subfloor(&self, folder: &[u8], entry: &Entry) {
        if entry.kind != Kind::File || entry.size_logical >= self.floor || entry.nlink > 1 {
            return;
        }
        if entry.clone_id != 0 || apple_double(&entry.path) {
            return;
        }
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(state) = inner.dirs.get_mut(folder) {
            state.sub_logical += entry.size_logical as i64;
            state.sub_ondisk += entry.size_ondisk as i64;
        }
    }

    pub(crate) fn issue(&self, issue: ScanIssue) {
        self.send(CheckpointNote::Issue(issue));
    }

    /// Hidden bytes already counted by deltas that resume kept.
    pub(crate) fn seed_hidden(&self, hidden_logical: i64) {
        self.hidden_logical.store(hidden_logical, Ordering::Relaxed);
    }

    /// Mark checkpoint directories that resume keeps, so a re-listed parent
    /// can finish without walking those children again.
    pub(crate) fn restore_kept(&self, resume: &crate::resume_walk::ResumeWalk) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let kept: Vec<Vec<u8>> = resume
            .completed
            .iter()
            .chain(resume.skipped.iter())
            .cloned()
            .collect();
        // Kept directories are never re-listed, so their parents do not wait
        // for them.
        for path in &kept {
            let parent = raw_parent(path).map(|p| p.to_vec());
            inner.dirs.entry(path.clone()).or_insert(DirState {
                parent,
                hidden: false,
                listing_done: true,
                subtree_done: true,
                skipped: resume.skipped.contains(path),
                open: 0,
                mounts: Vec::new(),
                dev: 0,
                ino: 0,
                delta: empty_delta(path),
                withheld_dirs: Vec::new(),
                sub_logical: 0,
                sub_ondisk: 0,
            });
        }
    }

    pub(crate) fn root_ids(&self, dev: u64, ino: u64) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let root = inner.root.clone();
        if let Some(state) = inner.dirs.get_mut(&root) {
            state.dev = dev;
            state.ino = ino;
        }
    }
}

/// Mark one subtree finished and return its parent. The parent stops waiting
/// for this child once.
fn close_subtree(inner: &mut Inner, path: &[u8]) -> Option<Vec<u8>> {
    let state = inner.dirs.get_mut(path)?;
    let parent = state.parent.clone();
    if !state.subtree_done {
        state.subtree_done = true;
        if let Some(parent_state) = parent.as_ref().and_then(|p| inner.dirs.get_mut(p)) {
            parent_state.open = parent_state.open.saturating_sub(1);
        }
    }
    parent
}

fn visible_owner(inner: &Inner, path: &[u8]) -> Option<Vec<u8>> {
    let mut cur = path.to_vec();
    loop {
        if inner.dirs.get(&cur).is_some_and(|s| !s.hidden) {
            return Some(cur);
        }
        if let Some(parent) = inner.dirs.get(&cur).and_then(|s| s.parent.clone()) {
            cur = parent;
            continue;
        }
        // A file path is not a tracked directory. Walk its raw parent.
        let parent = raw_parent(&cur)?;
        if parent == cur.as_slice() {
            return None;
        }
        cur = parent.to_vec();
    }
}

fn raw_parent(path: &[u8]) -> Option<&[u8]> {
    match path.iter().rposition(|b| *b == b'/') {
        Some(0) => Some(&path[..1]),
        Some(i) => Some(&path[..i]),
        None => None,
    }
}

fn empty_delta(path: &[u8]) -> WithheldDelta {
    WithheldDelta {
        path: path.to_vec(),
        hidden_logical: 0,
        du_ondisk: 0,
        dedup_ondisk: 0,
        hidden_files: 0,
        hidden_dirs: 0,
        hidden_symlinks: 0,
        hidden_others: 0,
        mount_boundaries: 0,
        unreadable_count: 0,
        slow_count: 0,
    }
}

fn mount_identity(path: &[u8]) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    let path = std::path::Path::new(std::ffi::OsStr::from_bytes(path));
    let md = std::fs::symlink_metadata(path).ok()?;
    Some((md.dev(), md.ino()))
}

fn apple_double(path: &[u8]) -> bool {
    let name = path.rsplit(|b| *b == b'/').next().unwrap_or(path);
    name.starts_with(b"._")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skipped_hidden_descendant_keeps_visible_parent_open() {
        let (tx, rx) = std::sync::mpsc::sync_channel(32);
        let scan = CheckpointScan::new(b"/r".to_vec(), 1, tx);
        scan.discover_dir(b"/r", b"/r/visible", 1, 2, false);
        scan.discover_dir(b"/r/visible", b"/r/visible/private", 1, 3, true);
        scan.listing_finished(b"/r/visible", true);
        scan.listing_finished(b"/r", true);

        // A visible ancestor was skipped after its own enumeration, while
        // a private leaf still awaited a walk. No private path can be saved
        // as a skip, so its visible parent must be walked again on resume.
        scan.skipped(b"/r/visible/private", 1, 3, true);
        let inner = scan.inner.lock().unwrap();
        assert!(!inner.dirs[b"/r/visible".as_slice()].subtree_done);
        assert!(!inner.dirs[b"/r".as_slice()].subtree_done);
        drop(inner);
        let notes: Vec<_> = rx.try_iter().collect();
        assert_eq!(notes.len(), 1);
        assert!(matches!(
            &notes[0],
            ScanMsg::Note(CheckpointNote::Dir(DirNote { path, state, .. }))
                if path == b"/r/visible" && state == "open"
        ));
    }
}
