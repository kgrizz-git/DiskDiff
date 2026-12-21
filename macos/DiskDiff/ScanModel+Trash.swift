import DiskScan
import Foundation
import SwiftUI

extension ScanModel {
    func trash(selection: Set<String>) {
        let victims = mergedRows.filter { selection.contains($0.id) }
        guard !victims.isEmpty else { return }
        // Re-check with real-path resolution right before the action; the row
        // flag is lexical only. One resolution per victim.
        var protectedItems: [EntryRow] = []
        var allowed: [EntryRow] = []
        for victim in victims {
            if Self.reallyProtected(victim) {
                protectedItems.append(victim)
            } else {
                allowed.append(victim)
            }
        }
        guard !allowed.isEmpty else {
            trashMessage = "Nothing to trash: all \(protectedItems.count) selected item(s) are protected."
            return
        }
        let bytes = allowed.reduce(UInt64(0)) { $0 + $1.ondisk }
        let logicalBytes = allowed.reduce(UInt64(0)) { $0 + $1.logical }
        let sample = allowed.prefix(3).map(\.path)
        let confirmation = TrashConfirmation(
            count: allowed.count, bytes: bytes, logicalBytes: logicalBytes,
            protected: protectedItems.count, sample: Array(sample), volume: scanRoot
        )
        guard confirm(confirmation) else { return }

        var moved = Set<String>()
        var failures: [String] = []
        for victim in allowed {
            var resulting: NSURL?
            do {
                try FileManager.default.trashItem(
                    at: victim.fileURL, resultingItemURL: &resulting
                )
                moved.insert(victim.id)
                if !logTrash(victim, trashPath: resulting?.path ?? "") {
                    failures.append("audit log failed for \(victim.name)")
                }
            } catch {
                failures.append("\(victim.name): \(error.localizedDescription)")
            }
        }
        rows.removeAll { moved.contains($0.id) }
        recentRows.removeAll { moved.contains($0.id) }
        if failures.isEmpty {
            trashMessage = "Moved \(moved.count) item(s) to the Trash (audited)."
        } else {
            trashMessage = "Moved \(moved.count); \(failures.count) problem(s): "
                + failures.prefix(3).joined(separator: "; ")
        }
    }

    static func reallyProtected(_ row: EntryRow) -> Bool {
        EntryRow.withCString(row.pathBytes) {
            diskscan_trash_denylisted($0, Int32(row.kind)) != 0
        }
    }

    struct TrashConfirmation {
        let count: Int
        let bytes: UInt64
        let logicalBytes: UInt64
        let protected: Int
        let sample: [String]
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
            + request.sample.joined(separator: "\n")
        if request.count > request.sample.count { info += "\n…" }
        if request.protected > 0 { info += "\n\n\(request.protected) protected item(s) will be skipped." }
        info += "\n\nHigh-regret action: check the paths before confirming."
        alert.informativeText = info
        alert.addButton(withTitle: "Move to Trash")
        alert.addButton(withTitle: "Cancel")
        return alert.runModal() == .alertFirstButtonReturn
    }

    @discardableResult
    func logTrash(_ row: EntryRow, trashPath: String) -> Bool {
        var store: OpaquePointer?
        guard diskscan_store_open(Self.storeURL.path, &store) == 0, let store else { return false }
        defer { diskscan_store_close(store) }
        let result: Int32 = row.path.withCString { pathC in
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
}
