import DiskScan
import Foundation

/// Runtime state for the asynchronous persisted query (main-thread owned).
final class QueryRuntime {
    var attemptKey: String?
    var failedKey: String?
    var work: DispatchWorkItem?
    /// Hex-encoded raw path prefixes moved to Trash in this session.
    var removedPrefixes: Set<String> = []

    func reset() {
        work?.cancel()
        work = nil
        attemptKey = nil
        failedKey = nil
        removedPrefixes = []
    }
}

/// Owned strings/values captured on main and read by the query worker.
struct StoredQueryRequest {
    let dbPath: String
    let root: String
    let extensionFilter: String
    let nameFilter: String
    let excludeHex: String
    let snapshotId: UInt64
    let sizeFloor: UInt64
    let createdCutoff: Int64
    let modifiedCutoff: Int64
    let kindValue: Int32
    let sortValue: Int32
    let showMetadata: Int32
    let showLikelyJunk: Int32
    let sizeBasis: Int32
    let maxDepth: Int32
    let limit: UInt32
}

struct QueryPointers {
    let database: UnsafePointer<CChar>?
    let root: UnsafePointer<CChar>?
    let ext: UnsafePointer<CChar>?
    let name: UnsafePointer<CChar>?
    let exclude: UnsafePointer<CChar>?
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

    /// True only when saved-result rows for the current filters are loaded.
    var usesSavedQueryResults: Bool {
        queryFilteredRows() != nil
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

    /// Filter key plus session Trash exclusions and, only for relative date
    /// windows, the current minute so those windows refresh over time.
    var activeQueryKey: String {
        let excludes = queryRuntime.removedPrefixes.sorted().joined(separator: ",")
        var key = storedQueryKey + "|" + excludes
        if createdWindow != .all || modifiedWindow != .all {
            key += "|" + String(Int(Date().timeIntervalSince1970 / 60))
        }
        return key
    }

    /// Complete saved snapshots answer filters over every stored entry rather
    /// than only the capped in-memory rows. If the background query has not
    /// completed yet (or failed), returns nil so the live capped set shows.
    func queryFilteredRows() -> [EntryRow]? {
        guard hasStoredFilterQuery else { return nil }
        let key = activeQueryKey
        if queryCacheKey == key, let rows = queryCacheRows {
            return rows
        }
        scheduleStoredQueryIfNeeded(key: key)
        return nil
    }

    private func makeStoredQueryRequest() -> StoredQueryRequest {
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
        return StoredQueryRequest(
            dbPath: Self.storeURL.path,
            root: scanRoot,
            extensionFilter: extensionFilter,
            nameFilter: nameFilter,
            excludeHex: queryRuntime.removedPrefixes.sorted().joined(separator: "\n"),
            snapshotId: snapshotId,
            sizeFloor: sizePreset == .all ? 0 : sizePreset.floor,
            createdCutoff: createdCutoff,
            modifiedCutoff: modifiedCutoff,
            kindValue: kindValue,
            sortValue: sortValue,
            showMetadata: showMetadataJunk ? 1 : 0,
            showLikelyJunk: showLikelyJunk ? 1 : 0,
            sizeBasis: sizeBasis == .logical ? 1 : 0,
            maxDepth: Int32(maxDepth),
            limit: UInt32(Self.rowCap)
        )
    }

    private func scheduleStoredQueryIfNeeded(key: String) {
        let runtime = queryRuntime
        if runtime.attemptKey == key || runtime.failedKey == key { return }
        runtime.attemptKey = key
        let request = makeStoredQueryRequest()
        let work = DispatchWorkItem { [weak self] in
            guard let self, self.queryRuntime.attemptKey == key else { return }
            DispatchQueue.global(qos: .userInitiated).async {
                let result = Self.runStoredQuery(request)
                DispatchQueue.main.async {
                    if self.queryRuntime.attemptKey == key {
                        self.queryRuntime.attemptKey = nil
                    }
                    guard self.activeQueryKey == key else { return }
                    if let result {
                        self.queryCacheKey = key
                        self.queryCacheRows = result.rows
                        self.queryCacheTotal = result.total
                        self.queryRuntime.failedKey = nil
                    } else {
                        self.queryCacheKey = nil
                        self.queryCacheRows = nil
                        self.queryRuntime.failedKey = key
                    }
                    self.queryRevision += 1
                }
            }
        }
        runtime.work?.cancel()
        runtime.work = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.05, execute: work)
    }

    private static func runStoredQuery(_ request: StoredQueryRequest) -> (rows: [EntryRow], total: Int)? {
        let collector = QueryCollector(root: request.root)
        var total: UInt64 = 0
        let resultCode: Int32 = request.dbPath.withCString { dbC in
            request.root.withCString { rootC in
                request.extensionFilter.withCString { extC in
                    request.nameFilter.withCString { nameC in
                        request.excludeHex.withCString { excludeC in
                            var opts = options(request, QueryPointers(
                                database: dbC,
                                root: rootC,
                                ext: extC,
                                name: nameC,
                                exclude: excludeC
                            ))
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
        }
        guard resultCode == 0 else { return nil }
        return (collector.rows, Int(total))
    }

    private static func options(
        _ request: StoredQueryRequest, _ pointers: QueryPointers
    ) -> DiskQueryOptions {
        var opts = DiskQueryOptions()
        opts.db_path = pointers.database
        opts.root = pointers.root
        opts.extension = pointers.ext
        opts.name = pointers.name
        opts.exclude_hex = pointers.exclude
        opts.snapshot_id = request.snapshotId
        opts.size_floor = request.sizeFloor
        opts.created_cutoff_ns = request.createdCutoff
        opts.modified_cutoff_ns = request.modifiedCutoff
        opts.kind_filter = request.kindValue
        opts.show_metadata = request.showMetadata
        opts.show_likely_junk = request.showLikelyJunk
        opts.size_basis = request.sizeBasis
        opts.sort_order = request.sortValue
        opts.max_depth = request.maxDepth
        opts.limit = request.limit
        opts.reserved = 0
        return opts
    }
}
