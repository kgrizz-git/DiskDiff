import AppKit
import SQLite3
import XCTest

/// Drives the real app and scan engine against a disposable tree and database.
final class CheckpointUITests: XCTestCase {
    private var base = URL(fileURLWithPath: "/")
    private var tree = URL(fileURLWithPath: "/")
    private var store = URL(fileURLWithPath: "/")
    private var holdFile = URL(fileURLWithPath: "/")
    private let app = XCUIApplication()

    override func setUpWithError() throws {
        continueAfterFailure = false
        let repo = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        base = repo.appendingPathComponent("tmp/uitests/gui-\(UUID().uuidString)")
        tree = base.appendingPathComponent("tree")
        store = base.appendingPathComponent("index.db")
        holdFile = base.appendingPathComponent("hold")
        let held = tree.appendingPathComponent("held")
        try FileManager.default.createDirectory(at: held, withIntermediateDirectories: true)
        try makeLargeFile(tree.appendingPathComponent("large.bin"))
        try makeLargeFile(held.appendingPathComponent("inside.bin"))
    }

    /// Saved and restored results list only files of 10 MiB or more. A sparse
    /// file reaches that size without using the disk.
    private func makeLargeFile(_ url: URL) throws {
        XCTAssertTrue(FileManager.default.createFile(atPath: url.path, contents: nil))
        let handle = try FileHandle(forWritingTo: url)
        try handle.truncate(atOffset: 11 << 20)
        try handle.close()
    }

    override func tearDown() {
        app.terminate()
        try? FileManager.default.removeItem(at: base)
        super.tearDown()
    }

    func testScanListsTheFilesAndReportsComplete() {
        launch(holding: false)
        choose(tree.path)
        app.buttons["scanButton"].click()

        waitForProvenance(containing: "· complete ·")
        XCTAssertTrue(app.staticTexts["large.bin"].waitForExistence(timeout: 10))
        XCTAssertTrue(app.staticTexts["inside.bin"].waitForExistence(timeout: 10))
        XCTAssertFalse(app.buttons["resumeButton"].exists)
    }

    func testCancelledScanIsRestoredAfterRelaunchAndResumes() {
        cancelHeldScan()

        launch(holding: false)
        waitForProvenance(containing: "· incomplete ·")
        XCTAssertEqual(app.textFields["folderField"].value as? String, tree.path)
        XCTAssertTrue(app.staticTexts["large.bin"].exists)
        XCTAssertFalse(app.staticTexts["inside.bin"].exists)

        app.buttons["resumeButton"].click()
        waitForProvenance(containing: "· complete ·")
        XCTAssertTrue(app.staticTexts["inside.bin"].waitForExistence(timeout: 10))
        XCTAssertFalse(app.buttons["resumeButton"].exists)

        // A sealed scan leaves nothing to restore.
        app.terminate()
        launch(holding: false)
        waitForProvenance(containing: "No scan yet")
        XCTAssertFalse(app.buttons["resumeButton"].exists)
    }

    func testNewScanReplacesTheCancelledCheckpoint() {
        cancelHeldScan()

        launch(holding: false)
        waitForProvenance(containing: "· incomplete ·")
        XCTAssertEqual(app.buttons["scanButton"].label, "New scan")
        app.buttons["scanButton"].click()

        waitForProvenance(containing: "· complete ·")
        XCTAssertFalse(app.buttons["resumeButton"].exists)
    }

    func testBlockedCheckpointCanBeRecheckedOnceItsOwnerIsGone() {
        cancelHeldScan()
        setOwner("null", "null")

        launch(holding: false)
        waitForProvenance(containing: "checkpoint blocked")
        XCTAssertFalse(app.buttons["resumeButton"].exists)
        XCTAssertFalse(app.buttons["scanButton"].isEnabled)

        // No process can have this id, so the owner is now known to be gone.
        setOwner("999999", "1")
        app.buttons["checkAgainButton"].click()
        XCTAssertTrue(app.buttons["resumeButton"].waitForExistence(timeout: 10))
        XCTAssertFalse(app.buttons["discardButton"].exists)
    }

    func testBlockedCheckpointIsDiscardedOnlyAfterConfirmation() {
        cancelHeldScan()
        setOwner("null", "null")
        launch(holding: false)
        waitForProvenance(containing: "checkpoint blocked")

        app.buttons["discardButton"].click()
        app.dialogs.buttons["Cancel"].click()
        XCTAssertTrue(app.buttons["discardButton"].exists)

        app.buttons["discardButton"].click()
        app.dialogs.buttons["Discard"].click()
        waitForProvenance(containing: "No scan yet")
        XCTAssertFalse(app.buttons["discardButton"].exists)
    }

    // MARK: - Helpers

    /// `holding` blocks the listing of `held`, so a scan cannot finish.
    private func launch(holding: Bool) {
        app.launchEnvironment = ["DISKDIFF_STORE": store.path]
        if holding {
            app.launchEnvironment["DISKSCAN_LIST_GATE"] = tree.appendingPathComponent("held").path
            app.launchEnvironment["DISKSCAN_LIST_HOLD"] = holdFile.path
        }
        app.launch()
        XCTAssertTrue(app.textFields["folderField"].waitForExistence(timeout: 20))
        bringControlsOnScreen()
    }

    /// The window can be wider than a CI display, which leaves the scan controls
    /// past its edge. Drag the window left until its right side is visible.
    private func bringControlsOnScreen() {
        guard let screen = NSScreen.screens.first else { return }
        let window = app.windows.firstMatch
        let overflow = window.frame.maxX - screen.frame.width
        print("screen \(screen.frame.size) window \(window.frame)")
        guard overflow > 0 else { return }
        let titleBar = window.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0))
            .withOffset(CGVector(dx: 0, dy: 10))
        titleBar.click(
            forDuration: 0.5,
            thenDragTo: titleBar.withOffset(CGVector(dx: -(overflow + 20), dy: 0))
        )
    }

    private func choose(_ path: String) {
        let field = app.textFields["folderField"]
        field.click()
        field.typeKey("a", modifierFlags: .command)
        field.typeText(path)
    }

    /// Scan, cancel while one folder is still unlisted, and quit.
    private func cancelHeldScan() {
        XCTAssertTrue(FileManager.default.createFile(atPath: holdFile.path, contents: Data()))
        launch(holding: true)
        choose(tree.path)
        app.buttons["scanButton"].click()
        let running = NSPredicate(format: "label == %@", "Cancel")
        expectation(for: running, evaluatedWith: app.buttons["scanButton"])
        waitForExpectations(timeout: 30)
        waitForStoredFile()
        app.buttons["scanButton"].click()
        waitForProvenance(containing: "· cancelled ·")
        XCTAssertTrue(app.buttons["resumeButton"].waitForExistence(timeout: 10))
        app.terminate()
        try? FileManager.default.removeItem(at: holdFile)
    }

    /// Wait for the scan to commit the unheld file, so cancelling keeps it.
    private func waitForStoredFile() {
        let deadline = Date().addingTimeInterval(30)
        while Date() < deadline {
            if storedFileCount() > 0 { return }
            Thread.sleep(forTimeInterval: 0.2)
        }
        XCTFail("the scan stored no checkpoint")
    }

    private func storedFileCount() -> Int32 {
        var database: OpaquePointer?
        defer { sqlite3_close(database) }
        guard sqlite3_open_v2(store.path, &database, SQLITE_OPEN_READONLY, nil) == SQLITE_OK else { return 0 }
        var statement: OpaquePointer?
        defer { sqlite3_finalize(statement) }
        let sql = "select count(*) from entries where size_logical >= \(11 << 20)"
        guard sqlite3_prepare_v2(database, sql, -1, &statement, nil) == SQLITE_OK,
              sqlite3_step(statement) == SQLITE_ROW else { return 0 }
        return sqlite3_column_int(statement, 0)
    }

    private func waitForProvenance(
        containing text: String, file: StaticString = #filePath, line: UInt = #line
    ) {
        let provenance = app.staticTexts["provenance"]
        let match = NSPredicate(format: "value CONTAINS %@ OR label CONTAINS %@", text, text)
        let found = XCTWaiter.wait(
            for: [XCTNSPredicateExpectation(predicate: match, object: provenance)], timeout: 30
        )
        XCTAssertEqual(found, .completed, "no \"\(text)\" in the status line", file: file, line: line)
    }

    /// Rewrite the checkpoint as still running under the given owner.
    private func setOwner(_ pid: String, _ started: String) {
        var database: OpaquePointer?
        XCTAssertEqual(sqlite3_open(store.path, &database), SQLITE_OK)
        defer { sqlite3_close(database) }
        let sql = """
        update scan_runs set status = 'running', finished_at = null,
               owner_pid = \(pid), owner_started = \(started)
        """
        XCTAssertEqual(sqlite3_exec(database, sql, nil, nil, nil), SQLITE_OK)
    }
}
