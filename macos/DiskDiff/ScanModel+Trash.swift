import DiskScan
import Foundation
import SwiftUI

extension ScanModel {
    func trash(selection: Set<String>) {
        let victims = rows.filter { selection.contains($0.id) }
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
        let sample = allowed.prefix(3).map(\.path)
        guard confirm(
            count: allowed.count, bytes: bytes, protected: protectedItems.count,
            sample: Array(sample), volume: scanRoot
        )
        else { return }

        var moved = Set<String>()
        var failures: [String] = []
        for victim in allowed {
            var resulting: NSURL?
            do {
                try FileManager.default.trashItem(
                    at: URL(fileURLWithPath: victim.path), resultingItemURL: &resulting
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
        if failures.isEmpty {
            trashMessage = "Moved \(moved.count) item(s) to the Trash (audited)."
        } else {
            trashMessage = "Moved \(moved.count); \(failures.count) problem(s): "
                + failures.prefix(3).joined(separator: "; ")
        }
    }

    static func reallyProtected(_ row: EntryRow) -> Bool {
        row.path.withCString { diskscan_trash_denylisted($0, Int32(row.kind)) != 0 }
    }

    func confirm(
        count: Int, bytes: UInt64, protected: Int, sample: [String], volume: String
    ) -> Bool {
        if let confirmTrash {
            return confirmTrash(count)
        }
        let alert = NSAlert()
        alert.messageText = "Move \(count) item\(count == 1 ? "" : "s") to the Trash?"
        var info = "Volume: \(volume)\nOn disk: \(ByteFormat.string(bytes))\n\n"
            + sample.joined(separator: "\n")
        if count > sample.count { info += "\n…" }
        if protected > 0 { info += "\n\n\(protected) protected item(s) will be skipped." }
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
