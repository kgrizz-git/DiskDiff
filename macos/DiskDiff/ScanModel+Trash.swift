import AppKit
import DiskScan
import Foundation
import SwiftUI

extension ScanModel {
    static func directlyProtected(_ row: EntryRow) -> Bool {
        EntryRow.withCString(row.pathBytes) {
            diskscan_trash_denylisted($0, Int32(row.kind)) != 0
        }
    }

    static func reallyProtected(_ row: EntryRow) -> Bool {
        if directlyProtected(row) { return true }
        // Moving a directory moves its whole subtree: refuse when any
        // descendant is protected (in-flight downloads, VM images, …) or the
        // subtree cannot be enumerated completely. Check the current kind
        // too: a scanned file may have been replaced by a directory.
        let url = row.fileURL
        return (row.isDir || isDirectoryNow(url)) && subtreeContainsProtected(url)
    }

    static func isDirectoryNow(_ url: URL) -> Bool {
        let keys: Set<URLResourceKey> = [.isDirectoryKey, .isSymbolicLinkKey]
        guard let values = try? url.resourceValues(forKeys: keys) else { return false }
        return values.isDirectory == true && values.isSymbolicLink != true
    }

    static func subtreeContainsProtected(_ dir: URL) -> Bool {
        var enumerationFailed = false
        let keys: Set<URLResourceKey> = [.isDirectoryKey, .isSymbolicLinkKey]
        guard let enumerator = FileManager.default.enumerator(
            at: dir,
            includingPropertiesForKeys: Array(keys),
            options: [],
            errorHandler: { _, _ in
                enumerationFailed = true
                return false
            }
        ) else { return true }
        for case let url as URL in enumerator {
            if enumerationFailed { return true }
            let values = try? url.resourceValues(forKeys: keys)
            let isSymlink = values?.isSymbolicLink ?? false
            let isDirectory = values?.isDirectory ?? false
            if isSymlink { enumerator.skipDescendants() }
            let blocked = url.withUnsafeFileSystemRepresentation { pointer -> Bool in
                guard let pointer else { return true }
                return diskscan_trash_denylisted(pointer, isDirectory ? 1 : 0) != 0
            }
            if blocked { return true }
        }
        return enumerationFailed
    }

    func trash(selection: Set<String>) {
        // The table's Delete handler and the footer button share this guard.
        guard !running, !isTrashing else { return }
        let victims = knownRows.filter { selection.contains($0.id) }
        guard !victims.isEmpty else { return }
        isTrashing = true
        if victims.contains(where: { $0.isDir || Self.isDirectoryNow($0.fileURL) }) {
            // Subtree protection can walk large trees; keep it off main.
            DispatchQueue.global(qos: .userInitiated).async { [weak self] in
                let result = Self.partition(victims)
                let measured = Self.measure(result.allowed)
                DispatchQueue.main.async {
                    self?.finishTrashPrompt(
                        allowed: result.allowed, protectedCount: result.protectedItems.count,
                        measured: measured
                    )
                }
            }
            return
        }
        let result = Self.partition(victims)
        finishTrashPrompt(
            allowed: result.allowed, protectedCount: result.protectedItems.count,
            measured: Self.measure(result.allowed)
        )
    }

    private func finishTrashPrompt(
        allowed: [EntryRow], protectedCount: Int, measured: TrashMeasurement?
    ) {
        guard !running else {
            isTrashing = false
            return
        }
        guard !allowed.isEmpty else {
            isTrashing = false
            trashMessage =
                "Nothing to trash: all \(protectedCount) selected item(s) are protected."
            return
        }
        // FR-042: no confirmation without real byte totals.
        guard let measured else {
            isTrashing = false
            trashMessage = "Trash cancelled: the selected items could not be measured."
            return
        }
        let request = confirmation(for: allowed, protected: protectedCount, size: measured.total)
        guard confirm(request) else {
            isTrashing = false
            return
        }
        // Revalidate direct + subtree protection off main after confirmation
        // (the filesystem can change while the prompt is open), then move.
        // `moveAll` rechecks each victim again immediately before moving.
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            guard let self else { return }
            let store = Self.openStore()
            let hasStore = store != nil
            var outcome = MoveOutcome()
            if let store {
                outcome = Self.moveAll(allowed, measured: measured.items, store: store)
                diskscan_store_close(store)
            }
            DispatchQueue.main.async {
                self.isTrashing = false
                guard hasStore else {
                    self.trashMessage = "Trash cancelled: the audit database is unavailable."
                    return
                }
                self.removeMoved(outcome.movedRows, measured: measured.items)
                self.report(moved: outcome.movedRows.count, failures: outcome.failures)
            }
        }
    }

    /// Resolves each victim once: real protection for the action path.
    static func partition(_ victims: [EntryRow]) -> (
        protectedItems: [EntryRow], allowed: [EntryRow]
    ) {
        var protectedItems: [EntryRow] = []
        var allowed: [EntryRow] = []
        for victim in victims {
            if reallyProtected(victim) {
                protectedItems.append(victim)
            } else {
                allowed.append(victim)
            }
        }
        return (protectedItems, allowed)
    }

    func confirmation(
        for allowed: [EntryRow], protected: Int, size: DiskMeasure
    ) -> TrashConfirmation {
        let rootURL = URL(fileURLWithPath: scanRoot)
        var volume = scanRoot
        if let volumeURL = (try? rootURL.resourceValues(forKeys: [.volumeURLKey]))?.volume {
            volume = volumeURL.path
        }
        return TrashConfirmation(
            count: allowed.count, size: size, protected: protected,
            paths: allowed.map(\.path), volume: volume
        )
    }

    struct MoveOutcome {
        var movedRows: [EntryRow] = []
        var failures: [String] = []
    }

    static func moveAll(
        _ allowed: [EntryRow], measured: [String: DiskMeasure], store: OpaquePointer
    ) -> MoveOutcome {
        var outcome = MoveOutcome()
        for victim in allowed {
            // Revalidate direct and subtree protection immediately before
            // moving: a file may have become a directory during the prompt.
            if Self.reallyProtected(victim) {
                outcome.failures.append("\(victim.name): now protected, left in place")
                continue
            }
            // Audit row first: a crash after trashItem still leaves a record.
            let bytes = measured[victim.id]?.ondisk ?? victim.ondisk
            let auditID = Self.beginTrash(victim, bytes: bytes, store: store)
            guard auditID > 0 else {
                outcome.failures.append("audit log unavailable for \(victim.name); left in place")
                continue
            }
            var resulting: NSURL?
            do {
                try FileManager.default.trashItem(
                    at: victim.fileURL, resultingItemURL: &resulting
                )
                outcome.movedRows.append(victim)
                if !Self.finishTrash(
                    auditID, trashPath: resulting?.path ?? "", restoreStatus: "pending", store: store
                ) {
                    outcome.failures.append("audit finalize failed for \(victim.name)")
                }
            } catch {
                _ = Self.finishTrash(auditID, trashPath: "", restoreStatus: "not moved", store: store)
                outcome.failures.append("\(victim.name): \(error.localizedDescription)")
            }
        }
        return outcome
    }

    func report(moved: Int, failures: [String]) {
        if failures.isEmpty {
            trashMessage = "Moved \(moved) item(s) to the Trash (audited)."
        } else {
            trashMessage = "Moved \(moved); \(failures.count) problem(s): "
                + failures.prefix(3).joined(separator: "; ")
        }
    }

    /// Opens the audit store once per batch; nil if unavailable.
    static func openStore() -> OpaquePointer? {
        var store: OpaquePointer?
        guard diskscan_store_open(Self.storeURL.path, &store) == 0 else { return nil }
        return store
    }

    /// Cached descendants of a moved directory go with it, and every folder
    /// above it gives up its size.
    func removeMoved(_ moved: [EntryRow], measured: [String: DiskMeasure]) {
        let removals = Self.removals(moved, measured: measured)
        func remaining(_ list: [EntryRow]) -> [EntryRow] {
            list.compactMap { row in
                if moved.contains(where: { $0.id == row.id || $0.contains(row) }) { return nil }
                guard row.isDir else { return row }
                var row = row
                for (item, removal) in zip(moved, removals) where row.contains(item) {
                    row.subtract(removal)
                }
                return row
            }
        }
        // Later persisted queries for this session's snapshot do the same.
        queryRuntime.removed.formUnion(removals)
        rows = remaining(rows)
        recentRows = remaining(recentRows)
        queryCacheKey = nil
        queryCacheRows = nil
        queryCacheTotal = 0
        queryRuntime.work?.cancel()
        queryRuntime.attemptKey = nil
        queryRuntime.pendingKey = nil
        queryRuntime.failedKey = nil
    }

    static func beginTrash(_ row: EntryRow, bytes: UInt64, store: OpaquePointer) -> Int64 {
        row.auditPath.withCString { pathC in
            "user-confirmed".withCString { ruleC in
                diskscan_begin_trash(store, pathC, bytes, ruleC)
            }
        }
    }

    static func finishTrash(
        _ id: Int64, trashPath: String, restoreStatus: String, store: OpaquePointer
    ) -> Bool {
        let result: Int32 = trashPath.withCString { trashC in
            restoreStatus.withCString { restore in
                diskscan_finish_trash(store, id, trashC, restore)
            }
        }
        return result == 0
    }

    struct TrashConfirmation {
        let count: Int
        /// Whole selection, nested and shared content counted once.
        let size: DiskMeasure
        let protected: Int
        let paths: [String]
        let volume: String

        var sizeSummary: String {
            let least = size.partial != 0 ? "at least " : ""
            return "On disk: \(least)\(ByteFormat.string(size.ondisk))"
                + " · Logical: \(least)\(ByteFormat.string(size.logical))"
        }
    }

    func confirm(_ request: TrashConfirmation) -> Bool {
        if let confirmTrash {
            return confirmTrash(request.count)
        }
        let alert = NSAlert()
        alert.messageText = "Move \(request.count) item\(request.count == 1 ? "" : "s") to the Trash?"
        var info = "Volume: \(request.volume)\n\(request.sizeSummary)\n\n"
        if request.paths.count <= 10 {
            info += request.paths.joined(separator: "\n")
        } else {
            info += "\(request.paths.count) paths are listed below."
        }
        if request.protected > 0 { info += "\n\n\(request.protected) protected item(s) will be skipped." }
        info += "\n\nHigh-regret action: check the paths before confirming."
        alert.informativeText = info
        if request.paths.count > 10 {
            let height = 180.0
            let text = NSTextView(frame: NSRect(x: 0, y: 0, width: 520, height: height))
            text.isEditable = false
            text.string = request.paths.joined(separator: "\n")
            let scroll = NSScrollView(frame: NSRect(x: 0, y: 0, width: 520, height: height))
            scroll.hasVerticalScroller = true
            scroll.documentView = text
            alert.accessoryView = scroll
        }
        // Cancel is the default button: Return must not delete.
        alert.addButton(withTitle: "Cancel")
        alert.addButton(withTitle: "Move to Trash")
        return alert.runModal() == .alertSecondButtonReturn
    }
}
