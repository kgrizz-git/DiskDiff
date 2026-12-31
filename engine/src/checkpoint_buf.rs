//! Coalesced checkpoint buffer for one persist scan.
//!
//! Entries and notes arrive in scan order. A directory completion is committed
//! only after that directory's visible entries are in the same buffer. Commits
//! happen at 512 pending rows, every 2 seconds, and on cancel or finish.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::checkpoint_note::{CheckpointNote, DirNote};
use crate::db::seal::RollupTopUp;
use crate::db::{month_bucket, MimeBucket};
use crate::db::{
    CheckpointCommit, CheckpointCounters, CheckpointDir, CheckpointIdentity, CheckpointIssue,
    CheckpointManifest, CheckpointRollup, Store, StoreResult, SubfloorSum,
};
use crate::entry::{Entry, Kind};
use crate::writer::split_raw;

const COMMIT_ROWS: usize = 512;
/// Stored non-UTF-8 path samples per run, matching the snapshot writer.
const NON_UTF8_CAP: usize = 1000;
const COMMIT_EVERY: Duration = Duration::from_secs(2);

/// Identity and floor for the manifest written with each commit.
pub(crate) struct CheckpointSpec {
    pub run_id: i64,
    pub snapshot_id: i64,
    pub container_id: String,
    pub root: Vec<u8>,
    pub root_dev: u64,
    pub volume_uuid: String,
    pub engine_version: String,
    pub floor_bytes: u64,
    pub prune_mounts: bool,
}

#[derive(Default, Clone)]
struct RollupAgg {
    files: i64,
    logical: i64,
    ondisk: i64,
    newest_birth: i64,
    newest_mtime: i64,
}

/// Pending checkpoint rows since the previous commit.
pub(crate) struct CheckpointBuf {
    spec: CheckpointSpec,
    entries: Vec<Entry>,
    dirs: Vec<CheckpointDir>,
    identities: Vec<CheckpointIdentity>,
    withheld: Vec<crate::db::WithheldDelta>,
    subfloor: Vec<SubfloorSum>,
    mounts: Vec<crate::db::MountRow>,
    checks: Vec<crate::db::WithheldCheck>,
    issues: Vec<CheckpointIssue>,
    complete_dirs: Vec<Vec<u8>>,
    root_listed: bool,
    rollups: HashMap<(Vec<u8>, String, MimeBucket), RollupAgg>,
    dirty_rollups: HashSet<(Vec<u8>, String, MimeBucket)>,
    seen_small: HashSet<(u64, u64)>,
    seen_small_clones: HashSet<(u64, u64)>,
    /// Non-shared sub-floor sums for directories whose rollups have been seen.
    /// Updated into the checkpoint whenever those rollups flush.
    sub_sums: HashMap<Vec<u8>, (i64, i64)>,
    pending_identity: HashMap<Vec<u8>, usize>,
    /// Non-UTF-8 path samples this run already holds.
    non_utf8: usize,
    /// Restored small files that were not the first counted sighting.
    orphans: Vec<CheckpointIdentity>,
    /// Writer-order first-count flags, kept for the whole scan so an identity
    /// note can arrive after its entry has already been committed.
    writer_flags: HashMap<Vec<u8>, (bool, bool)>,
    counters: CheckpointCounters,
    /// Highest identity sequence stored before this walk. The walk numbers
    /// from one, so its rows are offset past the earlier ones.
    seq_base: i64,
    last_commit: Instant,
    wrote: bool,
}

impl CheckpointBuf {
    pub(crate) fn new(spec: CheckpointSpec) -> Self {
        Self {
            spec,
            entries: Vec::new(),
            dirs: Vec::new(),
            identities: Vec::new(),
            withheld: Vec::new(),
            subfloor: Vec::new(),
            mounts: Vec::new(),
            checks: Vec::new(),
            issues: Vec::new(),
            complete_dirs: Vec::new(),
            root_listed: false,
            rollups: HashMap::new(),
            dirty_rollups: HashSet::new(),
            seen_small: HashSet::new(),
            seen_small_clones: HashSet::new(),
            sub_sums: HashMap::new(),
            pending_identity: HashMap::new(),
            orphans: Vec::new(),
            non_utf8: 0,
            writer_flags: HashMap::new(),
            counters: CheckpointCounters::default(),
            seq_base: 0,
            last_commit: Instant::now(),
            wrote: false,
        }
    }

    /// Record one visible entry. Small files update rollups; others are stored.
    pub(crate) fn push_entry(&mut self, entry: Entry) {
        self.counters.entries += 1;
        self.counters.logical += entry.size_logical as i64;
        self.counters.ondisk += entry.size_ondisk as i64;
        if std::str::from_utf8(&entry.path).is_err() {
            self.note_non_utf8(&entry.path);
        }
        if is_small(&entry, self.spec.floor_bytes) {
            let flags = self.observe_small(&entry);
            if entry.nlink > 1 || entry.clone_id != 0 {
                self.writer_flags.insert(entry.path.clone(), flags);
                self.stamp_writer_flags(&entry.path);
            }
            self.add_rollup(&entry, flags.0 && flags.1);
            self.add_subfloor(&entry);
            return;
        }
        self.entries.push(entry);
    }

    /// Record one checkpoint note produced after its entries.
    pub(crate) fn push_note(&mut self, note: CheckpointNote) {
        match note {
            CheckpointNote::Dir(dir) => self.push_dir(dir),
            // Applied before the next commit check, so one transaction holds
            // a completion mark and everything that depends on it.
            CheckpointNote::Batch(notes) => {
                for note in notes {
                    self.push_note(note);
                }
            }
            CheckpointNote::Identity(mut id) => {
                id.seq += self.seq_base;
                if let Some(path) = id.raw_path.clone() {
                    if let Some((inode, clone)) = self.writer_flags.get(&path).copied() {
                        id.writer_first_inode = inode;
                        id.writer_first_clone = clone;
                    } else {
                        self.pending_identity.insert(path, self.identities.len());
                    }
                }
                self.identities.push(id);
            }
            CheckpointNote::Withheld(delta) => {
                self.counters.hidden_logical += delta.hidden_logical;
                self.counters.unreadable += delta.unreadable_count;
                self.counters.slow += delta.slow_count;
                self.counters.mount_boundaries += delta.mount_boundaries;
                self.withheld.push(delta);
            }
            CheckpointNote::Mount(row) => self.mounts.push(row),
            CheckpointNote::Issue(issue) => self.issues.push(issue_row(&issue)),
            CheckpointNote::WithheldCheck { dir_path, dirs } => {
                self.checks
                    .push(crate::db::WithheldCheck { dir_path, dirs });
            }
            CheckpointNote::Subfloor {
                path,
                logical,
                ondisk,
            } => self.subfloor.push(SubfloorSum {
                path,
                logical,
                ondisk,
            }),
            CheckpointNote::RootListed => self.root_listed = true,
        }
    }

    fn push_dir(&mut self, dir: DirNote) {
        if dir.state == "completed" {
            self.complete_dirs.push(dir.path.clone());
        }
        if dir.state == "skipped" {
            self.counters.skipped += 1;
        }
        self.dirs.push(CheckpointDir {
            path: dir.path,
            dev: dir.dev,
            ino: dir.ino,
            state: if dir.state == "completed" {
                "open".into()
            } else {
                dir.state
            },
        });
    }

    fn observe_small(&mut self, entry: &Entry) -> (bool, bool) {
        let first_inode = entry.nlink <= 1 || self.seen_small.insert((entry.dev, entry.ino));
        let first_clone =
            entry.clone_id == 0 || self.seen_small_clones.insert((entry.dev, entry.clone_id));
        (first_inode, first_clone)
    }

    fn stamp_writer_flags(&mut self, path: &[u8]) {
        let Some(idx) = self.pending_identity.remove(path) else {
            return;
        };
        let Some((inode, clone)) = self.writer_flags.get(path).copied() else {
            return;
        };
        if let Some(id) = self.identities.get_mut(idx) {
            id.writer_first_inode = inode;
            id.writer_first_clone = clone;
        }
    }

    /// Count a visible non-shared small file in its folder's sub-floor sum.
    fn add_subfloor(&mut self, entry: &Entry) {
        if entry.nlink > 1 || entry.clone_id != 0 {
            return;
        }
        let (parent, _) = split_raw(&entry.path);
        let slot = self.sub_sums.entry(parent.to_vec()).or_insert((0, 0));
        slot.0 += entry.size_logical as i64;
        slot.1 += entry.size_ondisk as i64;
    }

    /// Store the current sub-floor sum for every directory whose rollups flush.
    fn flush_subfloor(&mut self) {
        let mut parents = HashSet::new();
        for (parent, _, _) in &self.dirty_rollups {
            parents.insert(parent.clone());
        }
        for parent in parents {
            let (logical, ondisk) = self.sub_sums.get(&parent).copied().unwrap_or((0, 0));
            self.subfloor.retain(|row| row.path != parent);
            self.subfloor.push(SubfloorSum {
                path: parent,
                logical,
                ondisk,
            });
        }
    }

    fn add_rollup(&mut self, entry: &Entry, count_bytes: bool) {
        let (parent, name) = split_raw(&entry.path);
        let mime = MimeBucket::of(&String::from_utf8_lossy(name));
        let birth_s = entry.birth_ns / 1_000_000_000;
        let mtime_s = (entry.mtime_ns / 1_000_000_000) as i64;
        let key = (parent.to_vec(), created_bucket(entry), mime);
        let agg = self.rollups.entry(key.clone()).or_default();
        agg.files += 1;
        agg.logical += entry.size_logical as i64;
        if count_bytes {
            agg.ondisk += entry.size_ondisk as i64;
        }
        agg.newest_birth = agg.newest_birth.max(if entry.birth_ns > 0 {
            birth_s as i64
        } else {
            0
        });
        agg.newest_mtime = agg.newest_mtime.max(mtime_s);
        self.dirty_rollups.insert(key);
    }

    /// Samples an earlier walk of this run stored still count toward the cap.
    pub(crate) fn seed_non_utf8(&mut self, stored: usize) {
        self.non_utf8 = stored;
    }

    fn note_non_utf8(&mut self, raw: &[u8]) {
        if self.non_utf8 >= NON_UTF8_CAP {
            return;
        }
        self.non_utf8 += 1;
        let mut hex = String::with_capacity(raw.len() * 2);
        for b in raw {
            hex.push_str(&format!("{b:02x}"));
        }
        let display = String::from_utf8_lossy(raw);
        self.issues.push(CheckpointIssue {
            path: hex,
            raw_path: raw.to_vec(),
            kind: "non_utf8_path".into(),
            detail: format!("display={display}"),
            skipped: 1,
        });
    }

    fn pending_rows(&self) -> usize {
        self.entries.len()
            + self.dirs.len()
            + self.identities.len()
            + self.issues.len()
            + self.dirty_rollups.len()
    }

    pub(crate) fn due(&self) -> bool {
        self.pending_rows() >= COMMIT_ROWS || self.last_commit.elapsed() >= COMMIT_EVERY
    }

    /// Commit pending rows when the buffer is due or `force` is set.
    pub(crate) fn commit(&mut self, store: &mut Store, force: bool) -> StoreResult<()> {
        if !force && !self.due() {
            return Ok(());
        }
        if self.pending_rows() == 0 && !self.root_listed && self.complete_dirs.is_empty() {
            self.last_commit = Instant::now();
            return Ok(());
        }
        for id in &mut self.identities {
            if let Some(path) = &id.raw_path {
                if let Some((inode, clone)) = self.writer_flags.get(path).copied() {
                    id.writer_first_inode = inode;
                    id.writer_first_clone = clone;
                }
            }
        }
        self.flush_subfloor();
        let rollups = self
            .dirty_rollups
            .iter()
            .filter_map(|key| {
                self.rollups.get(key).map(|agg| CheckpointRollup {
                    parent: key.0.clone(),
                    created_bucket: key.1.clone(),
                    mime_bucket: key.2.as_str().to_string(),
                    file_count: agg.files,
                    total_logical: agg.logical,
                    total_ondisk: agg.ondisk,
                    newest_birth: agg.newest_birth,
                    newest_mtime: agg.newest_mtime,
                })
            })
            .collect();
        let commit = CheckpointCommit {
            run_id: self.spec.run_id,
            snapshot_id: self.spec.snapshot_id,
            container_id: self.spec.container_id.clone(),
            manifest: CheckpointManifest {
                version: 1,
                root: self.spec.root.clone(),
                container_id: self.spec.container_id.clone(),
                root_dev: self.spec.root_dev,
                volume_uuid: self.spec.volume_uuid.clone(),
                engine_version: self.spec.engine_version.clone(),
                floor_bytes: self.spec.floor_bytes,
                prune_mounts: self.spec.prune_mounts,
                counters: self.counters.clone(),
            },
            entries: std::mem::take(&mut self.entries),
            rollups,
            issues: std::mem::take(&mut self.issues),
            dirs: std::mem::take(&mut self.dirs),
            identities: std::mem::take(&mut self.identities),
            withheld: std::mem::take(&mut self.withheld),
            subfloor: std::mem::take(&mut self.subfloor),
            mounts: std::mem::take(&mut self.mounts),
            withheld_checks: std::mem::take(&mut self.checks),
            complete_dirs: std::mem::take(&mut self.complete_dirs),
            root_listed: self.root_listed,
        };
        if store.commit_checkpoint(&commit)? {
            self.wrote = true;
        }
        self.dirty_rollups.clear();
        self.pending_identity.clear();
        self.last_commit = Instant::now();
        Ok(())
    }

    /// Replace manifest counters with the finished scan's totals.
    pub(crate) fn set_counters(&mut self, counters: CheckpointCounters) {
        self.counters = counters;
    }

    /// Hidden logical bytes accumulated from withheld deltas.
    pub(crate) fn hidden_logical(&self) -> i64 {
        self.counters.hidden_logical
    }

    /// Start from the totals resume rebuilt, so a crash before finish does
    /// not leave the manifest holding only what this walk saw.
    pub(crate) fn seed_counters(&mut self, counters: CheckpointCounters) {
        self.counters = counters;
    }

    /// Rollup bytes still owed to restored small files whose counted sighting
    /// was removed and was not seen again. Call once, after the last entry.
    pub(crate) fn orphan_rollup_bytes(&mut self) -> Vec<RollupTopUp> {
        let mut owed = Vec::new();
        for id in std::mem::take(&mut self.orphans) {
            let Some(path) = id.raw_path.as_deref() else {
                continue;
            };
            let (parent, name) = split_raw(path);
            if name.starts_with(b"._") {
                continue;
            }
            let dev = id.dev as u64;
            let new_link = id.nlink > 1 && self.seen_small.insert((dev, id.ino as u64));
            let uncounted = if id.clone_id != 0 {
                self.seen_small_clones.insert((dev, id.clone_id as u64))
            } else {
                new_link
            };
            if uncounted {
                // The identity row has no times, so read them from the file.
                let file = Path::new(OsStr::from_bytes(path));
                let month = std::fs::symlink_metadata(file)
                    .ok()
                    .map(|md| created_bucket(&Entry::from_metadata(file, &md)));
                owed.push(RollupTopUp {
                    month: month.unwrap_or_default(),
                    parent: parent.to_vec(),
                    mime: MimeBucket::of(&String::from_utf8_lossy(name)).as_str(),
                    ondisk: id.ondisk,
                });
            }
        }
        owed
    }

    /// Seed writer-order dedupe from identity rows that survived resume.
    pub(crate) fn seed_writer(&mut self, identities: &[CheckpointIdentity]) {
        self.seq_base = identities.iter().map(|id| id.seq).max().unwrap_or(0);
        for id in identities {
            let small = !id.withheld && (id.logical as u64) < self.spec.floor_bytes;
            let later = (id.nlink > 1 && !id.writer_first_inode)
                || (id.clone_id != 0 && !id.writer_first_clone);
            if small && later {
                self.orphans.push(id.clone());
            }
            if id.withheld || !id.writer_first_inode && !id.writer_first_clone {
                continue;
            }
            if id.writer_first_inode {
                self.seen_small.insert((id.dev as u64, id.ino as u64));
            }
            if id.clone_id != 0 && id.writer_first_clone {
                self.seen_small_clones
                    .insert((id.dev as u64, id.clone_id as u64));
            }
        }
    }
}

/// The rollup month of a file: its birth time, or its mtime without one.
fn created_bucket(entry: &Entry) -> String {
    let ns = if entry.birth_ns > 0 {
        entry.birth_ns
    } else {
        entry.mtime_ns
    };
    month_bucket(ns / 1_000_000_000)
}

fn is_small(entry: &Entry, floor: u64) -> bool {
    let name = split_raw(&entry.path).1;
    entry.kind == Kind::File && entry.size_logical < floor && !name.starts_with(b"._")
}

fn issue_row(issue: &crate::issues::ScanIssue) -> CheckpointIssue {
    CheckpointIssue {
        path: issue.path.clone(),
        raw_path: issue.raw.clone(),
        kind: "scan".into(),
        detail: issue.detail.clone(),
        skipped: i64::from(issue.detail.starts_with("skipped")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buf() -> CheckpointBuf {
        CheckpointBuf::new(CheckpointSpec {
            run_id: 1,
            snapshot_id: 1,
            container_id: "c".into(),
            root: b"/r".to_vec(),
            root_dev: 1,
            volume_uuid: "u".into(),
            engine_version: "e".into(),
            floor_bytes: 1,
            prune_mounts: true,
        })
    }

    fn file(i: usize) -> Entry {
        Entry {
            path: format!("/r/{i}").into_bytes(),
            dev: 1,
            ino: i as u64,
            clone_id: 0,
            kind: Kind::File,
            nlink: 1,
            size_logical: 10,
            size_ondisk: 10,
            birth_ns: 0,
            mtime_ns: 0,
            ctime_ns: 0,
            dataless: false,
            sparse: false,
            mount_point: false,
        }
    }

    #[test]
    fn a_commit_is_due_at_the_row_limit() {
        let mut buf = buf();
        for i in 1..COMMIT_ROWS {
            buf.push_entry(file(i));
        }
        assert!(!buf.due());
        buf.push_entry(file(COMMIT_ROWS));
        assert!(buf.due());
    }

    #[test]
    fn non_utf8_samples_stop_at_the_cap_including_stored_ones() {
        let mut buf = buf();
        buf.seed_non_utf8(NON_UTF8_CAP - 1);
        for i in 0..3 {
            let mut entry = file(i);
            entry.path.push(0xff);
            buf.push_entry(entry);
        }
        assert_eq!(buf.issues.len(), 1);
    }

    #[test]
    fn a_commit_is_due_after_the_interval() {
        let mut buf = buf();
        buf.push_entry(file(1));
        assert!(!buf.due());
        buf.last_commit = Instant::now() - COMMIT_EVERY;
        assert!(buf.due());
    }
}
