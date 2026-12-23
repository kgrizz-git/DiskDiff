import DiskScan
import Foundation

extension ScanModel {
    var filtered: [EntryRow] {
        if let rows = queryFilteredRows() { return rows }
        return legacyFiltered
    }

    var filteredTotal: Int {
        if queryFilteredRows() != nil { return queryCacheTotal }
        return legacyFiltered.count
    }

    /// Live/partial result filtering over the capped in-memory rows.
    private var legacyFiltered: [EntryRow] {
        let now = UInt64(Date().timeIntervalSince1970 * 1_000_000_000)
        let cutoff: UInt64? = createdWindow == .all
            ? nil
            : now - UInt64(createdWindow.rawValue) * 86_400_000_000_000
        let modifiedCutoff: UInt64? = modifiedWindow == .all
            ? nil
            : now - UInt64(modifiedWindow.rawValue) * 86_400_000_000_000
        return mergedRows.filter { row in
            if let cutoff, row.createdStamp < cutoff { return false }
            if let modifiedCutoff, row.mtime < modifiedCutoff { return false }
            if row.junk == .metadata, !showMetadataJunk { return false }
            if row.junk == .likely, !showLikelyJunk { return false }
            switch kindFilter {
            case .all: break
            case .files: if row.isDir { return false }
            case .folders: if !row.isDir { return false }
            }
            if maxDepth > 0, depth(of: row) > maxDepth { return false }
            if !extensionFilter.isEmpty {
                let wanted = extensionFilter
                    .trimmingCharacters(in: CharacterSet(charactersIn: " .")).lowercased()
                let actual = (row.name as NSString).pathExtension.lowercased()
                if wanted != actual { return false }
            }
            if !nameFilter.isEmpty, !row.name.lowercased().contains(nameFilter.lowercased()) {
                return false
            }
            if sizePreset != .all, sizeBasis.value(row) <= sizePreset.floor { return false }
            return true
        }.sorted {
            switch sortOrder {
            case .size: return sizeBasis.value($0) > sizeBasis.value($1)
            case .created: return $0.createdStamp > $1.createdStamp
            case .modified: return $0.mtime > $1.mtime
            }
        }
    }

    var displayRows: [EntryRow] { Array(filtered.prefix(Self.displayCap)) }

    /// Loaded and persisted-query rows, for selection actions such as Trash.
    var knownRows: [EntryRow] {
        guard let cached = queryFilteredRows() else { return mergedRows }
        var seen = Set<String>()
        var out: [EntryRow] = []
        for row in mergedRows + cached where seen.insert(row.id).inserted {
            out.append(row)
        }
        return out
    }

    private func depth(of row: EntryRow) -> Int {
        let rel = EntryRow.relative(row.pathBytes, to: Array(scanRoot.utf8))
        return rel.split(separator: UInt8(ascii: "/")).count
    }

    func skipSelection(_ selection: Set<String>) {
        guard running, let handle else { return }
        var failed = false
        var skipped = 0
        // Only directories can be skipped; the ABI takes raw path bytes.
        for row in knownRows where selection.contains(row.id) && row.isDir {
            EntryRow.withCString(row.pathBytes) { path in
                if diskscan_scan_skip(handle, path) == 0 {
                    skipped += 1
                } else {
                    failed = true
                }
            }
        }
        if failed {
            trashMessage = "Some selected folders could not be skipped."
        } else if skipped == 0 {
            trashMessage = "Skip applies to folders: select a folder while scanning."
        }
    }

    func selectionHasDirectory(_ selection: Set<String>) -> Bool {
        knownRows.contains { selection.contains($0.id) && $0.isDir }
    }

    func cancel() {
        if let handle {
            _ = diskscan_scan_cancel(handle)
        } else {
            // No handle yet (preflight): remember the request.
            cancelRequested = true
        }
    }
}
