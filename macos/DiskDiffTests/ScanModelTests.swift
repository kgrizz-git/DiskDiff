@testable import DiskDiff
import XCTest

final class ScanModelTests: XCTestCase {
    private var storeDir: URL?

    override func setUp() {
        super.setUp()
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("DiskDiffStore-\(UUID().uuidString)")
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        storeDir = dir
        ScanModel.storeOverride = dir.appendingPathComponent("index.db")
    }

    override func tearDown() {
        ScanModel.storeOverride = nil
        ScanModel.queryNow = { Date() }
        if let storeDir { try? FileManager.default.removeItem(at: storeDir) }
        super.tearDown()
    }

    private func tempTree() throws -> URL {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("DiskDiffModelTests-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        try Data(repeating: 1, count: 1024).write(to: dir.appendingPathComponent("f.bin"))
        return dir
    }

    func testScanRunsToCompletion() throws {
        let dir = try tempTree()
        defer { try? FileManager.default.removeItem(at: dir) }
        let model = ScanModel()
        let done = expectation(description: "scan finished")
        model.start(root: dir.path) { done.fulfill() }
        wait(for: [done], timeout: 10)
        XCTAssertFalse(model.running)
        XCTAssertGreaterThan(model.entries, 0)
        XCTAssertGreaterThan(model.ondisk, 0)
    }

    func testCancelBeforeStartIsNoOp() {
        let model = ScanModel()
        model.cancel() // no handle: must not crash
        XCTAssertFalse(model.running)
    }

    func testStartIgnoredWhileTrashing() {
        let model = ScanModel()
        model.isTrashing = true
        model.start(root: NSHomeDirectory())
        XCTAssertFalse(model.running)
        XCTAssertEqual(model.status, "idle")
    }

    func testAllTimeQueryKeyHasNoMinuteSuffix() {
        let model = ScanModel()
        model.createdWindow = .all
        model.modifiedWindow = .all
        let allKey = model.activeQueryKey
        XCTAssertNil(allKey.minute)
        model.createdWindow = .week
        let relativeKey = model.activeQueryKey
        XCTAssertNotNil(relativeKey.minute)
        XCTAssertNotEqual(allKey, relativeKey)
    }

    func testPipeInFiltersYieldsDistinctQueryKeysAndSavedRows() throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("DiskDiffQueryKey-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        // Saved-query rows only include files at or above the 10 MiB persist floor.
        try Data(count: 11 << 20).write(to: dir.appendingPathComponent("a|b.txt"))
        try Data(count: 11 << 20).write(to: dir.appendingPathComponent("plain.txt"))
        defer { try? FileManager.default.removeItem(at: dir) }

        let model = ScanModel()
        model.extensionFilter = "a|b"
        model.nameFilter = "c"
        let collidedLeft = model.activeQueryKey
        model.extensionFilter = "a"
        model.nameFilter = "b|c"
        let collidedRight = model.activeQueryKey
        XCTAssertNotEqual(collidedLeft, collidedRight)

        let done = expectation(description: "scan finished")
        model.start(root: dir.path) { done.fulfill() }
        wait(for: [done], timeout: 20)
        XCTAssertEqual(model.persisted, 1)
        model.createdWindow = .all
        model.modifiedWindow = .all
        model.extensionFilter = ""
        model.nameFilter = "a|b"
        waitForSavedQuery(model)
        XCTAssertEqual(model.filtered.map(\.name), ["a|b.txt"])
        model.nameFilter = "plain"
        waitForSavedQuery(model)
        XCTAssertEqual(model.filtered.map(\.name), ["plain.txt"])
    }

    func testRapidFilterChangesCoalesceToLatest() throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("DiskDiffRapidQuery-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        try Data(count: 11 << 20).write(to: dir.appendingPathComponent("big.bin"))
        defer { try? FileManager.default.removeItem(at: dir) }

        let model = ScanModel()
        let done = expectation(description: "scan finished")
        model.start(root: dir.path) { done.fulfill() }
        wait(for: [done], timeout: 20)
        model.createdWindow = .all
        model.modifiedWindow = .all
        for value in ["missing1", "missing2", "missing3"] {
            model.nameFilter = value
            XCTAssertNil(model.queryFilteredRows())
        }
        model.nameFilter = "big"
        XCTAssertNil(model.queryFilteredRows())
        waitForSavedQuery(model)
        XCTAssertEqual(model.filtered.map(\.name), ["big.bin"])
        XCTAssertNil(model.queryRuntime.attemptKey)
        XCTAssertNil(model.queryRuntime.runningKey)
        XCTAssertNil(model.queryRuntime.pendingKey)
    }

    func testCachedActiveCompletionClearsAbandonedPendingKey() {
        let model = ScanModel()
        model.persisted = 1
        model.snapshotId = 1
        model.scanRoot = "/tmp/diskdiff-query-test"
        model.createdWindow = .all
        model.modifiedWindow = .all
        model.nameFilter = "A"
        let keyA = model.activeQueryKey
        model.nameFilter = "C"
        let keyC = model.activeQueryKey
        model.nameFilter = "B"
        let keyB = model.activeQueryKey
        for pending in [keyC, keyB] {
            model.nameFilter = "B"
            model.queryCacheKey = keyB
            model.queryCacheRows = []
            model.queryCacheTotal = 0
            model.queryRuntime.runningKey = keyA
            model.queryRuntime.pendingKey = pending
            model.queryRuntime.attemptKey = nil
            model.finishStoredQuery(key: keyA, result: nil)
            XCTAssertNil(model.queryRuntime.pendingKey)
            XCTAssertNil(model.queryRuntime.runningKey)
            XCTAssertEqual(model.queryCacheKey, keyB)
        }
        model.nameFilter = "C"
        XCTAssertNil(model.queryFilteredRows())
        XCTAssertEqual(model.queryRuntime.attemptKey, model.activeQueryKey)
        model.queryRuntime.work?.cancel()
        model.queryRuntime.reset()
    }

    func testStaleMinuteQueryReschedulesCurrentKey() throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("DiskDiffStaleQuery-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        try Data(count: 11 << 20).write(to: dir.appendingPathComponent("big.bin"))
        defer { try? FileManager.default.removeItem(at: dir) }

        // Start near the fixture birth time so the week cutoff keeps the file.
        var now = Date()
        ScanModel.queryNow = { now }
        let model = ScanModel()
        let done = expectation(description: "scan finished")
        model.start(root: dir.path) { done.fulfill() }
        wait(for: [done], timeout: 20)
        XCTAssertEqual(model.persisted, 1)
        model.createdWindow = .week
        model.nameFilter = "big"
        XCTAssertNil(model.queryFilteredRows())
        now = now.addingTimeInterval(60)
        waitForSavedQuery(model)
        XCTAssertEqual(model.filtered.map(\.name), ["big.bin"])
        XCTAssertEqual(model.activeQueryKey.minute, Int(now.timeIntervalSince1970 / 60))
    }

    private func waitForSavedQuery(_ model: ScanModel, timeout: TimeInterval = 10) {
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            if model.usesSavedQueryResults { return }
            RunLoop.current.run(until: Date().addingTimeInterval(0.05))
        }
        XCTFail("saved query did not complete")
    }

    func testCompletedScanFiltersUseSavedResults() throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("DiskDiffQuery-\(UUID().uuidString)")
        try FileManager.default.createDirectory(
            at: dir.appendingPathComponent("sub"), withIntermediateDirectories: true
        )
        try Data(count: 11 << 20).write(to: dir.appendingPathComponent("big.bin"))
        defer { try? FileManager.default.removeItem(at: dir) }
        let model = ScanModel()
        let done = expectation(description: "scan finished")
        model.start(root: dir.path) { done.fulfill() }
        wait(for: [done], timeout: 20)
        XCTAssertEqual(model.persisted, 1)
        model.nameFilter = "BIG"
        waitForSavedQuery(model)
        XCTAssertEqual(model.filtered.map(\.name), ["big.bin"])
        XCTAssertEqual(model.filteredTotal, 1)
        model.nameFilter = "missing"
        waitForSavedQuery(model)
        XCTAssertTrue(model.filtered.isEmpty)
        model.nameFilter = ""
        model.kindFilter = .folders
        waitForSavedQuery(model)
        XCTAssertTrue(model.filtered.contains { $0.name == "sub" })
        XCTAssertTrue(model.filtered.allSatisfy(\.isDir))
    }
}

final class ByteFormatTests: XCTestCase {
    func testFormatsAndIsMonotonic() {
        XCTAssertFalse(ByteFormat.string(0).isEmpty)
        XCTAssertNotEqual(ByteFormat.string(1024), ByteFormat.string(0))
        XCTAssertEqual(ByteFormat.string(1 << 20), ByteFormat.string(1 << 20))
        XCTAssertFalse(ByteFormat.string(UInt64.max).isEmpty)
    }
}
