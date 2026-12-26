import DiskScan
import Foundation

/// An item moved to the Trash since the scan, with the size it had in the
/// totals of the folders above it.
struct RemovedItem: Hashable {
    /// Hex-encoded raw path bytes.
    let id: String
    let logical: UInt64
    let ondisk: UInt64
    /// Contained hardlinked or cloned files, at the scan or when moved.
    let shared: Bool

    /// One `DiskQueryOptions.exclude_hex` line.
    var queryLine: String { "\(id) \(logical) \(ondisk) \(shared ? 1 : 0)" }
}

/// Current on-disk size of a Trash selection.
struct TrashMeasurement {
    var items: [String: DiskMeasure] = [:]
    var total = DiskMeasure()
}

extension ScanModel {
    /// Folder totals of a finished scan, complete or partial; nil on failure.
    /// `visible` is how many folders the scan may list, which can exceed the
    /// rows returned. Call after wait and before free, off the main thread.
    static func folderRows(handle: OpaquePointer, root: String) -> (rows: [EntryRow], visible: Int)? {
        let collector = QueryCollector(root: root)
        let user = Unmanaged.passUnretained(collector).toOpaque()
        var visible: UInt32 = 0
        guard diskscan_scan_folders_visible(
            handle, UInt32(rowCap), queryTrampoline, user, &visible
        ) == 0
        else {
            return nil
        }
        return (collector.rows, Int(visible))
    }

    static func sortValue(_ row: EntryRow) -> UInt64 { max(row.ondisk, row.logical) }

    /// Replace the streamed, size-less folder rows. Folders get their own cap:
    /// every large file has folders above it that are at least as large, so a
    /// shared cap would push files out of the list.
    func applyFolderTotals(
        _ folders: [EntryRow], visible: Int? = nil, cap: Int = ScanModel.rowCap
    ) {
        rows = rows.filter { !$0.isDir }
            + folders.sorted { Self.sortValue($0) > Self.sortValue($1) }.prefix(cap)
        recentRows = recentRows.filter { !$0.isDir }
            + folders.sorted { $0.createdStamp > $1.createdStamp }.prefix(cap)
        // The loaded set is the union of the two caps. `visible > cap` is not
        // enough: that union can still hold every folder. Streaming may have
        // dropped folders that these totals put back, so recompute the note.
        let kept = Set(rows.filter(\.isDir).map(\.id))
            .union(recentRows.filter(\.isDir).map(\.id))
        let listed = visible ?? Set(folders.map(\.id)).count
        queryRuntime.rowsTrimmed = queryRuntime.filesTrimmed || kept.count < listed
    }

    /// Measure a selection as it is on disk now; nil if the engine refuses.
    static func measure(_ items: [EntryRow]) -> TrashMeasurement? {
        let paths = items.map { item in EntryRow.withCString(item.pathBytes) { strdup($0) } }
        defer { paths.forEach { free($0) } }
        let pointers = paths.map { UnsafePointer($0) }
        var results = [DiskMeasure](repeating: DiskMeasure(), count: items.count)
        var measurement = TrashMeasurement()
        guard diskscan_measure(pointers, items.count, &results, &measurement.total) == 0 else {
            return nil
        }
        for (item, result) in zip(items, results) {
            measurement.items[item.id] = result
        }
        return measurement
    }

    /// What each moved item contributed to the folders above it. The scanned
    /// size is what those totals include; the measured one is a fallback.
    /// Results stay in `moved` order. Ancestors are reduced deepest-first, so
    /// a descendant already in this batch is not subtracted again later.
    static func removals(
        _ moved: [EntryRow], measured: [String: DiskMeasure]
    ) -> [RemovedItem] {
        let order = moved.indices.sorted { left, right in
            depth(moved[left]) > depth(moved[right])
        }
        var slots: [Int: RemovedItem] = [:]
        var done: [RemovalStep] = []
        for index in order {
            let row = moved[index]
            let current = measured[row.id]
            // A folder whose scan total never arrived still has to drop any
            // descendant that moved in this batch. `subtract` skips an unknown
            // size, and the measurement still includes that descendant.
            // Without a measurement, a known scan size is the only figure left.
            let measuredLogical = current?.logical ?? (row.sizeKnown ? row.logical : 0)
            let measuredOndisk = current?.ondisk ?? (row.sizeKnown ? row.ondisk : 0)
            var logical = row.sizeKnown ? row.logical : measuredLogical
            var ondisk = row.sizeKnown ? row.ondisk : measuredOndisk
            var leftLogical = measuredLogical
            var leftOndisk = measuredOndisk
            for earlier in done where row.contains(earlier.row) {
                // A scanned total includes the descendant as the scan counted
                // it. A measurement includes the descendant as it is on disk
                // now, which can differ after the scan.
                let dropLogical = row.sizeKnown ? earlier.item.logical : earlier.measuredLogical
                let dropOndisk = row.sizeKnown ? earlier.item.ondisk : earlier.measuredOndisk
                logical -= min(logical, dropLogical)
                ondisk -= min(ondisk, dropOndisk)
                leftLogical -= min(leftLogical, earlier.measuredLogical)
                leftOndisk -= min(leftOndisk, earlier.measuredOndisk)
            }
            let item = RemovedItem(
                id: row.id,
                logical: logical,
                ondisk: ondisk,
                // The scanned size leaves the totals, so its sharing counts
                // even if the item was replaced since. Without a measurement,
                // assume the cautious answer.
                shared: row.shared || current.map { $0.shared != 0 } ?? true
            )
            slots[index] = item
            done.append(
                RemovalStep(
                    row: row, item: item,
                    measuredLogical: leftLogical, measuredOndisk: leftOndisk
                )
            )
        }
        return moved.indices.compactMap { slots[$0] }
    }

    /// One moved item after its descendants in the same batch were removed.
    /// `item` is the size ancestors with a scanned total should drop.
    /// The measured pair is what an unmeasured ancestor should drop.
    private struct RemovalStep {
        let row: EntryRow
        let item: RemovedItem
        let measuredLogical: UInt64
        let measuredOndisk: UInt64
    }

    /// Path depth, used only to reduce a nested Trash batch from the leaves up.
    private static func depth(_ row: EntryRow) -> Int {
        row.pathBytes.filter { $0 == UInt8(ascii: "/") }.count
    }
}
