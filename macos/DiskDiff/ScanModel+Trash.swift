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
                DispatchQueue.main.async {
                    self?.finishTrashPrompt(
                        allowed: result.allowed, protectedCount: result.protectedItems.count
                    )
                }
            }
            return
        }
        let result = Self.partition(victims)
        finishTrashPrompt(allowed: result.allowed, protectedCount: result.protectedItems.count)
    }

    private func finishTrashPrompt(allowed: [EntryRow], protectedCount: Int) {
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
        guard confirm(confirmation(for: allowed, protected: protectedCount)) else {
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
                outcome = Self.moveAll(allowed, store: store)
                diskscan_store_close(store)
            }
            DispatchQueue.main.async {
                self.isTrashing = false
                guard hasStore else {
                    self.trashMessage = "Trash cancelled: the audit database is unavailable."
                    return
                }
                self.removeMoved(outcome.moved, movedRows: outcome.movedRows)
                self.report(moved: outcome.moved.count, failures: outcome.failures)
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

    func confirmation(for allowed: [EntryRow], protected: Int) -> TrashConfirmation {
        let bytes = allowed.reduce(UInt64(0)) { $0 + $1.ondisk }
        let logicalBytes = allowed.reduce(UInt64(0)) { $0 + $1.logical }
        let rootURL = URL(fileURLWithPath: scanRoot)
        var volume = scanRoot
        if let volumeURL = (try? rootURL.resourceValues(forKeys: [.volumeURLKey]))?.volume {
            volume = volumeURL.path
        }
        return TrashConfirmation(
            count: allowed.count, folders: allowed.filter(\.isDir).count,
            bytes: bytes, logicalBytes: logicalBytes,
            protected: protected, paths: allowed.map(\.path), volume: volume
        )
    }

    struct MoveOutcome {
        var moved = Set<String>()
        var movedRows: [EntryRow] = []
        var failures: [String] = []
    }

    static func moveAll(_ allowed: [EntryRow], store: OpaquePointer) -> MoveOutcome {
        var outcome = MoveOutcome()
        for victim in allowed {
            // Revalidate direct and subtree protection immediately before
            // moving: a file may have become a directory during the prompt.
            if Self.reallyProtected(victim) {
                outcome.failures.append("\(victim.name): now protected, left in place")
                continue
            }
            // Audit row first: a crash after trashItem still leaves a record.
            let auditID = Self.beginTrash(victim, store: store)
            guard auditID > 0 else {
                outcome.failures.append("audit log unavailable for \(victim.name); left in place")
                continue
            }
            var resulting: NSURL?
            do {
                try FileManager.default.trashItem(
                    at: victim.fileURL, resultingItemURL: &resulting
                )
                outcome.moved.insert(victim.id)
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

    /// Cached descendants of a moved directory go with it.
    func removeMoved(_ moved: Set<String>, movedRows: [EntryRow]) {
        func keep(_ row: EntryRow) -> Bool {
            if moved.contains(row.id) { return false }
            for parent in movedRows where parent.isDir {
                let parentBytes = parent.pathBytes
                let isDescendant =
                    row.pathBytes.count > parentBytes.count
                        && row.pathBytes.starts(with: parentBytes)
                        && row.pathBytes[parentBytes.count] == UInt8(ascii: "/")
                if isDescendant { return false }
            }
            return true
        }
        // Exclude the moved paths (and descendants, via prefix) from later
        // persisted queries for this session's snapshot.
        for row in movedRows {
            queryRuntime.removedPrefixes.insert(row.id)
        }
        rows.removeAll { !keep($0) }
        recentRows.removeAll { !keep($0) }
        queryCacheKey = nil
        queryCacheRows = nil
        queryCacheTotal = 0
        queryRuntime.work?.cancel()
        queryRuntime.attemptKey = nil
        queryRuntime.pendingKey = nil
        queryRuntime.failedKey = nil
    }

    static func beginTrash(_ row: EntryRow, store: OpaquePointer) -> Int64 {
        row.auditPath.withCString { pathC in
            "user-confirmed".withCString { ruleC in
                diskscan_begin_trash(store, pathC, row.ondisk, ruleC)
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
        /// Folders in `count`; their contents are missing from the byte totals.
        let folders: Int
        let bytes: UInt64
        let logicalBytes: UInt64
        let protected: Int
        let paths: [String]
        let volume: String

        /// Never presents a folder's zero directory row as its size.
        var sizeSummary: String {
            let unknown = "not computed for \(folders) folder\(folders == 1 ? "" : "s")"
            if folders > 0, folders == count { return "Size: \(unknown)" }
            let known = "On disk: \(ByteFormat.string(bytes))"
                + " · Logical: \(ByteFormat.string(logicalBytes))"
            return folders == 0 ? known : "\(known) (excluding folders; \(unknown))"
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
