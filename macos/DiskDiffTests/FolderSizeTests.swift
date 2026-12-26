@testable import DiskDiff
import DiskScan
import SQLite3
import XCTest

final class FolderSizeTests: XCTestCase {
    private var dir = URL(fileURLWithPath: "/")
    private var storeDir = URL(fileURLWithPath: "/")

    override func setUpWithError() throws {
        // Inside the repo's gitignored tmp/: the system temp dir may itself be
        // classified as junk.
        let repo = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let base = repo.appendingPathComponent("tmp/uitests/folders-\(UUID().uuidString)")
        dir = base.appendingPathComponent("tree")
        storeDir = base.appendingPathComponent("store")
        for url in [dir, storeDir] {
            try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        }
        ScanModel.storeOverride = storeDir.appendingPathComponent("index.db")
    }

    override func tearDown() {
        ScanModel.storeOverride = nil
        try? FileManager.default.removeItem(at: dir.deletingLastPathComponent())
        super.tearDown()
    }

    private func row(
        _ path: String, bytes: UInt64, kind: UInt8 = 0, size: FolderSize = .unknown
    ) -> EntryRow {
        EntryRow(
            pathBytes: Array(path.utf8), kind: kind, ondisk: bytes, logical: bytes,
            birth: 1, mtime: 1, root: "/a", folderSize: size
        )
    }

    private func write(_ path: String, bytes: Int) throws {
        let url = dir.appendingPathComponent(path)
        try FileManager.default.createDirectory(
            at: url.deletingLastPathComponent(), withIntermediateDirectories: true
        )
        try Data(repeating: 1, count: bytes).write(to: url)
    }

    private func scan() -> ScanModel {
        let model = ScanModel()
        model.createdWindow = .all
        model.sizeBasis = .logical
        model.sort = RowSort(.logical)
        let done = expectation(description: "scan")
        model.start(root: dir.path) { done.fulfill() }
        wait(for: [done], timeout: 30)
        return model
    }

    private func waitUntil(_ condition: @escaping () -> Bool) {
        let met = XCTNSPredicateExpectation(
            predicate: NSPredicate { _, _ in condition() }, object: nil
        )
        XCTAssertEqual(XCTWaiter.wait(for: [met], timeout: 10), .completed)
    }

    private func find(_ path: String, in rows: [EntryRow]) -> EntryRow? {
        let full = dir.appendingPathComponent(path).path
        return rows.first { $0.path == full }
    }

    func testFolderSizeText() {
        let size = ByteFormat.string(2048)
        XCTAssertEqual(row("/a/f", bytes: 2048).sizeText(.ondisk), size)
        XCTAssertEqual(row("/a/f", bytes: 0).sizeText(.ondisk), ByteFormat.string(0))
        let pending = row("/a/d", bytes: 0, kind: 1)
        XCTAssertEqual(pending.sizeText(.logical), "—")
        XCTAssertEqual(pending.sizeAccessibilityText(.ondisk), "Folder size not computed yet")
        XCTAssertEqual(row("/a/d", bytes: 2048, kind: 1, size: .total).sizeText(.ondisk), size)
        let partial = row("/a/d", bytes: 2048, kind: 1, size: .atLeast)
        XCTAssertEqual(partial.sizeText(.ondisk), "≥ \(size)")
        XCTAssertEqual(partial.sizeAccessibilityText(.ondisk), "At least \(size)")
        XCTAssertNotEqual(partial.sizeHelp, pending.sizeHelp)
    }

    func testConfirmationStatesMeasuredTotals() {
        let model = ScanModel()
        let items = [row("/a/d", bytes: 0, kind: 1)]
        var size = DiskMeasure(logical: 4000, ondisk: 8192, added_ondisk: 8192, partial: 0, shared: 0)
        let exact = model.confirmation(for: items, protected: 0, size: size).sizeSummary
        XCTAssertEqual(
            exact, "On disk: \(ByteFormat.string(8192)) · Logical: \(ByteFormat.string(4000))"
        )
        size.partial = 1
        let partial = model.confirmation(for: items, protected: 0, size: size).sizeSummary
        XCTAssertTrue(partial.contains("at least"))
    }

    func testSavedResultsFollowTheSortDirection() throws {
        try write("Beta/f", bytes: 300_000)
        try write("alpha/f", bytes: 100_000)
        try write("Gamma/f", bytes: 200_000)
        let model = scan()
        model.kindFilter = .folders
        func settle() {
            waitUntil {
                _ = model.filtered
                return model.queryCacheKey == model.activeQueryKey
            }
        }
        settle()
        XCTAssertEqual(model.filtered.map(\.name), ["Beta", "Gamma", "alpha"])

        // Until the new order arrives, the saved rows stay in place.
        model.rows = []
        model.recentRows = []
        model.sort = RowSort(.logical, order: .forward)
        XCTAssertEqual(model.filtered.map(\.name), ["Beta", "Gamma", "alpha"])
        XCTAssertTrue(model.savedResultsUpdating)
        settle()
        XCTAssertEqual(model.filtered.map(\.name), ["alpha", "Gamma", "Beta"])
        XCTAssertFalse(model.savedResultsUpdating)
        model.sort = RowSort(.name)
        settle()
        XCTAssertEqual(model.filtered.map(\.name), ["alpha", "Beta", "Gamma"])

        // A changed filter must not reuse them.
        model.nameFilter = "a"
        XCTAssertTrue(model.filtered.isEmpty)
    }

    func testNestedRemovalsAreNotSubtractedTwice() {
        let child = row("/a/b/c", bytes: 30)
        let parent = row("/a/b", bytes: 100, kind: 1, size: .total)
        let exact = DiskMeasure(logical: 1, ondisk: 1, added_ondisk: 1, partial: 0, shared: 0)
        let removals = ScanModel.removals(
            [child, parent], measured: [child.id: exact, parent.id: exact]
        )
        XCTAssertEqual(removals.map(\.ondisk), [30, 70])
        XCTAssertFalse(removals[0].shared)
        XCTAssertTrue(ScanModel.removals([child], measured: [:])[0].shared)

        // The list is usually size-sorted, so the ancestor arrives first.
        let parentFirst = ScanModel.removals(
            [parent, child], measured: [child.id: exact, parent.id: exact]
        )
        XCTAssertEqual(parentFirst.map(\.ondisk), [70, 30])

        let model = ScanModel()
        let grand = row("/a", bytes: 150, kind: 1, size: .total)
        model.rows = [grand, parent, child]
        model.recentRows = model.rows
        model.removeMoved([parent, child], measured: [child.id: exact, parent.id: exact])
        XCTAssertEqual(model.rows.map(\.ondisk), [50])
    }

    func testUnknownFolderRemovalDropsMovedDescendants() {
        // Folder totals never arrived, so the parent falls back to its
        // measurement. That measurement still includes the moved child.
        let child = row("/a/b/c", bytes: 30)
        let parent = row("/a/b", bytes: 0, kind: 1)
        let childSize = DiskMeasure(
            logical: 30, ondisk: 30, added_ondisk: 30, partial: 0, shared: 0
        )
        let parentSize = DiskMeasure(
            logical: 100, ondisk: 100, added_ondisk: 100, partial: 0, shared: 0
        )
        let measured = [child.id: childSize, parent.id: parentSize]
        let removals = ScanModel.removals([parent, child], measured: measured)
        XCTAssertEqual(removals.map(\.ondisk), [70, 30])

        let model = ScanModel()
        let grand = row("/a", bytes: 150, kind: 1, size: .total)
        model.rows = [grand, parent, child]
        model.recentRows = model.rows
        model.removeMoved([parent, child], measured: measured)
        XCTAssertEqual(model.rows.map(\.ondisk), [50])
    }

    func testScannedFoldersSortFilterAndShrinkAfterTrash() throws {
        try write("outer/inner/big.bin", bytes: 300_000)
        try write("outer/note.txt", bytes: 1000)
        try write("small/tiny.txt", bytes: 10)
        let model = scan()
        XCTAssertTrue(model.complete, model.status)
        XCTAssertEqual(find("outer", in: model.rows)?.logical, 301_000)
        XCTAssertEqual(find("outer", in: model.recentRows)?.folderSize, .total)

        model.kindFilter = .folders
        waitUntil { model.usesSavedQueryResults }
        XCTAssertEqual(model.displayRows.map(\.name), ["outer", "inner", "small"])
        XCTAssertEqual(model.displayRows.first?.logical, 301_000)

        let inner = try XCTUnwrap(find("outer/inner", in: model.displayRows))
        model.confirmTrash = { _ in true }
        model.trash(selection: [inner.id])
        waitUntil { !model.isTrashing && model.trashMessage != nil }
        XCTAssertEqual(model.trashMessage, "Moved 1 item(s) to the Trash (audited).")
        XCTAssertEqual(find("outer", in: model.rows)?.logical, 1000)
        XCTAssertNil(find("outer/inner/big.bin", in: model.rows))
        waitUntil { model.usesSavedQueryResults }
        XCTAssertEqual(model.displayRows.map(\.name), ["outer", "small"])
        XCTAssertEqual(model.displayRows.first?.logical, 1000)
    }

    func testPartialScanLabelsOnlyAffectedFolders() throws {
        try write("open/f.bin", bytes: 5000)
        try write("mixed/g.bin", bytes: 6000)
        let locked = dir.appendingPathComponent("mixed/locked")
        try FileManager.default.createDirectory(at: locked, withIntermediateDirectories: true)
        try FileManager.default.setAttributes([.posixPermissions: 0], ofItemAtPath: locked.path)
        defer {
            try? FileManager.default.setAttributes(
                [.posixPermissions: 0o755], ofItemAtPath: locked.path
            )
        }
        let model = scan()
        XCTAssertFalse(model.complete)
        XCTAssertEqual(find("open", in: model.displayRows)?.folderSize, .total)
        let mixed = try XCTUnwrap(find("mixed", in: model.displayRows))
        XCTAssertEqual(mixed.logical, 6000)
        XCTAssertEqual(mixed.folderSize, .atLeast)
    }

    func testTrashAuditRecordsFolderBytes() throws {
        try write("folder/data.bin", bytes: 200_000)
        let folder = row(dir.appendingPathComponent("folder").path, bytes: 0, kind: 1)
        let model = ScanModel()
        model.scanRoot = dir.path
        model.rows = [folder]
        model.confirmTrash = { _ in true }
        model.trash(selection: [folder.id])
        waitUntil { !model.isTrashing && model.trashMessage != nil }
        XCTAssertTrue(model.rows.isEmpty)

        XCTAssertGreaterThanOrEqual(try auditedBytes(folder.path), 200_000)
    }

    private func auditedBytes(_ path: String) throws -> Int64 {
        var database: OpaquePointer?
        XCTAssertEqual(sqlite3_open(ScanModel.storeURL.path, &database), SQLITE_OK)
        defer { sqlite3_close(database) }
        var statement: OpaquePointer?
        let sql = "select bytes from trash_log where path = '\(path)'"
        XCTAssertEqual(sqlite3_prepare_v2(database, sql, -1, &statement, nil), SQLITE_OK)
        defer { sqlite3_finalize(statement) }
        XCTAssertEqual(sqlite3_step(statement), SQLITE_ROW)
        return sqlite3_column_int64(statement, 0)
    }

    func testAuditCountsNestedSelectionOnce() throws {
        try write("folder/data.bin", bytes: 200_000)
        try write("folder/rest.bin", bytes: 100_000)
        let model = scan()
        let folder = try XCTUnwrap(find("folder", in: model.rows))
        let file = try XCTUnwrap(find("folder/data.bin", in: model.rows))
        let measured = try XCTUnwrap(ScanModel.measure([file, folder]))
        let store = try XCTUnwrap(ScanModel.openStore())
        defer { diskscan_store_close(store) }
        let outcome = ScanModel.moveAll([file, folder], measured: measured.items, store: store)
        XCTAssertEqual(outcome.movedRows.count, 2, "\(outcome.failures)")
        let audited = try [file, folder].map { try auditedBytes($0.path) }
        XCTAssertGreaterThanOrEqual(audited[0], 200_000)
        XCTAssertEqual(audited[0] + audited[1], Int64(measured.total.ondisk))
    }

    func testReplacedHardlinkStillLeavesLowerBound() throws {
        try write("dir/one.bin", bytes: 100_000)
        try write("dir/own.bin", bytes: 50000)
        let link = dir.appendingPathComponent("dir/two.bin")
        try FileManager.default.linkItem(
            at: dir.appendingPathComponent("dir/one.bin"), to: link
        )
        let model = scan()
        XCTAssertEqual(find("dir", in: model.rows)?.logical, 150_000)
        XCTAssertEqual(find("dir", in: model.rows)?.shared, true)
        try FileManager.default.removeItem(at: link)
        try write("dir/two.bin", bytes: 100_000)

        let item = try XCTUnwrap(find("dir/two.bin", in: model.rows))
        let measured = try XCTUnwrap(ScanModel.measure([item])).items
        XCTAssertEqual(measured[item.id]?.shared, 0)
        model.removeMoved([item], measured: measured)
        XCTAssertEqual(find("dir", in: model.rows)?.folderSize, .atLeast)
        waitUntil { model.usesSavedQueryResults }
        XCTAssertEqual(find("dir", in: model.displayRows)?.folderSize, .atLeast)
    }
}

/// Folder-cap notes. Kept apart from `FolderSizeTests` so that class stays
/// under the SwiftLint type-length limit.
final class FolderCapTests: XCTestCase {
    private func row(
        _ path: String, bytes: UInt64, kind: UInt8 = 0, size: FolderSize = .unknown,
        birth: UInt64 = 1
    ) -> EntryRow {
        EntryRow(
            pathBytes: Array(path.utf8), kind: kind, ondisk: bytes, logical: bytes,
            birth: birth, mtime: birth, root: "/a", folderSize: size
        )
    }

    func testFoldersDoNotPushFilesOutOfTheCappedLists() {
        let model = ScanModel()
        let files = [row("/a/x/f1", bytes: 10), row("/a/x/f2", bytes: 9)]
        model.rows = files + [row("/a/x", bytes: 0, kind: 1)]
        model.recentRows = files
        // Newest and largest are the same two folders, so two folders stay out.
        let folders = (1 ... 4).map {
            row(
                "/a/d\($0)", bytes: UInt64(100 * $0), kind: 1, size: .total,
                birth: UInt64($0)
            )
        }
        model.applyFolderTotals(folders, visible: 4, cap: 2)
        XCTAssertEqual(model.rows.map(\.name), ["f1", "f2", "d4", "d3"])
        XCTAssertEqual(model.recentRows.filter { !$0.isDir }, files)
        XCTAssertEqual(model.recentRows.count, 4)
        model.rows.removeAll()
        model.recentRows.removeAll()
        XCTAssertTrue(model.loadedRowsAreCapped, "moving items to Trash does not load the rest")
    }

    func testExactFolderCapIsNotMarkedTrimmed() {
        let folders = (1 ... 2).map {
            row("/a/d\($0)", bytes: UInt64(100 * $0), kind: 1, size: .total)
        }
        let whole = ScanModel()
        whole.applyFolderTotals(folders, visible: 2, cap: 2)
        XCTAssertFalse(whole.loadedRowsAreCapped)

        // Largest and newest collapsed to the same two folders, and a third
        // folder was left out. The returned count alone cannot see that.
        let collapsed = ScanModel()
        collapsed.applyFolderTotals(folders, visible: 3, cap: 2)
        XCTAssertTrue(collapsed.loadedRowsAreCapped)
    }

    func testFolderUnionThatKeepsEveryFolderIsNotMarkedTrimmed() {
        // Cap 2 keeps the two largest and the two newest. Together those are
        // every visible folder, even though the scan listed more than the cap.
        let folders = [
            row("/a/small", bytes: 10, kind: 1, size: .total, birth: 3),
            row("/a/mid", bytes: 50, kind: 1, size: .total, birth: 2),
            row("/a/big", bytes: 100, kind: 1, size: .total, birth: 1)
        ]
        let model = ScanModel()
        model.queryRuntime.rowsTrimmed = true
        model.applyFolderTotals(folders, visible: 3, cap: 2)
        XCTAssertEqual(Set(model.mergedRows.map(\.name)), ["small", "mid", "big"])
        XCTAssertFalse(model.loadedRowsAreCapped)

        model.queryRuntime.filesTrimmed = true
        model.applyFolderTotals(folders, visible: 3, cap: 2)
        XCTAssertTrue(model.loadedRowsAreCapped, "a dropped file is still missing")
    }
}

/// Nested Trash removals whose folder size was never scanned.
final class FolderRemovalTests: XCTestCase {
    private func row(
        _ path: String, bytes: UInt64, kind: UInt8 = 0, size: FolderSize = .unknown
    ) -> EntryRow {
        EntryRow(
            pathBytes: Array(path.utf8), kind: kind, ondisk: bytes, logical: bytes,
            birth: 1, mtime: 1, root: "/a", folderSize: size
        )
    }

    func testUnknownFolderRemovalDeductsTheMeasuredDescendant() {
        // The child grew after the scan. The parent has no scanned size, so
        // its removal starts from the current measurement and must drop the
        // child's current size, not the 30 bytes the scan recorded.
        let child = row("/a/b/c", bytes: 30)
        let parent = row("/a/b", bytes: 0, kind: 1)
        let measured = [
            child.id: DiskMeasure(
                logical: 60, ondisk: 60, added_ondisk: 60, partial: 0, shared: 0
            ),
            parent.id: DiskMeasure(
                logical: 130, ondisk: 130, added_ondisk: 130, partial: 0, shared: 0
            )
        ]
        let removals = ScanModel.removals([parent, child], measured: measured)
        XCTAssertEqual(removals.map(\.ondisk), [70, 30])

        let model = ScanModel()
        let grand = row("/a", bytes: 150, kind: 1, size: .total)
        model.rows = [grand, parent, child]
        model.recentRows = model.rows
        model.removeMoved([parent, child], measured: measured)
        XCTAssertEqual(model.rows.map(\.ondisk), [50])
    }
}
