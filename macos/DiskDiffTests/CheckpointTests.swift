@testable import DiskDiff
import DiskScan
import SQLite3
import XCTest

/// App restore, resume, and discard of an incomplete checkpoint.
final class CheckpointTests: XCTestCase {
    private var tree = URL(fileURLWithPath: "/")
    private var storeDir = URL(fileURLWithPath: "/")
    private var holdFile = URL(fileURLWithPath: "/")

    override func setUpWithError() throws {
        let repo = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let base = repo.appendingPathComponent("tmp/uitests/checkpoint-\(UUID().uuidString)")
        tree = base.appendingPathComponent("tree")
        storeDir = base.appendingPathComponent("store")
        holdFile = base.appendingPathComponent("hold")
        for url in [tree, storeDir] {
            try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        }
        try Data("kept".utf8).write(to: tree.appendingPathComponent("kept.bin"))
        try writeSparse("large.bin", megabytes: 11)
        let held = tree.appendingPathComponent("hold")
        try FileManager.default.createDirectory(at: held, withIntermediateDirectories: true)
        try Data("held".utf8).write(to: held.appendingPathComponent("held.bin"))
        try Data("1".utf8).write(to: holdFile)
        ScanModel.storeOverride = storeDir.appendingPathComponent("index.db")
    }

    override func tearDown() {
        unsetenv("DISKSCAN_LIST_GATE")
        unsetenv("DISKSCAN_LIST_HOLD")
        ScanModel.storeOverride = nil
        try? FileManager.default.removeItem(at: tree.deletingLastPathComponent())
        super.tearDown()
    }

    func testLaunchRestoreUsesCheckpointRootAndKeepsSavedQueryOff() throws {
        let cancelled = try cancelHeldScan()
        XCTAssertEqual(cancelled.status, "cancelled")
        XCTAssertTrue(cancelled.canResume)
        XCTAssertEqual(cancelled.persisted, 0)
        XCTAssertEqual(cancelled.snapshotId, 0)
        XCTAssertFalse(cancelled.rows.contains { $0.name == "held.bin" })

        let restored = ScanModel()
        let done = expectation(description: "restored")
        restored.restoreLatestCheckpoint { done.fulfill() }
        wait(for: [done], timeout: 10)

        XCTAssertEqual(restored.scanRoot, tree.path)
        XCTAssertNotEqual(restored.scanRoot, NSHomeDirectory())
        XCTAssertEqual(restored.status, "incomplete")
        XCTAssertTrue(restored.canResume)
        XCTAssertEqual(restored.persisted, 0)
        XCTAssertEqual(restored.snapshotId, 0)
        XCTAssertFalse(restored.hasStoredFilterQuery)
        XCTAssertNil(restored.queryFilteredRows())
        XCTAssertTrue(restored.rows.contains { $0.name == "large.bin" })
        // The store only rolls up files under 10 MiB, so they are not listed.
        XCTAssertFalse(restored.rows.contains { $0.name == "kept.bin" })
        let folder = try XCTUnwrap(restored.rows.first { $0.name == "hold" && $0.isDir })
        XCTAssertNotEqual(folder.folderSize, .unknown)
        XCTAssertFalse(restored.complete)
        XCTAssertTrue(restored.fileCountUnknown)
    }

    func testResumeSealsTheRestoredCheckpoint() throws {
        _ = try cancelHeldScan()
        let model = ScanModel()
        let restored = expectation(description: "restored")
        model.restoreLatestCheckpoint { restored.fulfill() }
        wait(for: [restored], timeout: 10)
        XCTAssertTrue(model.canResume)

        let finished = expectation(description: "resumed")
        model.resume { finished.fulfill() }
        wait(for: [finished], timeout: 20)

        XCTAssertEqual(model.status, "complete")
        XCTAssertTrue(model.complete)
        XCTAssertFalse(model.fileCountUnknown)
        XCTAssertEqual(model.persisted, 1)
        XCTAssertGreaterThan(model.snapshotId, 0)
        XCTAssertFalse(model.canResume)
        XCTAssertTrue(model.rows.contains { $0.name == "held.bin" })
        XCTAssertTrue(model.rows.contains { $0.name == "kept.bin" })
    }

    func testNewScanDiscardsTheFinishedCheckpoint() throws {
        _ = try cancelHeldScan()
        let model = ScanModel()
        let restored = expectation(description: "restored")
        model.restoreLatestCheckpoint { restored.fulfill() }
        wait(for: [restored], timeout: 10)

        let finished = expectation(description: "new scan")
        model.start(root: tree.path) { finished.fulfill() }
        wait(for: [finished], timeout: 20)

        XCTAssertEqual(model.status, "complete")
        XCTAssertEqual(model.persisted, 1)
        XCTAssertNil(ScanModel.lookupCheckpoint(store: ScanModel.storeURL.path, root: tree.path))
    }

    func testBlockedCheckpointRefusesScanAndResumeUntilDiscard() throws {
        let cancelled = try cancelHeldScan()
        try markOwnerUnknown(runId: cancelled.checkpointRunId)

        let model = ScanModel()
        let restored = expectation(description: "restored")
        model.restoreLatestCheckpoint { restored.fulfill() }
        wait(for: [restored], timeout: 10)

        XCTAssertTrue(model.checkpointBlocked)
        XCTAssertFalse(model.canResume)
        XCTAssertEqual(model.status, "checkpoint blocked")

        let blocked = expectation(description: "blocked start")
        model.start(root: tree.path) { blocked.fulfill() }
        wait(for: [blocked], timeout: 5)
        XCTAssertFalse(model.running)
        XCTAssertTrue(model.status.hasPrefix("Scan blocked"))

        model.confirmDiscard = { _ in false }
        model.discardBlockedCheckpoint()
        XCTAssertTrue(model.checkpointBlocked)
        XCTAssertNotNil(ScanModel.lookupCheckpoint(store: ScanModel.storeURL.path, root: tree.path))

        model.confirmDiscard = { _ in true }
        model.discardBlockedCheckpoint()
        XCTAssertFalse(model.checkpointBlocked)
        XCTAssertEqual(model.status, "idle")
        XCTAssertNil(ScanModel.lookupCheckpoint(store: ScanModel.storeURL.path, root: tree.path))
    }

    func testBlockedCheckpointDoesNotBlockAnotherFolder() throws {
        let cancelled = try cancelHeldScan()
        try markOwnerUnknown(runId: cancelled.checkpointRunId)
        let model = ScanModel()
        let restored = expectation(description: "restored")
        model.restoreLatestCheckpoint { restored.fulfill() }
        wait(for: [restored], timeout: 10)
        XCTAssertTrue(model.checkpointBlocked)

        let other = tree.deletingLastPathComponent().appendingPathComponent("other")
        try FileManager.default.createDirectory(at: other, withIntermediateDirectories: true)
        let finished = expectation(description: "other scan")
        model.start(root: other.path) { finished.fulfill() }
        wait(for: [finished], timeout: 20)

        XCTAssertEqual(model.status, "complete")
        XCTAssertFalse(model.checkpointBlocked)
    }

    func testLateRestoreDoesNotReplaceAStartedScan() throws {
        _ = try cancelHeldScan()
        let other = tree.deletingLastPathComponent().appendingPathComponent("other")
        try FileManager.default.createDirectory(at: other, withIntermediateDirectories: true)
        let model = ScanModel()
        let restored = expectation(description: "restore returned")
        let finished = expectation(description: "scan")
        model.restoreLatestCheckpoint { restored.fulfill() }
        model.start(root: other.path) { finished.fulfill() }
        wait(for: [restored, finished], timeout: 20)

        XCTAssertEqual(model.scanRoot, other.path)
        XCTAssertEqual(model.status, "complete")
    }

    func testResumeReplacesAChangedRestoredRow() throws {
        _ = try cancelHeldScan()
        let model = ScanModel()
        let restored = expectation(description: "restored")
        model.showCheckpoint(for: tree.path) { restored.fulfill() }
        wait(for: [restored], timeout: 10)
        XCTAssertTrue(model.rows.contains { $0.name == "large.bin" })
        try writeSparse("large.bin", megabytes: 12)

        let finished = expectation(description: "resumed")
        model.resume { finished.fulfill() }
        wait(for: [finished], timeout: 20)

        let after = model.rows.filter { $0.name == "large.bin" }
        XCTAssertEqual(after.count, 1)
        XCTAssertEqual(after.first?.logical, 12 << 20)
    }

    func testCancelledResumeDropsRowsItNoLongerSaves() throws {
        try writeSparse("gone.bin", megabytes: 13)
        _ = try cancelHeldScan()
        let model = ScanModel()
        let restored = expectation(description: "restored")
        model.showCheckpoint(for: tree.path) { restored.fulfill() }
        wait(for: [restored], timeout: 10)
        XCTAssertTrue(model.rows.contains { $0.name == "gone.bin" })
        try FileManager.default.removeItem(at: tree.appendingPathComponent("gone.bin"))

        armHold()
        let finished = expectation(description: "cancelled resume")
        model.resume { finished.fulfill() }
        // The resume first drops the unfinished rows, then saves what it lists.
        waitUntil(timeout: 15) {
            self.storedFileCount(named: "gone.bin") == 0 && self.storedFileCount(named: "large.bin") == 1
        }
        model.cancel()
        wait(for: [finished], timeout: 15)

        XCTAssertEqual(model.status, "cancelled")
        XCTAssertFalse(model.rows.contains { $0.name == "gone.bin" })
        XCTAssertFalse(model.recentRows.contains { $0.name == "gone.bin" })
        XCTAssertTrue(model.rows.contains { $0.name == "large.bin" })
    }

    func testHostedTestsNeverUseTheRealStore() {
        ScanModel.storeOverride = nil
        XCTAssertFalse(ScanModel.storeURL.path.contains("Application Support"))
    }

    func testRootSpellingAndStartFailures() {
        XCTAssertEqual(ScanModel.withoutTrailingSlash("/a/b//"), "/a/b")
        XCTAssertEqual(ScanModel.withoutTrailingSlash("/"), "/")
        XCTAssertTrue(ScanModel.startFailure(-4).contains("owner identity"))
        XCTAssertTrue(ScanModel.startFailure(-5).contains("another scan"))
        XCTAssertEqual(ScanModel.startFailure(-1), "start failed rc=-1")
        XCTAssertTrue(ScanModel.resumeFailure(-4).contains("owner identity"))
        XCTAssertTrue(ScanModel.resumeFailure(-5).contains("another scan"))
        XCTAssertTrue(ScanModel.resumeFailure(-3).contains("could not be read"))
        XCTAssertEqual(ScanModel.resumeFailure(-1), "Resume did not start: rc=-1")
    }

    func testDiscardIsRefusedWhileTheOwnerIsAlive() {
        armHold()
        let model = ScanModel()
        model.start(root: tree.path)
        waitUntil(timeout: 8) {
            model.running
                && ScanModel.lookupCheckpoint(store: ScanModel.storeURL.path, root: self.tree.path) != nil
        }

        let observer = ScanModel()
        let restored = expectation(description: "blocked restore")
        observer.restoreLatestCheckpoint { restored.fulfill() }
        wait(for: [restored], timeout: 10)
        XCTAssertTrue(observer.checkpointBlocked)
        XCTAssertFalse(observer.canResume)

        observer.confirmDiscard = { _ in true }
        observer.discardBlockedCheckpoint()
        XCTAssertEqual(observer.status, "Discard refused: the checkpoint owner is still running")
        XCTAssertNotNil(ScanModel.lookupCheckpoint(store: ScanModel.storeURL.path, root: tree.path))

        model.cancel()
        waitUntil(timeout: 10) { !model.running }
        XCTAssertEqual(model.status, "cancelled")
    }
}

extension CheckpointTests {
    func testRefusedResumeStillRemovesUnsavedRows() throws {
        try writeSparse("gone.bin", megabytes: 13)
        _ = try cancelHeldScan()
        let model = ScanModel()
        let restored = expectation(description: "restored")
        model.showCheckpoint(for: tree.path) { restored.fulfill() }
        wait(for: [restored], timeout: 10)
        let gone = try XCTUnwrap(model.rows.first { $0.name == "gone.bin" })

        // A cleanup that was dropped: the row is on screen but no longer saved.
        try run("delete from entries where raw_path like cast('%/gone.bin' as blob)")
        model.pendingUnsaved = [gone.id]
        model.checkpointFloor = 1
        let refused = expectation(description: "refused resume")
        model.resume { refused.fulfill() }
        wait(for: [refused], timeout: 10)

        XCTAssertTrue(model.status.hasPrefix("Resume refused"), model.status)
        waitUntil(timeout: 5) { !model.rows.contains { $0.name == "gone.bin" } }
        XCTAssertFalse(model.recentRows.contains { $0.name == "gone.bin" })
        XCTAssertTrue(model.rows.contains { $0.name == "large.bin" })
    }

    func testAnEarlierLoadDoesNotOverwriteARefusedResume() throws {
        _ = try cancelHeldScan()
        let model = ScanModel()
        let restored = expectation(description: "restored")
        model.showCheckpoint(for: tree.path) { restored.fulfill() }
        wait(for: [restored], timeout: 10)
        model.checkpointFloor = 1
        let reloaded = expectation(description: "reloaded")
        let refused = expectation(description: "refused resume")
        model.showCheckpoint(for: tree.path) { reloaded.fulfill() }
        model.resume { refused.fulfill() }
        wait(for: [reloaded, refused], timeout: 10)

        XCTAssertTrue(model.status.hasPrefix("Resume refused"), model.status)
    }

    func testCheckingAgainUnblocksWhenTheCheckpointIsGone() throws {
        let cancelled = try cancelHeldScan()
        try markOwnerUnknown(runId: cancelled.checkpointRunId)
        let model = ScanModel()
        let restored = expectation(description: "restored")
        model.restoreLatestCheckpoint { restored.fulfill() }
        wait(for: [restored], timeout: 10)
        XCTAssertTrue(model.checkpointBlocked)

        // Someone else discards it while this window still shows it as blocked.
        try run("delete from checkpoint_meta where run_id = \(cancelled.checkpointRunId)")
        let checked = expectation(description: "checked again")
        model.showCheckpoint(for: model.scanRoot) { checked.fulfill() }
        wait(for: [checked], timeout: 10)
        XCTAssertFalse(model.checkpointBlocked)
        XCTAssertEqual(model.status, "incomplete")
    }
}

extension CheckpointTests {
    private func writeSparse(_ name: String, megabytes: UInt64) throws {
        let url = tree.appendingPathComponent(name)
        if !FileManager.default.fileExists(atPath: url.path) {
            try Data().write(to: url)
        }
        let handle = try FileHandle(forWritingTo: url)
        defer { try? handle.close() }
        try handle.truncate(atOffset: megabytes << 20)
    }

    /// Hold the `hold` directory, cancel once a checkpoint exists, then release the gate.
    private func cancelHeldScan() throws -> ScanModel {
        armHold()
        let model = ScanModel()
        let finished = expectation(description: "cancelled scan")
        model.start(root: tree.path) { finished.fulfill() }
        waitUntil(timeout: 8) {
            model.running
                && ScanModel.lookupCheckpoint(store: ScanModel.storeURL.path, root: self.tree.path) != nil
        }
        model.cancel()
        wait(for: [finished], timeout: 15)
        unsetenv("DISKSCAN_LIST_GATE")
        unsetenv("DISKSCAN_LIST_HOLD")
        XCTAssertFalse(model.running)
        return model
    }

    private func armHold() {
        let gate = tree.appendingPathComponent("hold").path
        setenv("DISKSCAN_LIST_GATE", gate, 1)
        setenv("DISKSCAN_LIST_HOLD", holdFile.path, 1)
    }

    private func run(_ sql: String) throws {
        var database: OpaquePointer?
        XCTAssertEqual(sqlite3_open(ScanModel.storeURL.path, &database), SQLITE_OK)
        defer { sqlite3_close(database) }
        XCTAssertEqual(sqlite3_exec(database, sql, nil, nil, nil), SQLITE_OK)
    }

    private func markOwnerUnknown(runId: Int64) throws {
        var database: OpaquePointer?
        XCTAssertEqual(sqlite3_open(ScanModel.storeURL.path, &database), SQLITE_OK)
        defer { sqlite3_close(database) }
        let sql = """
        update scan_runs
        set status = 'running', finished_at = null, owner_pid = null, owner_started = null
        where id = \(runId)
        """
        XCTAssertEqual(sqlite3_exec(database, sql, nil, nil, nil), SQLITE_OK)
    }

    private func waitUntil(timeout: TimeInterval, _ predicate: @escaping () -> Bool) {
        let done = expectation(description: "condition")
        let deadline = Date().addingTimeInterval(timeout)
        func tick() {
            if predicate() || Date() > deadline {
                done.fulfill()
                return
            }
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.05, execute: tick)
        }
        tick()
        wait(for: [done], timeout: timeout + 1)
        XCTAssertTrue(predicate(), "condition not met before timeout")
    }

    private func storedFileCount(named name: String) -> Int32 {
        var database: OpaquePointer?
        defer { sqlite3_close(database) }
        guard sqlite3_open_v2(ScanModel.storeURL.path, &database, SQLITE_OPEN_READONLY, nil) == SQLITE_OK
        else { return -1 }
        var statement: OpaquePointer?
        defer { sqlite3_finalize(statement) }
        let sql = "select count(*) from entries where raw_path like cast('%/\(name)' as blob)"
        guard sqlite3_prepare_v2(database, sql, -1, &statement, nil) == SQLITE_OK,
              sqlite3_step(statement) == SQLITE_ROW else { return -1 }
        return sqlite3_column_int(statement, 0)
    }
}
