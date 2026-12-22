import AppKit
import DiskScan
import Foundation
import SwiftUI

extension ScanModel {
    static func reallyProtected(_ row: EntryRow) -> Bool {
        EntryRow.withCString(row.pathBytes) {
            diskscan_trash_denylisted($0, Int32(row.kind)) != 0
        }
    }

    func trash(selection: Set<String>) {
        // The table's Delete handler and the footer button share this guard.
        guard !running else { return }
        let victims = mergedRows.filter { selection.contains($0.id) }
        guard !victims.isEmpty else { return }
        let (protectedItems, allowed) = partition(victims)
        guard !allowed.isEmpty else {
            trashMessage =
                "Nothing to trash: all \(protectedItems.count) selected item(s) are protected."
            return
        }
        guard confirm(confirmation(for: allowed, protected: protectedItems.count)) else { return }
        // The audit store must be reachable before anything moves; the row
        // itself is written right after the move (the destination only
        // exists then) and a failed write is reported.
        guard let store = openStore() else {
            trashMessage = "Trash cancelled: the audit database is unavailable."
            return
        }
        defer { diskscan_store_close(store) }

        let outcome = moveAll(allowed, store: store)
        removeMoved(outcome.moved, movedRows: outcome.movedRows)
        report(moved: outcome.moved.count, failures: outcome.failures)
    }

    /// Resolves each victim once: real protection for the action path.
    func partition(_ victims: [EntryRow]) -> (protectedItems: [EntryRow], allowed: [EntryRow]) {
        var protectedItems: [EntryRow] = []
        var allowed: [EntryRow] = []
        for victim in victims {
            if Self.reallyProtected(victim) {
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
            count: allowed.count, bytes: bytes, logicalBytes: logicalBytes,
            protected: protected, paths: allowed.map(\.path), volume: volume
        )
    }

    struct MoveOutcome {
        var moved = Set<String>()
        var movedRows: [EntryRow] = []
        var failures: [String] = []
    }

    func moveAll(_ allowed: [EntryRow], store: OpaquePointer) -> MoveOutcome {
        var outcome = MoveOutcome()
        for victim in allowed {
            // The path or a parent may have changed while confirming.
            if Self.reallyProtected(victim) {
                outcome.failures.append("\(victim.name): now protected, left in place")
                continue
            }
            var resulting: NSURL?
            do {
                try FileManager.default.trashItem(
                    at: victim.fileURL, resultingItemURL: &resulting
                )
                outcome.moved.insert(victim.id)
                outcome.movedRows.append(victim)
                if !logTrash(victim, trashPath: resulting?.path ?? "", store: store) {
                    outcome.failures.append("audit log failed for \(victim.name)")
                }
            } catch {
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
    func openStore() -> OpaquePointer? {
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
        rows.removeAll { !keep($0) }
        recentRows.removeAll { !keep($0) }
    }

    @discardableResult
    func logTrash(_ row: EntryRow, trashPath: String, store: OpaquePointer) -> Bool {
        // Lossless identity in the audit row: UTF-8 when possible, hex otherwise.
        let auditPath = row.utf8PathString ?? "hex:\(row.id)"
        let result: Int32 = auditPath.withCString { pathC in
            trashPath.withCString { trashC in
                "user-confirmed".withCString { rule in
                    "pending".withCString { restore in
                        diskscan_log_trash(store, pathC, trashC, row.ondisk, rule, restore)
                    }
                }
            }
        }
        return result == 0
    }

    struct TrashConfirmation {
        let count: Int
        let bytes: UInt64
        let logicalBytes: UInt64
        let protected: Int
        let paths: [String]
        let volume: String
    }

    func confirm(_ request: TrashConfirmation) -> Bool {
        if let confirmTrash {
            return confirmTrash(request.count)
        }
        let alert = NSAlert()
        alert.messageText = "Move \(request.count) item\(request.count == 1 ? "" : "s") to the Trash?"
        var info = "Volume: \(request.volume)\nOn disk: \(ByteFormat.string(request.bytes))"
            + " · Logical: \(ByteFormat.string(request.logicalBytes))\n\n"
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
