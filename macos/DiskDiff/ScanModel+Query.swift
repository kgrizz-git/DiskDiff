import DiskScan
import Foundation

struct QueryParams {
    let created: Int64
    let modified: Int64
    let kind: Int32
    let sort: Int32
}

/// Collects rows returned by the engine's persisted-entry query callback.
final class QueryCollector {
    let root: String
    var rows: [EntryRow] = []

    init(root: String) {
        self.root = root
    }
}

let queryTrampoline: DiskBatchCb = { entries, count, user in
    guard let entries, let user else { return 1 }
    let collector = Unmanaged<QueryCollector>.fromOpaque(user).takeUnretainedValue()
    collector.rows.reserveCapacity(collector.rows.count + count)
    for index in 0 ..< count {
        let record = entries[index]
        guard let rawPath = record.path else { continue }
        let pathBytes = UnsafeBufferPointer(
            start: UnsafeRawPointer(rawPath).assumingMemoryBound(to: UInt8.self),
            count: Int(record.path_len)
        ).map { $0 }
        collector.rows.append(
            EntryRow(
                pathBytes: pathBytes,
                kind: record.kind,
                ondisk: record.size_ondisk,
                logical: record.size_logical,
                birth: record.birth_unix_ns,
                mtime: record.mtime_unix_ns,
                root: collector.root
            )
        )
    }
    return 0
}

extension ScanModel {
    var hasStoredFilterQuery: Bool {
        persisted == 1 && snapshotId > 0 && !scanRoot.isEmpty
    }

    private var storedQueryKey: String {
        [
            String(snapshotId),
            String(createdWindow.rawValue),
            String(modifiedWindow.rawValue),
            showMetadataJunk ? "1" : "0",
            showLikelyJunk ? "1" : "0",
            kindFilter.rawValue,
            sizePreset.rawValue,
            sizeBasis.rawValue,
            extensionFilter,
            nameFilter,
            String(maxDepth),
            sortOrder.rawValue
        ].joined(separator: "|")
    }

    /// Complete saved snapshots answer filters over every stored entry rather
    /// than only the capped in-memory rows. Returns nil when no persisted
    /// snapshot is available (live/partial/store-error scans use the live set).
    func queryFilteredRows() -> [EntryRow]? {
        guard hasStoredFilterQuery else { return nil }
        let key = storedQueryKey
        if queryCacheKey == key, let rows = queryCacheRows {
            return rows
        }
        guard let result = runStoredQuery() else { return nil }
        let rows = result.rows.filter { !removedRowIDs.contains($0.id) }
        let excluded = result.rows.count - rows.count
        queryCacheKey = key
        queryCacheRows = rows
        queryCacheTotal = max(0, result.total - excluded)
        return rows
    }

    private func runStoredQuery() -> (rows: [EntryRow], total: Int)? {
        let now = UInt64(Date().timeIntervalSince1970 * 1_000_000_000)
        let dayNS: UInt64 = 86_400_000_000_000
        let createdCutoff = createdWindow == .all
            ? 0
            : Int64(now - UInt64(createdWindow.rawValue) * dayNS)
        let modifiedCutoff = modifiedWindow == .all
            ? 0
            : Int64(now - UInt64(modifiedWindow.rawValue) * dayNS)
        let kindValue: Int32 = switch kindFilter {
        case .files: 1
        case .folders: 2
        default: 0
        }
        let sortValue: Int32 = switch sortOrder {
        case .created: 1
        case .modified: 2
        default: 0
        }
        let collector = QueryCollector(root: scanRoot)
        var total: UInt64 = 0
        let resultCode: Int32 = Self.storeURL.path.withCString { dbC in
            scanRoot.withCString { rootC in
                extensionFilter.withCString { extC in
                    nameFilter.withCString { nameC in
                        var opts = makeQueryOptions(
                            dbC: dbC, rootC: rootC, extC: extC, nameC: nameC,
                            params: QueryParams(
                                created: createdCutoff, modified: modifiedCutoff,
                                kind: kindValue, sort: sortValue
                            )
                        )
                        return diskscan_query_entries(
                            &opts,
                            queryTrampoline,
                            Unmanaged.passUnretained(collector).toOpaque(),
                            &total
                        )
                    }
                }
            }
        }
        guard resultCode == 0 else { return nil }
        return (collector.rows, Int(total))
    }

    private func makeQueryOptions(
        dbC: UnsafePointer<CChar>?, rootC: UnsafePointer<CChar>?,
        extC: UnsafePointer<CChar>?, nameC: UnsafePointer<CChar>?,
        params: QueryParams
    ) -> DiskQueryOptions {
        var opts = DiskQueryOptions()
        opts.db_path = dbC
        opts.root = rootC
        opts.extension = extC
        opts.name = nameC
        opts.snapshot_id = snapshotId
        opts.size_floor = sizePreset == .all ? 0 : sizePreset.floor
        opts.created_cutoff_ns = params.created
        opts.modified_cutoff_ns = params.modified
        opts.kind_filter = params.kind
        opts.show_metadata = showMetadataJunk ? 1 : 0
        opts.show_likely_junk = showLikelyJunk ? 1 : 0
        opts.size_basis = sizeBasis == .logical ? 1 : 0
        opts.sort_order = params.sort
        opts.max_depth = Int32(maxDepth)
        opts.limit = UInt32(Self.rowCap)
        opts.reserved = 0
        return opts
    }
}
