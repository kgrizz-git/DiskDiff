import DiskScan
import Foundation
import SwiftUI

/// Drives one scan through the C ABI, keeps the largest entries, and
/// publishes the list state.
final class ScanModel: ObservableObject {
    static let rowCap = 20000
    static let displayCap = 500

    @Published var rows: [EntryRow] = [] {
        didSet { rowsChanged() }
    }

    /// The largest 20k by size plus the most recent 20k by date are kept, so
    /// the "What's new" window is not limited to large files.
    @Published var recentRows: [EntryRow] = [] {
        didSet { rowsChanged() }
    }

    @Published var sort = RowSort(.ondisk)
    var mergedCache: [EntryRow] = []
    var mergedDirty = true
    @Published var entries: UInt64 = 0
    @Published var files: UInt64 = 0
    @Published var dirs: UInt64 = 0
    @Published var logical: UInt64 = 0
    @Published var ondisk: UInt64 = 0
    @Published var unreadable: UInt64 = 0
    @Published var mountBoundaries: UInt64 = 0
    @Published var durationMS: UInt64 = 0
    @Published var running = false
    /// True only once the engine handle exists (preflight TM check done).
    @Published var isScanning = false
    @Published var status = "idle"
    @Published var persisted: Int64 = 0
    @Published var snapshotId: UInt64 = 0
    @Published var runId: Int64 = 0
    /// True when a finished checkpoint can be resumed.
    @Published var canResume = false
    /// True when a running checkpoint cannot be resumed or replaced yet.
    @Published var checkpointBlocked = false
    var checkpointRunId: Int64 = 0
    var checkpointFloor: UInt64 = 10 << 20
    var checkpointPrune = true
    /// Confirmation hook for discarding a blocked checkpoint.
    var confirmDiscard: ((String) -> Bool)?
    /// Ids of restored rows that a running resume has not listed again.
    var restoredIDs: Set<String> = []
    /// Rows a cleanup has still to check against the saved checkpoint.
    var pendingUnsaved: Set<String> = []
    /// A restored result lists only large files and saves no file count.
    @Published var fileCountUnknown = false
    /// Bumped whenever the shown result changes, so a late checkpoint load is dropped.
    var checkpointLoad = 0
    @Published var trashMessage: String?
    @Published var issueSamples: [String] = []
    @Published var slowSamples: [String] = []
    @Published var skippedSamples: [String] = []
    @Published var slowDirs: UInt64 = 0
    @Published var skippedDirs: UInt64 = 0
    @Published var scanRoot = ""
    @Published var hasScanned = false
    @Published var scannedAt: Date?

    /// Filter state (FR-025..031).
    @Published var createdWindow: CreatedWindow = .week
    @Published var modifiedWindow: CreatedWindow = .all
    /// FR-008: metadata hidden by default, `Show all` reveals it.
    @Published var showMetadataJunk = false
    /// FR-031: list/search default to showing likely junk.
    @Published var showLikelyJunk = true
    @Published var kindFilter: KindFilter = .all
    @Published var sizePreset: SizePreset = .all
    @Published var sizeBasis: SizeBasis = .ondisk
    @Published var extensionFilter = ""
    @Published var nameFilter = ""
    /// 0 = any depth.
    @Published var maxDepth = 0

    var handle: OpaquePointer?
    /// Held for the life of the scan or resume so the C trampoline stays valid.
    var callbackContext: CallbackContext?
    private var pending: [EntryRow] = []
    var lastComplete = false
    var cancelRequested = false
    private var publishedOnce = false
    /// Bounded engine→main handoff: at most four batches wait on main.
    private let deliverySlots = DispatchSemaphore(value: 4)
    /// Clock for persisted-query minute keys and relative cutoffs. Tests
    /// replace this to advance time without waiting on the wall clock.
    static var queryNow: () -> Date = { Date() }

    /// Persisted-filter query cache (keyed by snapshot + filter state).
    var queryCacheKey: QueryKey?
    var queryCacheRows: [EntryRow]?
    var queryCacheTotal = 0
    @Published var queryRevision = 0
    let queryRuntime = QueryRuntime()
    /// Confirmation hook: the UI shows an NSAlert; tests inject an answer.
    var confirmTrash: ((Int) -> Bool)?
    /// Prevents overlapping Trash prompts/moves for async subtree checks.
    var isTrashing = false

    var complete: Bool { lastComplete }

    // MARK: - Scan

    func start(root typed: String, onFinish: (() -> Void)? = nil) {
        guard !running, !isTrashing else { return }
        let root = Self.withoutTrailingSlash(typed)
        if checkpointBlocked, root == scanRoot {
            status = "Scan blocked: the checkpoint owner is unknown or still running"
            onFinish?()
            return
        }
        cancelRequested = false
        running = true
        status = "checking Time Machine destinations…"
        // Refresh destinations off the main thread, then preflight. Force a
        // fresh query so a destination configured after launch is still seen.
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            Self.refreshTimeMachineDestinations(force: true)
            let reason = Self.timeMachineReason(for: root)
            DispatchQueue.main.async {
                guard let self else { return }
                if let reason {
                    self.running = false
                    // A refused new scan must not erase an incomplete result
                    // that is still on screen.
                    if self.canResume || self.checkpointBlocked {
                        self.refreshCheckpointOffer()
                    } else {
                        self.resetState()
                    }
                    self.status = "Not scanned: \(reason) (FR-052)"
                    onFinish?()
                    return
                }
                self.beginScan(root: root, onFinish: onFinish)
            }
        }
    }

    func beginScan(root: String, onFinish: (() -> Void)?) {
        if cancelRequested {
            cancelRequested = false
            // Do not present a previous scan's completed results as this
            // cancelled request's partial results. An incomplete checkpoint
            // already on screen stays, and Resume is offered again.
            if canResume || checkpointBlocked {
                refreshCheckpointOffer()
            } else {
                resetState()
            }
            running = false
            status = "cancelled"
            onFinish?()
            return
        }
        resetState()
        scanRoot = root
        running = true
        status = "scanning \(root)"

        let context = CallbackContext(model: self, root: root)
        callbackContext = context
        let user = Unmanaged.passUnretained(context).toOpaque()
        var scanHandle: OpaquePointer?
        let result = beginScan(root: root, user: user, handle: &scanHandle)
        guard result == 0, let scanHandle else {
            running = false
            let message = Self.startFailure(result)
            status = message
            // The engine refused before a run existed, so a finished
            // checkpoint for this root is still stored.
            showCheckpoint(for: root, keeping: message)
            onFinish?()
            return
        }
        watchScan(scanHandle, root: root, onFinish: onFinish)
    }

    /// Wait for a started scan or resume, then publish its result.
    func watchScan(_ scanHandle: OpaquePointer, root: String, onFinish: (() -> Void)?) {
        handle = scanHandle
        isScanning = true
        hasScanned = true
        scannedAt = Date()

        DispatchQueue.global(qos: .userInitiated).async { [self] in
            var stats = DiskStats()
            let waitResult = diskscan_scan_wait(scanHandle, &stats)
            let folders = waitResult == 0
                ? Self.folderRows(handle: scanHandle, root: root) : nil
            DispatchQueue.main.async {
                diskscan_scan_free(scanHandle)
                self.handle = nil
                self.running = false
                self.isScanning = false
                let unseen = self.restoredIDs
                self.restoredIDs = []
                self.flushPending()
                if let folders { self.applyFolderTotals(folders.rows, visible: folders.visible) }
                self.finishScan(stats: stats, waitResult: waitResult)
                self.refreshCheckpointOffer()
                self.dropUnsavedRows(unseen, completion: onFinish)
            }
        }
    }

    func resetState() {
        rows = []
        recentRows = []
        pending = []
        entries = 0
        files = 0
        dirs = 0
        logical = 0
        ondisk = 0
        unreadable = 0
        mountBoundaries = 0
        slowDirs = 0
        skippedDirs = 0
        slowSamples = []
        skippedSamples = []
        issueSamples = []
        durationMS = 0
        persisted = 0
        snapshotId = 0
        runId = 0
        lastComplete = false
        publishedOnce = false
        queryCacheKey = nil
        queryCacheRows = nil
        queryCacheTotal = 0
        queryRuntime.reset()
        hasScanned = false
        scannedAt = nil
        canResume = false
        checkpointBlocked = false
        checkpointRunId = 0
        restoredIDs = []
        pendingUnsaved = []
        fileCountUnknown = false
        checkpointLoad += 1
    }

    private func flushPending() {
        guard !pending.isEmpty else { return }
        let batch = pending
        pending.removeAll(keepingCapacity: true)

        rows.append(contentsOf: batch)
        recentRows.append(contentsOf: batch)
        let loaded = Set(rows.map(\.id)).union(recentRows.map(\.id))
        let loadedFiles = Set((rows + recentRows).filter { !$0.isDir }.map(\.id))
        if rows.count > Self.rowCap {
            rows.sort { Self.sortValue($0) > Self.sortValue($1) }
            rows.removeLast(rows.count - Self.rowCap)
        }
        if recentRows.count > Self.rowCap {
            recentRows.sort { $0.createdStamp > $1.createdStamp }
            recentRows.removeLast(recentRows.count - Self.rowCap)
        }
        // A row dropped from one list is still loaded when the other list kept it.
        let kept = Set(rows.map(\.id)).union(recentRows.map(\.id))
        let keptFiles = Set((rows + recentRows).filter { !$0.isDir }.map(\.id))
        if !loaded.isSubset(of: kept) { queryRuntime.rowsTrimmed = true }
        if !loadedFiles.isSubset(of: keptFiles) { queryRuntime.filesTrimmed = true }
    }

    /// Called on an engine worker thread with a batch of entries.
    func receive(_ entries: UnsafePointer<DiskEntry>?, _ count: Int, root: String) {
        guard let entries else { return }
        var batch: [EntryRow] = []
        batch.reserveCapacity(count)
        for index in 0 ..< count {
            if let row = EntryRow(entries[index], root: root) { batch.append(row) }
        }
        // Bound queued batches: the engine worker waits for main to drain
        // when four batches are already in flight (backpressure, not unbounded
        // main-queue growth).
        deliverySlots.wait()
        let slots = deliverySlots
        DispatchQueue.main.async { [weak self] in
            defer { slots.signal() }
            guard let self else { return }
            let replaced = self.dropReplacedRows(batch)
            self.pending.append(contentsOf: batch)
            self.entries += UInt64(count - replaced)
            // Publish the first entries immediately: a slow directory must
            // not leave the table empty and unselectable (FR-006).
            if self.pending.count >= 4096 || !self.publishedOnce {
                self.publishedOnce = true
                self.flushPending()
            }
        }
    }
}

extension ScanModel {
    func finishScan(stats: DiskStats, waitResult: Int32) {
        if waitResult == 0 {
            fileCountUnknown = false
            entries = stats.entries
            files = stats.files
            dirs = stats.dirs
            logical = stats.logical_bytes
            ondisk = stats.ondisk_deduped
            unreadable = stats.unreadable
            mountBoundaries = stats.mount_boundaries
            slowDirs = stats.slow_dirs
            skippedDirs = stats.skipped_dirs
            durationMS = stats.duration_ms
            persisted = stats.persisted
            snapshotId = stats.snapshot_id
            runId = stats.run_id
            // An unsealed snapshot is not a complete result, whatever the
            // scan itself reported.
            // Persistence is always requested: an unsealed scan is not complete.
            lastComplete = stats.complete != 0 && stats.persisted == 1
            if stats.persisted < 0 {
                status = "store error: results were not saved"
            } else if stats.cancelled != 0 {
                status = "cancelled"
            } else if stats.complete != 0 {
                status = "complete"
            } else {
                status = "partial"
            }
        } else {
            status = "wait failed rc=\(waitResult)"
        }
        loadIssues()
    }

    /// Union of the size-capped and recency-capped collections, deduplicated
    /// by the lossless id. Rebuilt lazily so a flush does not sort twice.
    var mergedRows: [EntryRow] {
        if mergedDirty {
            var seen = Set<String>()
            var merged: [EntryRow] = []
            merged.reserveCapacity(rows.count + recentRows.count)
            for row in rows + recentRows where seen.insert(row.id).inserted {
                merged.append(row)
            }
            mergedCache = merged
            mergedDirty = false
        }
        return mergedCache
    }
}
