//! Descendant-inclusive folder totals (SPEC 3.1), built during the walk.
//!
//! Each directory gets an id when it is discovered, so summing needs no path
//! hashing: a worker adds a directory's own bytes once, and `finish` folds
//! children into parents. Totals therefore exist for cancelled and partial
//! scans too, with every affected folder marked partial.
//!
//! Basis (DECISIONS.md 2026-12-24): a hardlink or APFS clone group counts
//! once per folder, for both logical and on-disk totals.

use std::collections::hash_map::Entry as Slot;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use crate::entry::{Entry, Kind};

/// Shared-content groups seen by the walk.
#[derive(Default)]
pub(crate) struct Seen {
    hardlinks: HashMap<(u64, u64), u32>,
    /// Clone IDs are only unique within a volume.
    clones: HashMap<(u64, u64), u32>,
    /// Inode keys whose scan-order first count has been recorded.
    counted_links: HashSet<(u64, u64)>,
    /// Clone keys whose scan-order first count has been recorded.
    counted_clones: HashSet<(u64, u64)>,
    /// (logical, on-disk) per group. Members of a clone group report equal
    /// sizes; the maximum keeps the result independent of walk order.
    sizes: Vec<(u64, u64)>,
    /// Whether a sighting actually contributed physical bytes, not merely
    /// whether its inode or clone ID was encountered.
    physical_counted: Vec<bool>,
    /// Groups found to be the same content: replaced group -> its replacement.
    merged: HashMap<u32, u32>,
    /// (group, containing folder)
    members: Vec<(u32, u32)>,
    /// Restored sightings that were not the first count of one of their keys.
    orphans: Vec<Orphan>,
}

struct Orphan {
    link: Option<(u64, u64)>,
    group: u32,
    ondisk: u64,
}

/// Bytes of shared files whose first-counted sighting no longer exists.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Orphaned {
    /// Missing from the hardlink-deduped total.
    pub ondisk: u64,
    /// Missing from the hardlink- and clone-deduped total.
    pub deduped: u64,
    /// Sightings restored as duplicate links that are now the only count.
    pub links: u64,
}

impl Seen {
    /// Record a shared file. Returns whether its inode and its clone group
    /// are new. `folder` is None for entries whose details stay private.
    pub(crate) fn record(&mut self, e: &Entry, folder: Option<u32>) -> (bool, bool) {
        let (inode, clone, group) = self.observe(e, folder, true, true);
        if inode && clone {
            self.claim_physical_group(group);
        }
        (inode, clone)
    }

    /// Replay one stored sighting. The group is restored for every row, but a
    /// key is marked counted only when that row was the scan-order first count.
    pub(crate) fn replay(
        &mut self,
        e: &Entry,
        folder: Option<u32>,
        first_inode: bool,
        first_clone: bool,
    ) {
        let link = (e.nlink > 1).then_some((e.dev, e.ino));
        let group = self.replay_sighting(e, folder, first_inode, first_clone);
        if (link.is_some() && !first_inode) || (e.clone_id != 0 && !first_clone) {
            self.orphans.push(Orphan {
                link,
                group,
                ondisk: e.size_ondisk,
            });
        }
    }

    /// Replay the original accounting flags, returning the content group.
    /// Also used by the rollup writer, which keeps its own orphan paths.
    pub(crate) fn replay_sighting(
        &mut self,
        e: &Entry,
        folder: Option<u32>,
        first_inode: bool,
        first_clone: bool,
    ) -> u32 {
        let (_, _, group) = self.observe(e, folder, first_inode, first_clone);
        if first_inode && first_clone {
            self.claim_physical_group(group);
        }
        group
    }

    /// True only if no member of the linked/clone group contributed bytes.
    pub(crate) fn claim_physical_group(&mut self, group: u32) -> bool {
        let group = self.resolve(group) as usize;
        !std::mem::replace(&mut self.physical_counted[group], true)
    }

    /// Count each restored file whose first sighting was in a directory that
    /// was re-listed or removed, and that the resumed walk did not see again.
    /// Call once, after the walk.
    pub(crate) fn claim_orphans(&mut self) -> Orphaned {
        let mut found = Orphaned::default();
        for orphan in std::mem::take(&mut self.orphans) {
            let new_link = orphan
                .link
                .is_some_and(|key| self.counted_links.insert(key));
            if new_link {
                found.ondisk += orphan.ondisk;
                found.links += 1;
            }
            if self.claim_physical_group(orphan.group) {
                found.deduped += orphan.ondisk;
            }
        }
        found
    }

    fn observe(
        &mut self,
        e: &Entry,
        folder: Option<u32>,
        first_inode: bool,
        first_clone: bool,
    ) -> (bool, bool, u32) {
        let clone_key = (e.clone_id != 0).then_some((e.dev, e.clone_id));
        let link_key = (e.nlink > 1).then_some((e.dev, e.ino));
        let by_clone = clone_key.and_then(|k| self.clones.get(&k)).copied();
        let by_link = link_key.and_then(|k| self.hardlinks.get(&k)).copied();
        if let (Some(a), Some(b)) = (by_clone, by_link) {
            self.merge(a, b);
        }
        let group = by_clone.or(by_link).unwrap_or_else(|| {
            self.sizes.push((0, 0));
            self.physical_counted.push(false);
            (self.sizes.len() - 1) as u32
        });
        if let Some(key) = clone_key {
            insert_new(&mut self.clones, key, group);
        }
        if let Some(key) = link_key {
            insert_new(&mut self.hardlinks, key, group);
        }
        let new_clone = clone_key.is_none_or(|key| first_clone && self.counted_clones.insert(key));
        let new_link = link_key.is_none_or(|key| first_inode && self.counted_links.insert(key));
        if let Some(folder) = folder {
            let size = &mut self.sizes[group as usize];
            size.0 = size.0.max(e.size_logical);
            size.1 = size.1.max(e.size_ondisk);
            if self.members.last() != Some(&(group, folder)) {
                self.members.push((group, folder));
            }
        }
        (new_link, new_clone, group)
    }

    /// One inode can sit in two groups: a directory read without clone IDs
    /// files it by inode, a later bulk read by an existing clone group.
    fn merge(&mut self, a: u32, b: u32) {
        let (keep, gone) = (self.resolve(a), self.resolve(b));
        if keep != gone {
            let size = self.sizes[gone as usize];
            let kept = &mut self.sizes[keep as usize];
            *kept = (kept.0.max(size.0), kept.1.max(size.1));
            self.physical_counted[keep as usize] |= self.physical_counted[gone as usize];
            self.merged.insert(gone, keep);
        }
    }

    fn resolve(&self, mut group: u32) -> u32 {
        while let Some(next) = self.merged.get(&group) {
            group = *next;
        }
        group
    }

    /// Point every member at its final group, sorted by group.
    fn settle(&mut self) {
        if !self.merged.is_empty() {
            let mut members = std::mem::take(&mut self.members);
            for (group, _) in &mut members {
                let last = self.resolve(*group);
                let size = self.sizes[*group as usize];
                let kept = &mut self.sizes[last as usize];
                *kept = (kept.0.max(size.0), kept.1.max(size.1));
                *group = last;
            }
            self.members = members;
        }
        self.members.sort_unstable();
    }
}

fn insert_new(map: &mut HashMap<(u64, u64), u32>, key: (u64, u64), group: u32) -> bool {
    match map.entry(key) {
        Slot::Occupied(_) => false,
        Slot::Vacant(slot) => {
            slot.insert(group);
            true
        }
    }
}

struct Node {
    name: Box<[u8]>,
    parent: u32,
    hidden: bool,
    /// Some descendant bytes are missing from the totals.
    partial: bool,
    /// The totals include a hardlink or clone group.
    shared: bool,
    /// Another volume is mounted here; its contents are not walked.
    mount_point: bool,
    dataless: bool,
    dev: u64,
    ino: u64,
    nlink: u64,
    birth_ns: u64,
    mtime_ns: u64,
    ctime_ns: u64,
    logical: u64,
    ondisk: u64,
}

/// One folder with its totals in `entry.size_logical` / `entry.size_ondisk`.
#[derive(Clone, Debug)]
pub struct FolderTotal {
    pub entry: Entry,
    /// The totals are a lower bound: something below was unreadable, skipped,
    /// private to another user, on another volume mounted at this folder, or
    /// not reached before cancellation.
    pub partial: bool,
    /// The totals include hardlinked or cloned files.
    pub shared: bool,
}

impl FolderTotal {
    /// `entries.folder_partial`: bit 0 = lower bound, bit 1 = shared content.
    pub(crate) fn flags(&self) -> i64 {
        i64::from(self.partial) | i64::from(self.shared) << 1
    }
}

/// Every folder of one scan. Node 0 is the scan root; a parent's id is always
/// lower than its children's.
pub struct FolderTree {
    root: Vec<u8>,
    nodes: Vec<Node>,
    /// Raw path to node id, so a resumed listing reuses a restored node.
    index: HashMap<Vec<u8>, u32>,
}

impl FolderTree {
    pub(crate) const ROOT: u32 = 0;

    pub(crate) fn new(root: Vec<u8>) -> FolderTree {
        let mut index = HashMap::new();
        index.insert(root.clone(), Self::ROOT);
        FolderTree {
            root,
            index,
            nodes: vec![Node {
                name: Box::default(),
                parent: 0,
                hidden: false,
                partial: true,
                shared: false,
                mount_point: false,
                dataless: false,
                dev: 0,
                ino: 0,
                nlink: 0,
                birth_ns: 0,
                mtime_ns: 0,
                ctime_ns: 0,
                logical: 0,
                ondisk: 0,
            }],
        }
    }

    /// Register a discovered folder. It stays partial until it has been read
    /// completely. A `mount_point` folder is never read, so its own size stays
    /// a lower bound, but other volumes are out of scope for its parents.
    pub(crate) fn add(&mut self, parent: u32, e: &Entry, hidden: bool, mount_point: bool) -> u32 {
        let start = e.path.iter().rposition(|b| *b == b'/').map_or(0, |i| i + 1);
        self.nodes.push(Node {
            name: e.path[start..].into(),
            parent,
            hidden,
            partial: true,
            shared: false,
            mount_point,
            dataless: e.dataless,
            dev: e.dev,
            ino: e.ino,
            nlink: e.nlink,
            birth_ns: e.birth_ns,
            mtime_ns: e.mtime_ns,
            ctime_ns: e.ctime_ns,
            logical: 0,
            ondisk: 0,
        });
        let id = (self.nodes.len() - 1) as u32;
        self.index.insert(e.path.clone(), id);
        id
    }

    /// Raw path of one folder node.
    pub(crate) fn path_of(&self, id: u32) -> Vec<u8> {
        self.path(id)
    }

    /// Reuse a restored folder when the resumed listing rediscovers it.
    pub(crate) fn add_or_reuse(
        &mut self,
        parent: u32,
        e: &Entry,
        hidden: bool,
        mount_point: bool,
    ) -> u32 {
        if let Some(id) = self.index.get(&e.path).copied() {
            // A restored node may predate its own listing. Take the values
            // the walk just read.
            let node = &mut self.nodes[id as usize];
            node.dev = e.dev;
            node.ino = e.ino;
            node.dataless = e.dataless;
            node.nlink = e.nlink;
            node.birth_ns = e.birth_ns;
            node.mtime_ns = e.mtime_ns;
            node.ctime_ns = e.ctime_ns;
            return id;
        }
        self.add(parent, e, hidden, mount_point)
    }

    /// Look up a restored folder by raw path.
    pub(crate) fn id_of(&self, path: &[u8]) -> Option<u32> {
        self.index.get(path).copied()
    }

    /// Record own bytes on a restored node. Finish folds children later.
    pub(crate) fn set_own(&mut self, id: u32, logical: u64, ondisk: u64, shared: bool) {
        let n = &mut self.nodes[id as usize];
        n.logical = logical;
        n.ondisk = ondisk;
        n.shared = shared;
        n.partial = false;
    }

    /// Mark a restored node partial without changing its own bytes.
    pub(crate) fn mark_partial(&mut self, id: u32) {
        self.nodes[id as usize].partial = true;
    }

    /// Fold own bytes into ancestors, then add each shared group once to every
    /// distinct folder above any of its members.
    pub(crate) fn finish(&mut self, seen: &mut Seen) {
        for id in (1..self.nodes.len()).rev() {
            let (parent, logical, ondisk, partial) = {
                let n = &self.nodes[id];
                (
                    n.parent as usize,
                    n.logical,
                    n.ondisk,
                    n.partial && !n.mount_point,
                )
            };
            let p = &mut self.nodes[parent];
            p.logical = p.logical.saturating_add(logical);
            p.ondisk = p.ondisk.saturating_add(ondisk);
            p.partial |= partial;
        }
        seen.settle();
        let mut visited = vec![u32::MAX; self.nodes.len()];
        for &(group, folder) in &seen.members {
            let (logical, ondisk) = seen.sizes[group as usize];
            let mut id = folder;
            while visited[id as usize] != group {
                visited[id as usize] = group;
                let n = &mut self.nodes[id as usize];
                n.logical = n.logical.saturating_add(logical);
                n.ondisk = n.ondisk.saturating_add(ondisk);
                n.shared = true;
                id = n.parent; // the root is its own parent
            }
        }
    }

    fn path(&self, id: u32) -> Vec<u8> {
        let mut chain = Vec::new();
        let mut cur = id;
        while cur != Self::ROOT {
            let n = &self.nodes[cur as usize];
            chain.push(&n.name);
            cur = n.parent;
        }
        let mut path = self.root.clone();
        for name in chain.into_iter().rev() {
            if path.last() != Some(&b'/') {
                path.push(b'/');
            }
            path.extend_from_slice(name);
        }
        path
    }

    fn total(&self, id: u32) -> FolderTotal {
        let n = &self.nodes[id as usize];
        FolderTotal {
            entry: Entry {
                path: self.path(id),
                dev: n.dev,
                ino: n.ino,
                clone_id: 0,
                kind: Kind::Dir,
                nlink: n.nlink,
                size_logical: n.logical,
                size_ondisk: n.ondisk,
                birth_ns: n.birth_ns,
                mtime_ns: n.mtime_ns,
                ctime_ns: n.ctime_ns,
                dataless: n.dataless,
                sparse: false,
                mount_point: false,
            },
            partial: n.partial,
            shared: n.shared,
        }
    }

    pub fn root_total(&self) -> FolderTotal {
        self.total(Self::ROOT)
    }

    /// Every folder below the root whose details may be shown (FR-013).
    pub fn folders(&self) -> impl Iterator<Item = FolderTotal> + '_ {
        self.visible().map(|id| self.total(id))
    }

    /// How many folders `folders` would yield, without building their rows.
    pub fn visible_count(&self) -> usize {
        self.visible().count()
    }

    /// Folders the walk did not enter because another volume is mounted there.
    pub(crate) fn mount_points(&self) -> impl Iterator<Item = Vec<u8>> + '_ {
        (1..self.nodes.len() as u32)
            .filter(|id| self.nodes[*id as usize].mount_point)
            .map(|id| self.path(id))
    }

    fn visible(&self) -> impl Iterator<Item = u32> + '_ {
        (1..self.nodes.len() as u32).filter(|id| !self.nodes[*id as usize].hidden)
    }

    /// The `limit` largest folders plus the `limit` most recently created
    /// ones, without duplicates: the same two caps the live list keeps.
    pub fn top_folders(&self, limit: usize) -> Vec<FolderTotal> {
        let largest = |id: &u32| {
            let n = &self.nodes[*id as usize];
            n.logical.max(n.ondisk)
        };
        let newest = |id: &u32| {
            let n = &self.nodes[*id as usize];
            if n.birth_ns > 0 {
                n.birth_ns
            } else {
                n.mtime_ns
            }
        };
        let mut picked = self.top_by(limit, largest);
        picked.extend(self.top_by(limit, newest));
        picked.sort_unstable();
        picked.dedup();
        picked.into_iter().map(|id| self.total(id)).collect()
    }

    fn top_by(&self, limit: usize, key: impl Fn(&u32) -> u64) -> Vec<u32> {
        let mut ids: Vec<u32> = self.visible().collect();
        if limit > 0 && ids.len() > limit {
            ids.select_nth_unstable_by_key(limit - 1, |id| std::cmp::Reverse(key(id)));
        }
        ids.truncate(limit);
        ids
    }
}

/// One directory's own bytes, committed to the tree when the worker leaves
/// the directory by any route (including cancellation or a panic).
pub(crate) struct DirSums<'a> {
    tree: &'a Mutex<FolderTree>,
    pub(crate) id: u32,
    logical: u64,
    ondisk: u64,
    /// Set only after the directory was read to its end without errors.
    pub(crate) complete: bool,
    /// Bytes were left out because another user owns them (FR-013).
    pub(crate) withheld: bool,
}

impl<'a> DirSums<'a> {
    pub(crate) fn new(tree: &'a Mutex<FolderTree>, id: u32) -> DirSums<'a> {
        DirSums {
            tree,
            id,
            logical: 0,
            ondisk: 0,
            complete: false,
            withheld: false,
        }
    }

    pub(crate) fn add(&mut self, e: &Entry) {
        self.logical = self.logical.saturating_add(e.size_logical);
        self.ondisk = self.ondisk.saturating_add(e.size_ondisk);
    }
}

impl Drop for DirSums<'_> {
    fn drop(&mut self) {
        let mut tree = self.tree.lock().unwrap_or_else(|p| p.into_inner());
        let n = &mut tree.nodes[self.id as usize];
        n.logical = self.logical;
        n.ondisk = self.ondisk;
        n.partial = !self.complete || self.withheld;
    }
}

#[cfg(test)]
#[path = "folder_totals_tests.rs"]
mod tests;
