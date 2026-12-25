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

    func rowsChanged() {
        mergedDirty = true
        queryRuntime.rowsRevision += 1
    }

    /// True when the loaded rows are only the largest and newest of the scan.
    var loadedRowsAreCapped: Bool {
        rows.count >= Self.rowCap || recentRows.count >= Self.rowCap
    }

    /// Live/partial results, computed once per change: a render reads them
    /// several times.
    private var legacyFiltered: [EntryRow] {
        let runtime = queryRuntime
        let key = activeQueryKey
        if let live = runtime.live, live.matches(key, scanRoot, runtime.rowsRevision) {
            return live.rows
        }
        let rows = filteredLoadedRows
        runtime.live = LiveResult(key: key, root: scanRoot, revision: runtime.rowsRevision, rows: rows)
        return rows
    }

    private var filteredLoadedRows: [EntryRow] {
        let now = UInt64(Self.queryNow().timeIntervalSince1970 * 1_000_000_000)
        let cutoff: UInt64? = createdWindow == .all
            ? nil
            : now - UInt64(createdWindow.rawValue) * 86_400_000_000_000
        let modifiedCutoff: UInt64? = modifiedWindow == .all
            ? nil
            : now - UInt64(modifiedWindow.rawValue) * 86_400_000_000_000
        return sort.sorted(mergedRows.filter { row in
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
        })
    }

    /// Filters that may be hiding items, named as in the filter row. Metadata
    /// files are hidden by default (FR-008) and have their own checkbox.
    var activeFilters: [String] {
        [
            ("Created", createdWindow != .all),
            ("Modified", modifiedWindow != .all),
            ("Kind", kindFilter != .all),
            ("Size", sizePreset != .all),
            ("Depth", maxDepth != 0),
            ("Extension", !extensionFilter.isEmpty),
            ("Name", !nameFilter.isEmpty),
            ("Likely junk", !showLikelyJunk)
        ].filter(\.1).map(\.0)
    }

    /// Show everything except metadata files; the sort order is kept.
    func clearFilters() {
        createdWindow = .all
        modifiedWindow = .all
        kindFilter = .all
        sizePreset = .all
        maxDepth = 0
        extensionFilter = ""
        nameFilter = ""
        showLikelyJunk = true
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
