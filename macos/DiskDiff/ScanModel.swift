import DiskScan
import Foundation
import SwiftUI

/// Drives one scan through the C ABI, keeps the largest entries, and
/// publishes the list state.
final class ScanModel: ObservableObject {
    static let rowCap = 20000
    static let displayCap = 500

    @Published var rows: [EntryRow] = []
    @Published var entries: UInt64 = 0
    @Published var files: UInt64 = 0
    @Published var dirs: UInt64 = 0
    @Published var logical: UInt64 = 0
    @Published var ondisk: UInt64 = 0
    @Published var unreadable: UInt64 = 0
    @Published var mountBoundaries: UInt64 = 0
    @Published var durationMS: UInt64 = 0
    @Published var running = false
    @Published var status = "idle"
    @Published var persisted: Int64 = 0
    @Published var snapshotId: UInt64 = 0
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

    private var handle: OpaquePointer?
    private var callbackContext: CallbackContext?
    private var pending: [EntryRow] = []
    private var lastComplete = false
    /// Confirmation hook: the UI shows an NSAlert; tests inject an answer.
    var confirmTrash: ((Int) -> Bool)?

    var complete: Bool { lastComplete }

    // MARK: - Scan

    func start(root: String, onFinish: (() -> Void)? = nil) {
        guard !running else { return }
        if let reason = Self.timeMachineReason(for: root) {
            resetState()
            status = "Not scanned: \(reason) (FR-052)"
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
            status = "start failed rc=\(result)"
            onFinish?()
            return
        }
        handle = scanHandle
        hasScanned = true
        scannedAt = Date()

        DispatchQueue.global(qos: .userInitiated).async { [self] in
            var stats = DiskStats()
            let waitResult = diskscan_scan_wait(scanHandle, &stats)
            DispatchQueue.main.async {
                diskscan_scan_free(scanHandle)
                self.handle = nil
                self.running = false
                self.flushPending()
                self.finishScan(stats: stats, waitResult: waitResult)
                onFinish?()
            }
        }
    }

    private func resetState() {
        rows = []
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
        lastComplete = false
        hasScanned = false
        scannedAt = nil
    }

    private func beginScan(
        root: String, user: UnsafeMutableRawPointer, handle: inout OpaquePointer?
    ) -> Int32 {
        var opts = DiskOptions(
            root: nil, threads: 8, prune_mounts: 1, db_path: nil,
            container_id: nil, floor_bytes: 10 << 20, full_keep: 2, tail_cap: 3
        )
        let container = Self.containerId(for: root)
        let store = Self.storeURL.path
        return root.withCString { rootC in
            container.withCString { containerC in
                store.withCString { storeC in
                    opts.root = rootC
                    opts.container_id = containerC
                    opts.db_path = storeC
                    return diskscan_scan_start(&opts, batchTrampoline, user, &handle)
                }
            }
        }
    }

    private func finishScan(stats: DiskStats, waitResult: Int32) {
        if waitResult == 0 {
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
            lastComplete = stats.complete != 0
            if stats.cancelled != 0 {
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

    /// Representative unreadable paths for the remediation banner.
    private func loadIssues() {
        issueSamples = []
        slowSamples = []
        skippedSamples = []
        guard unreadable > 0 || slowDirs > 0 || skippedDirs > 0 else { return }
        var store: OpaquePointer?
        guard diskscan_store_open(Self.storeURL.path, &store) == 0, let store else { return }
        defer { diskscan_store_close(store) }
        var buffer = [CChar](repeating: 0, count: 8192)
        let count = diskscan_recent_issues(store, &buffer, buffer.count)
        guard count > 0 else {
            issueSamples = []
            return
        }
        let samples = Self.classifyIssues(String(cString: buffer))
        issueSamples = samples.unreadable
        skippedSamples = samples.skipped
        slowSamples = samples.slow
    }

    struct IssueSamples: Equatable {
        var unreadable: [String] = []
        var skipped: [String] = []
        var slow: [String] = []
    }

    /// Split "path<TAB>detail" issue lines into at most three samples each.
    static func classifyIssues(_ text: String) -> IssueSamples {
        var out = IssueSamples()
        for line in text.split(separator: "\n") {
            let parts = line.split(separator: "\t", maxSplits: 1).map(String.init)
            let path = parts.first ?? ""
            let detail = parts.count > 1 ? parts[1] : ""
            if detail.hasPrefix("slow directory") {
                if out.slow.count < 3 { out.slow.append(path) }
            } else if detail.hasPrefix("skipped") {
                if out.skipped.count < 3 { out.skipped.append(path) }
            } else if out.unreadable.count < 3 {
                out.unreadable.append(path)
            }
        }
        return out
    }

    /// Skip the selected subtrees while the scan runs (FR-006).
    func skipSelection(_ selection: Set<String>) {
        guard running, let handle else { return }
        for path in selection {
            path.withCString { _ = diskscan_scan_skip(handle, $0) }
        }
    }

    func cancel() {
        guard let handle else { return }
        _ = diskscan_scan_cancel(handle)
    }

    /// Called on an engine worker thread with a batch of entries.
    func receive(_ entries: UnsafePointer<DiskEntry>?, _ count: Int, root: String) {
        guard let entries else { return }
        var batch: [EntryRow] = []
        batch.reserveCapacity(count)
        for index in 0 ..< count {
            let record = entries[index]
            guard let rawPath = record.path else { continue }
            batch.append(
                EntryRow(
                    path: String(cString: rawPath),
                    kind: record.kind,
                    ondisk: record.size_ondisk,
                    logical: record.size_logical,
                    birth: record.birth_unix_ns,
                    mtime: record.mtime_unix_ns,
                    root: root
                )
            )
        }
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            self.pending.append(contentsOf: batch)
            self.entries += UInt64(count)
            if self.pending.count >= 4096 {
                self.flushPending()
            }
        }
    }

    private func flushPending() {
        guard !pending.isEmpty else { return }
        rows.append(contentsOf: pending)
        pending.removeAll(keepingCapacity: true)
        if rows.count > Self.rowCap {
            rows.sort { Self.sortValue($0) > Self.sortValue($1) }
            rows.removeLast(rows.count - Self.rowCap)
        }
    }

    private static func sortValue(_ row: EntryRow) -> UInt64 { max(row.ondisk, row.logical) }
}
