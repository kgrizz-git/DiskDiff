import DiskScan
import Foundation

/// One usable incomplete checkpoint returned by the engine.
struct RestoredCheckpoint {
    var runId: Int64
    var root: String
    var blocked: Bool
    var status: Int32
    var floorBytes: UInt64
    var pruneMounts: Bool
    var entries: UInt64
    var logical: UInt64
    var ondisk: UInt64
    var unreadable: UInt64
    var skipped: UInt64
}

/// A checkpoint with its stored rows and recomputed folder totals.
struct LoadedCheckpoint {
    var found: RestoredCheckpoint
    var rows: [EntryRow]
    /// Saved files and other non-folders, including those not in `rows`.
    var savedFiles: UInt64
    var folders: [EntryRow]
    var visibleFolders: Int
}

extension ScanModel {
    /// Restore the newest usable checkpoint, even when the folder field still
    /// shows the default home directory. Does not enable the saved-query path.
    func restoreLatestCheckpoint(completion: (() -> Void)? = nil) {
        guard !running, !hasScanned else {
            completion?()
            return
        }
        loadCheckpointInBackground(root: nil, keeping: nil, completion: completion)
    }

    /// Show the checkpoint for a root the user chose. `keeping` preserves a
    /// message about why a scan of that root did not start.
    func showCheckpoint(
        for root: String, keeping message: String? = nil, completion: (() -> Void)? = nil
    ) {
        guard !running, !root.isEmpty else {
            completion?()
            return
        }
        loadCheckpointInBackground(
            root: Self.withoutTrailingSlash(root), keeping: message, completion: completion
        )
    }

    /// The engine stores a root without a trailing slash, and the container
    /// key and checkpoint lookup must match it.
    static func withoutTrailingSlash(_ root: String) -> String {
        var trimmed = Substring(root)
        while trimmed.count > 1, trimmed.hasSuffix("/") {
            trimmed = trimmed.dropLast()
        }
        return String(trimmed)
    }

    static func startFailure(_ result: Int32) -> String {
        switch result {
        case -4: return "Scan did not start: owner identity is unavailable"
        case -5: return "Scan did not start: another scan of this folder is running"
        default: return "start failed rc=\(result)"
        }
    }

    static func resumeFailure(_ result: Int32) -> String {
        switch result {
        case -3: return "Resume did not start: the saved scan could not be read"
        case -4: return "Resume did not start: owner identity is unavailable"
        // -5 covers every refusal, so the wording stays general.
        case -5: return "Resume refused: something changed since this scan was saved,"
            + " or another scan is running"
        default: return "Resume did not start: rc=\(result)"
        }
    }

    /// Read off the main thread. The result is dropped if a scan or a newer
    /// load replaced what is on screen in the meantime.
    private func loadCheckpointInBackground(
        root: String?, keeping message: String?, completion: (() -> Void)?
    ) {
        checkpointLoad += 1
        let token = checkpointLoad
        let store = Self.storeURL.path
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let loaded = Self.loadCheckpoint(store: store, root: root)
            let code = loaded == nil ? Self.lookupCode(store: store, root: root) : 0
            DispatchQueue.main.async {
                defer { completion?() }
                guard let self, self.checkpointLoad == token, !self.running else { return }
                if let loaded {
                    self.applyRestoredCheckpoint(loaded)
                    if let message { self.status = message }
                } else if code == 0 {
                    self.status = "Checkpoint could not be read"
                } else if code == -6, self.checkpointBlocked, root == self.scanRoot {
                    // The store was read and holds nothing for this folder. A store
                    // error keeps the block.
                    self.checkpointBlocked = false
                    self.status = message ?? "incomplete"
                }
            }
        }
    }

    /// Resume the restored checkpoint. Completed rows already on screen stay.
    func resume(onFinish: (() -> Void)? = nil) {
        guard canResume, !checkpointBlocked, !running, !isTrashing, checkpointRunId > 0 else {
            onFinish?()
            return
        }
        let root = scanRoot
        cancelRequested = false
        running = true
        // Drop any load or cleanup still in flight. It would otherwise land over
        // this attempt's outcome. A refused attempt runs the cleanup again.
        checkpointLoad += 1
        status = "checking Time Machine destinations…"
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            Self.refreshTimeMachineDestinations(force: true)
            let reason = Self.timeMachineReason(for: root)
            DispatchQueue.main.async {
                guard let self else { return }
                if let reason {
                    self.running = false
                    self.refreshCheckpointOffer()
                    self.status = "Not scanned: \(reason) (FR-052)"
                    onFinish?()
                    return
                }
                if self.cancelRequested {
                    self.cancelRequested = false
                    self.running = false
                    self.refreshCheckpointOffer()
                    self.status = "cancelled"
                    onFinish?()
                    return
                }
                self.beginResumeScan(root: root, onFinish: onFinish)
            }
        }
    }

    /// Start the engine resume after the Time Machine preflight.
    private func beginResumeScan(root: String, onFinish: (() -> Void)?) {
        restoredIDs = Set(rows.map(\.id)).union(recentRows.map(\.id))
        status = "resuming \(root)"
        canResume = false

        let context = CallbackContext(model: self, root: root)
        callbackContext = context
        let user = Unmanaged.passUnretained(context).toOpaque()
        var scanHandle: OpaquePointer?
        let result = beginResume(root: root, runId: checkpointRunId, user: user, handle: &scanHandle)
        guard result == 0, let scanHandle else {
            running = false
            restoredIDs = []
            refreshCheckpointOffer()
            status = Self.resumeFailure(result)
            onFinish?()
            return
        }
        // The rows of a pending cleanup are in `restoredIDs`, so this resume settles them.
        pendingUnsaved = []
        watchScan(scanHandle, root: root, onFinish: onFinish)
    }

    /// Remove restored rows that a resumed listing has sent again, so the new
    /// values replace them. Returns how many were removed.
    func dropReplacedRows(_ batch: [EntryRow]) -> Int {
        guard !restoredIDs.isEmpty else { return 0 }
        let replaced = restoredIDs.intersection(batch.map(\.id))
        guard !replaced.isEmpty else { return 0 }
        restoredIDs.subtract(replaced)
        rows.removeAll { replaced.contains($0.id) }
        recentRows.removeAll { replaced.contains($0.id) }
        return replaced.count
    }

    /// A resume that ends incomplete has dropped the saved rows of folders it
    /// did not list again. Take the restored files among them off the screen.
    func dropUnsavedRows(_ unseen: Set<String>, completion: (() -> Void)?) {
        guard !unseen.isEmpty, !lastComplete, checkpointRunId > 0 else {
            completion?()
            return
        }
        pendingUnsaved = unseen
        let store = Self.storeURL.path
        let (runId, root, load) = (checkpointRunId, scanRoot, checkpointLoad)
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let saved = Self.checkpointRows(store: store, runId: runId, root: root)
            DispatchQueue.main.async {
                defer { completion?() }
                guard let self, let saved, self.checkpointLoad == load, !self.running else { return }
                self.pendingUnsaved = []
                // A saved row outside the cap is also removed, as a relaunch would.
                let gone = unseen.subtracting(saved.rows.map(\.id))
                guard !gone.isEmpty else { return }
                self.rows.removeAll { !$0.isDir && gone.contains($0.id) }
                self.recentRows.removeAll { !$0.isDir && gone.contains($0.id) }
            }
        }
    }

    /// Discard a blocked running checkpoint after the caller confirms.
    func discardBlockedCheckpoint() {
        guard checkpointBlocked, checkpointRunId > 0, confirmDiscard?(scanRoot) == true else { return }
        let store = Self.storeURL.path
        let runId = checkpointRunId
        let result = store.withCString { diskscan_checkpoint_discard($0, runId) }
        if result == 0 {
            resetState()
            scanRoot = ""
            status = "idle"
            return
        }
        status = "Discard refused: the checkpoint owner is still running"
    }

    /// After a scan ends, offer Resume when a finished checkpoint remains.
    func refreshCheckpointOffer() {
        canResume = false
        checkpointBlocked = false
        guard lastComplete == false, !scanRoot.isEmpty, let found = Self.lookupCheckpoint(
            store: Self.storeURL.path,
            root: scanRoot
        ) else {
            return
        }
        checkpointRunId = found.runId
        checkpointFloor = found.floorBytes == 0 ? 10 << 20 : found.floorBytes
        checkpointPrune = found.pruneMounts
        checkpointBlocked = found.blocked
        canResume = !found.blocked
        if found.blocked {
            status = "checkpoint blocked"
        } else if found.status == 3 || status.hasPrefix("store error") {
            status = "failed"
        } else if found.status == 4 {
            status = "interrupted"
        }
        persisted = 0
        snapshotId = 0
        lastComplete = false
        // A refused or failed action drops a cleanup that lands while it runs.
        dropUnsavedRows(pendingUnsaved, completion: nil)
    }

    private func applyRestoredCheckpoint(_ loaded: LoadedCheckpoint) {
        let found = loaded.found
        let rows = loaded.rows
        resetState()
        scanRoot = found.root
        hasScanned = true
        scannedAt = Date()
        // Keep the same file caps a live scan uses. Folder rows come from the
        // incomplete folder-totals read, which already carries descendant sizes.
        // The engine already sent only the largest and newest files.
        self.rows = Array(rows.sorted { Self.sortValue($0) > Self.sortValue($1) }.prefix(Self.rowCap))
        recentRows = Array(rows.sorted { $0.createdStamp > $1.createdStamp }.prefix(Self.rowCap))
        let kept = Set(self.rows.map(\.id)).union(recentRows.map(\.id))
        queryRuntime.filesTrimmed = loaded.savedFiles > UInt64(kept.count)
        entries = found.entries
        logical = found.logical
        ondisk = found.ondisk
        unreadable = found.unreadable
        skippedDirs = found.skipped
        fileCountUnknown = true
        dirs = UInt64(loaded.visibleFolders)
        applyFolderTotals(loaded.folders, visible: loaded.visibleFolders)
        runId = found.runId
        persisted = 0
        snapshotId = 0
        lastComplete = false
        checkpointRunId = found.runId
        checkpointFloor = found.floorBytes == 0 ? 10 << 20 : found.floorBytes
        checkpointPrune = found.pruneMounts
        checkpointBlocked = found.blocked
        canResume = !found.blocked
        status = found.blocked ? "checkpoint blocked" : "incomplete"
        loadIssues()
    }

    private func beginResume(
        root: String, runId: Int64, user: UnsafeMutableRawPointer, handle: inout OpaquePointer?
    ) -> Int32 {
        var opts = DiskOptions(
            root: nil, threads: 8, prune_mounts: checkpointPrune ? 1 : 0, db_path: nil,
            container_id: nil, floor_bytes: checkpointFloor, full_keep: 2, tail_cap: 3
        )
        let container = Self.containerId(for: root)
        let store = Self.storeURL.path
        return root.withCString { rootC in
            container.withCString { containerC in
                store.withCString { storeC in
                    opts.root = rootC
                    opts.container_id = containerC
                    opts.db_path = storeC
                    return diskscan_resume_start(&opts, runId, batchTrampoline, user, &handle)
                }
            }
        }
    }

    /// Lookup plus the incomplete row and folder reads. Nil when any read fails.
    static func loadCheckpoint(store: String, root: String?) -> LoadedCheckpoint? {
        guard let found = lookupCheckpoint(store: store, root: root),
              let rows = checkpointRows(store: store, runId: found.runId, root: found.root),
              let folders = checkpointFolders(store: store, runId: found.runId, root: found.root)
        else { return nil }
        return LoadedCheckpoint(
            found: found, rows: rows.rows, savedFiles: rows.total,
            folders: folders.rows, visibleFolders: folders.visible
        )
    }

    private static func lookupCode(store: String, root: String?) -> Int32 {
        var found = DiskCheckpoint()
        var rootBuffer = [CChar](repeating: 0, count: 4096)
        return lookup(store: store, root: root, into: &found, rootBuffer: &rootBuffer)
    }

    private static func lookup(
        store: String, root: String?, into found: inout DiskCheckpoint, rootBuffer: inout [CChar]
    ) -> Int32 {
        store.withCString { storeC in
            if let root {
                return root.withCString { rootC in
                    diskscan_checkpoint_lookup(
                        storeC, rootC, &found, &rootBuffer, rootBuffer.count
                    )
                }
            }
            return diskscan_checkpoint_lookup(storeC, nil, &found, &rootBuffer, rootBuffer.count)
        }
    }

    static func lookupCheckpoint(store: String, root: String?) -> RestoredCheckpoint? {
        var found = DiskCheckpoint()
        var rootBuffer = [CChar](repeating: 0, count: 4096)
        guard lookup(store: store, root: root, into: &found, rootBuffer: &rootBuffer) == 0 else {
            return nil
        }
        let restoredRoot = String(cString: rootBuffer)
        guard !restoredRoot.isEmpty else { return nil }
        return RestoredCheckpoint(
            runId: found.run_id,
            root: restoredRoot,
            blocked: found.blocked != 0,
            status: found.status,
            floorBytes: found.floor_bytes,
            pruneMounts: found.prune_mounts != 0,
            entries: found.entries,
            logical: found.logical_bytes,
            ondisk: found.ondisk_bytes,
            unreadable: found.unreadable,
            skipped: found.skipped_dirs
        )
    }

    /// The largest and newest saved files, capped like a live list, and how many
    /// were saved. The cap is applied while reading, so launch memory is bounded.
    static func checkpointRows(
        store: String, runId: Int64, root: String
    ) -> (rows: [EntryRow], total: UInt64)? {
        let collector = QueryCollector(root: root)
        let user = Unmanaged.passUnretained(collector).toOpaque()
        var total: UInt64 = 0
        var incomplete: Int32 = 0
        let result = store.withCString { storeC in
            diskscan_checkpoint_entries(
                storeC, runId, UInt32(rowCap), queryTrampoline, user, &total, &incomplete
            )
        }
        guard result == 0, incomplete == 1 else { return nil }
        return (collector.rows, total)
    }

    static func checkpointFolders(
        store: String, runId: Int64, root: String
    ) -> (rows: [EntryRow], visible: Int)? {
        let collector = QueryCollector(root: root)
        let user = Unmanaged.passUnretained(collector).toOpaque()
        var visible: UInt32 = 0
        var incomplete: Int32 = 0
        let result = store.withCString { storeC in
            diskscan_checkpoint_folders(
                storeC, runId, UInt32(rowCap), queryTrampoline, user, &visible, &incomplete
            )
        }
        guard result == 0, incomplete == 1 else { return nil }
        return (collector.rows, Int(visible))
    }
}
