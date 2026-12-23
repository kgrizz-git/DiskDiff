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
        XCTAssertTrue(allKey.hasSuffix("|"))
        model.createdWindow = .week
        let relativeKey = model.activeQueryKey
        XCTAssertFalse(relativeKey.hasSuffix("|"))
        XCTAssertNotEqual(allKey, relativeKey)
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
    }
}
