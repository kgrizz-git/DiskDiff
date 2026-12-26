import DiskScan
import Foundation

/// Collision-free persisted-query identity. Filter strings are typed fields so
/// a `|` inside a name or extension cannot alias a different filter pair.
struct QueryKey: Hashable {
    let snapshotId: UInt64
    let createdWindow: CreatedWindow
    let modifiedWindow: CreatedWindow
    let showMetadataJunk: Bool
    let showLikelyJunk: Bool
    let kindFilter: KindFilter
    let sizePreset: SizePreset
    let sizeBasis: SizeBasis
    let extensionFilter: String
    let nameFilter: String
    let maxDepth: Int
    var sort: RowSort
    let excludes: [String]
    /// Present only for relative date windows; all-time keys omit it.
    var minute: Int?
}

/// The filtered and sorted live rows, valid for one key, root and revision.
struct LiveResult {
    let key: QueryKey
    let root: String
    let revision: Int
    let rows: [EntryRow]

    func matches(_ key: QueryKey, _ root: String, _ revision: Int) -> Bool {
        self.revision == revision && self.root == root && self.key == key
    }
}

/// Runtime state for the asynchronous persisted query (main-thread owned).
final class QueryRuntime {
    /// Latest debounced request awaiting its 50 ms delay.
    var attemptKey: QueryKey?
    /// Background query currently executing (one at a time).
    var runningKey: QueryKey?
    /// Latest stable key waiting for the running query to finish.
    var pendingKey: QueryKey?
    var failedKey: QueryKey?
    var work: DispatchWorkItem?
    var live: LiveResult?
    var rowsRevision = 0
    /// Rows were dropped to respect the cap during this scan.
    var rowsTrimmed = false
    /// A file left both capped lists. Folder totals can restore folders, not files.
    var filesTrimmed = false
    /// Items moved to Trash in this session.
    var removed: Set<RemovedItem> = []

    /// `exclude_hex` lines in a stable order.
    var removedLines: [String] { removed.map(\.queryLine).sorted() }

    func reset() {
        work?.cancel()
        work = nil
        attemptKey = nil
        runningKey = nil
        pendingKey = nil
        failedKey = nil
        rowsTrimmed = false
        filesTrimmed = false
        removed = []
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
    let sort: RowSort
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
        if let row = EntryRow(entries[index], root: collector.root) {
            collector.rows.append(row)
        }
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

    /// True while the list still shows the previous saved order or minute.
    /// The header already names the new sort, so the list says it is updating.
    var savedResultsUpdating: Bool {
        guard hasStoredFilterQuery else { return false }
        let key = activeQueryKey
        if queryCacheKey == key { return false }
        return staleSavedRows(for: key) != nil
    }

    /// Filter key plus session Trash exclusions and, only for relative date
    /// windows, the current minute so those windows refresh over time.
    var activeQueryKey: QueryKey {
        let minute: Int?
        if createdWindow != .all || modifiedWindow != .all {
            minute = Int(Self.queryNow().timeIntervalSince1970 / 60)
        } else {
            minute = nil
        }
        return QueryKey(
            snapshotId: snapshotId,
            createdWindow: createdWindow,
            modifiedWindow: modifiedWindow,
            showMetadataJunk: showMetadataJunk,
            showLikelyJunk: showLikelyJunk,
            kindFilter: kindFilter,
            sizePreset: sizePreset,
            sizeBasis: sizeBasis,
            extensionFilter: extensionFilter,
            nameFilter: nameFilter,
            maxDepth: maxDepth,
            sort: sort,
            excludes: queryRuntime.removedLines,
            minute: minute
        )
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
        // When only the order (or the minute) changed, keep the last saved rows
        // until the new ones arrive. The loaded rows are only a subset, so they
        // would briefly show the wrong items as smallest or first.
        return staleSavedRows(for: key)
    }

    /// Last saved rows, when the only difference from `key` is sort or minute.
    private func staleSavedRows(for key: QueryKey) -> [EntryRow]? {
        guard queryRuntime.failedKey != key, var last = queryCacheKey else { return nil }
        last.sort = key.sort
        last.minute = key.minute
        guard last == key else { return nil }
        return queryCacheRows
    }

    private func makeStoredQueryRequest() -> StoredQueryRequest {
        let now = UInt64(Self.queryNow().timeIntervalSince1970 * 1_000_000_000)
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
        return StoredQueryRequest(
            dbPath: Self.storeURL.path,
            root: scanRoot,
            extensionFilter: extensionFilter,
            nameFilter: nameFilter,
            excludeHex: queryRuntime.removedLines.joined(separator: "\n"),
            snapshotId: snapshotId,
            sizeFloor: sizePreset == .all ? 0 : sizePreset.floor,
            createdCutoff: createdCutoff,
            modifiedCutoff: modifiedCutoff,
            kindValue: kindValue,
            sort: sort,
            showMetadata: showMetadataJunk ? 1 : 0,
            showLikelyJunk: showLikelyJunk ? 1 : 0,
            sizeBasis: sizeBasis == .logical ? 1 : 0,
            maxDepth: Int32(maxDepth),
            limit: UInt32(Self.rowCap)
        )
    }

    private func scheduleStoredQueryIfNeeded(key: QueryKey) {
        let runtime = queryRuntime
        if runtime.failedKey == key { return }
        if runtime.runningKey == key || runtime.pendingKey == key || runtime.attemptKey == key {
            return
        }
        runtime.attemptKey = key
        let work = DispatchWorkItem { [weak self] in
            guard let self, self.queryRuntime.attemptKey == key else { return }
            self.queryRuntime.attemptKey = nil
            self.queryRuntime.work = nil
            self.startStoredQueryIfPossible(key: key)
        }
        runtime.work?.cancel()
        runtime.work = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.05, execute: work)
    }

    /// At most one full saved-snapshot query runs at a time; rapid filter
    /// changes replace a single pending key instead of piling up on the queue.
    private func startStoredQueryIfPossible(key: QueryKey) {
        let runtime = queryRuntime
        guard hasStoredFilterQuery else { return }
        if key != activeQueryKey {
            scheduleStoredQueryIfNeeded(key: activeQueryKey)
            return
        }
        if runtime.runningKey != nil {
            runtime.pendingKey = key
            return
        }
        runtime.pendingKey = nil
        runtime.runningKey = key
        let request = makeStoredQueryRequest()
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let result = Self.runStoredQuery(request)
            DispatchQueue.main.async {
                self?.finishStoredQuery(key: key, result: result)
            }
        }
    }

    func finishStoredQuery(key: QueryKey, result: (rows: [EntryRow], total: Int)?) {
        guard hasStoredFilterQuery else { return }
        let runtime = queryRuntime
        if runtime.runningKey == key {
            runtime.runningKey = nil
        } else if runtime.runningKey != nil {
            return // superseded by a newer scan/session
        }
        let active = activeQueryKey
        if active == key {
            if let result {
                queryCacheKey = key
                queryCacheRows = result.rows
                queryCacheTotal = result.total
                runtime.failedKey = nil
            } else {
                queryCacheKey = nil
                queryCacheRows = nil
                runtime.failedKey = key
            }
            queryRevision += 1
            runtime.pendingKey = nil
            return
        }
        // Drop the stale result, then run the latest stable key immediately.
        guard queryCacheKey != active else {
            runtime.pendingKey = nil
            return
        }
        if let pending = runtime.pendingKey {
            runtime.pendingKey = nil
            if pending == active, runtime.failedKey != pending {
                startStoredQueryIfPossible(key: pending)
                return
            }
        }
        scheduleStoredQueryIfNeeded(key: active)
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
        opts.sort_order = request.sort.column.rawValue
        opts.max_depth = request.maxDepth
        opts.limit = request.limit
        opts.sort_ascending = request.sort.order == .forward ? 1 : 0
        return opts
    }
}
