//! Batch delivery to the consumer callback (outside every engine lock).

use std::ffi::CString;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::Arc;

use crate::abi_types::DiskEntry;
use crate::entry::{Entry, Kind};
use crate::{Cb, DbMsg};

pub(crate) struct Batch {
    pub(crate) cb: Cb,
    pub(crate) cancel: Arc<AtomicBool>,
    pub(crate) paths: Vec<CString>,
    pub(crate) entries: Vec<DiskEntry>,
    pub(crate) rust_entries: Vec<Entry>,
    pub(crate) db_tx: Option<SyncSender<DbMsg>>,
}
// DiskEntry holds raw path pointers, but they point into `paths` and are only
// used on the callback thread; the batch itself moves under a mutex.
unsafe impl Send for Batch {}

impl Batch {
    pub(crate) const MAX: usize = 512;
    pub(crate) fn push(&mut self, e: &Entry) {
        let Ok(path) = CString::new(e.path.clone()) else {
            return; // interior NUL cannot come from the OS
        };
        self.entries.push(DiskEntry {
            path: path.as_ptr(),
            path_len: path.as_bytes().len() as u32,
            kind: e.kind as u8,
            folder_size: 0,
            dev: e.dev,
            ino: e.ino,
            clone_id: e.clone_id,
            nlink: e.nlink,
            size_logical: e.size_logical,
            size_ondisk: e.size_ondisk,
            birth_unix_ns: e.birth_ns,
            mtime_unix_ns: e.mtime_ns,
        });
        self.paths.push(path);
        // Folders reach the store after the walk, together with their totals.
        if self.db_tx.is_some() && e.kind != Kind::Dir {
            self.rust_entries.push(e.clone());
        }
    }

    pub(crate) fn full(&self) -> bool {
        self.entries.len() >= Self::MAX
    }

    /// Remove the pending batch, if any, so the callback can run without
    /// holding the mutex.
    pub(crate) fn take(&mut self) -> Option<InFlight> {
        if self.entries.is_empty() {
            return None;
        }
        Some(InFlight {
            entries: std::mem::take(&mut self.entries),
            paths: std::mem::take(&mut self.paths),
            rust_entries: std::mem::take(&mut self.rust_entries),
        })
    }
}

pub(crate) struct InFlight {
    pub(crate) entries: Vec<DiskEntry>,
    // Owns the memory the entry path pointers point into.
    pub(crate) paths: Vec<CString>,
    pub(crate) rust_entries: Vec<Entry>,
}

/// Invoke the foreign callback (and hand the batch to the DB thread) with no
/// engine mutex held.
pub(crate) fn deliver(
    flight: InFlight,
    cb: Cb,
    db_tx: Option<SyncSender<DbMsg>>,
    cancel: &AtomicBool,
) {
    let InFlight {
        entries,
        paths,
        rust_entries,
    } = flight;
    let r = (cb.f)(entries.as_ptr(), entries.len(), cb.user);
    if let Some(tx) = db_tx {
        // Bounded channel: backpressure here is intended.
        let _ = tx.send(DbMsg::Batch(rust_entries));
    }
    // The callback is done; its path pointers can go now.
    drop(paths);
    drop(entries);
    if r != 0 {
        cancel.store(true, Ordering::Relaxed);
    }
}
