@testable import DiskDiff
import SwiftUI
import XCTest

final class ViewTests: XCTestCase {
    private var storeDir: URL?

    override func setUp() {
        super.setUp()
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("DiskDiffViewStore-\(UUID().uuidString)")
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        storeDir = dir
        ScanModel.storeOverride = dir.appendingPathComponent("index.db")
    }

    override func tearDown() {
        ScanModel.storeOverride = nil
        if let storeDir { try? FileManager.default.removeItem(at: storeDir) }
        super.tearDown()
    }

    func testContentViewBuildsAndLaysOut() {
        let host = NSHostingView(rootView: ContentView())
        host.frame = NSRect(x: 0, y: 0, width: 1080, height: 700)
        host.layoutSubtreeIfNeeded()
        XCTAssertGreaterThan(host.frame.width, 0)
    }

    func testContentViewRunningState() {
        let model = ScanModel()
        model.running = true
        model.entries = 5
        model.scanRoot = "/r"
        model.hasScanned = true
        let host = NSHostingView(rootView: ContentView(model: model))
        host.frame = NSRect(x: 0, y: 0, width: 1200, height: 800)
        host.layoutSubtreeIfNeeded()
        XCTAssertGreaterThan(host.frame.height, 0)
    }

    func testContentViewWithIssuesAndPartialState() {
        let model = ScanModel()
        model.hasScanned = true
        model.scanRoot = "/r"
        model.unreadable = 2
        model.slowDirs = 1
        model.skippedDirs = 1
        model.issueSamples = ["/a"]
        model.slowSamples = ["/b"]
        model.skippedSamples = ["/c"]
        model.entries = 3
        model.status = "partial"
        let host = NSHostingView(rootView: ContentView(model: model))
        host.frame = NSRect(x: 0, y: 0, width: 1200, height: 800)
        host.layoutSubtreeIfNeeded()
        XCTAssertGreaterThan(host.frame.height, 0)
    }

    func testIncompleteBannerTextForWaitFailureAndStoreError() {
        let wait = ScanModel()
        wait.hasScanned = true
        wait.status = "wait failed rc=-3"
        let waitText = ContentView.incompleteText(for: wait)
        XCTAssertTrue(waitText.contains("final statistics are unavailable"))

        let store = ScanModel()
        store.hasScanned = true
        store.status = "store error: results were not saved"
        store.unreadable = 2
        store.skippedDirs = 1
        let storeText = ContentView.incompleteText(for: store)
        XCTAssertTrue(storeText.contains("results were not saved"))
        XCTAssertTrue(storeText.contains("2 paths were unreadable"))
        XCTAssertTrue(storeText.contains("1 subtree(s) were skipped"))

        let clean = ScanModel()
        clean.hasScanned = true
        clean.status = "store error: results were not saved"
        XCTAssertTrue(ContentView.incompleteText(for: clean).contains("cannot become a baseline"))
    }

    func testIncompleteBannerStaysWhenAnActionIsRefused() {
        let model = ScanModel()
        model.hasScanned = true
        model.status = "Not scanned: Time Machine destination (FR-052)"
        XCTAssertFalse(ContentView.showsIncompleteBanner(for: model))
        model.canResume = true
        XCTAssertTrue(ContentView.showsIncompleteBanner(for: model))
        model.canResume = false
        model.status = "resume refused rc=-2"
        model.checkpointBlocked = true
        XCTAssertTrue(ContentView.showsIncompleteBanner(for: model))
    }

    func testContentViewWithRowsAndPartialState() {
        let model = ScanModel()
        model.createdWindow = .all
        model.showMetadataJunk = true
        model.scanRoot = "/a"
        model.hasScanned = true
        let now = UInt64(Date().timeIntervalSince1970 * 1_000_000_000)
        model.rows = [
            EntryRow(
                pathBytes: Array("/a/big.bin".utf8), kind: 0, ondisk: 9_000_000_000, logical: 4_000_000_000,
                birth: now, mtime: now, root: "/a"
            ),
            EntryRow(
                pathBytes: Array("/a/Safari.app".utf8), kind: 1, ondisk: 3_000_000_000,
                logical: 3_000_000_000,
                birth: 0, mtime: now, root: "/a"
            ),
            EntryRow(
                pathBytes: Array("/a/._x".utf8), kind: 0, ondisk: 4096, logical: 4096,
                birth: 0, mtime: 0, root: "/a"
            )
        ]
        model.entries = 3
        model.unreadable = 2
        let host = NSHostingView(rootView: ContentView(model: model))
        host.frame = NSRect(x: 0, y: 0, width: 1200, height: 800)
        host.layoutSubtreeIfNeeded()
        XCTAssertGreaterThan(host.frame.height, 0)
    }
}

final class ScanModelFilterTests: XCTestCase {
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

    /// Scratch inside the repo's gitignored tmp/ (AGENTS.md), not the system
    /// temp dir, whose path may itself be classified as junk (DerivedData).
    private func repoScratch(_ name: String) throws -> URL {
        let repo = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .deletingLastPathComponent()
        let dir = repo.appendingPathComponent("tmp/uitests").appendingPathComponent(name)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }

    private func row(
        _ path: String, ondisk: UInt64, birth: UInt64 = 0, mtime: UInt64 = 0, kind: UInt8 = 0,
        root: String = ""
    ) -> EntryRow {
        EntryRow(
            pathBytes: Array(path.utf8), kind: kind, ondisk: ondisk, logical: ondisk,
            birth: birth, mtime: mtime, root: root
        )
    }

    func testFiltersCompose() {
        let model = ScanModel()
        let now = UInt64(Date().timeIntervalSince1970 * 1_000_000_000)
        let day: UInt64 = 86400 * 1_000_000_000
        model.rows = [
            row("/a/old.bin", ondisk: 500_000_000, mtime: now - 60 * day),
            row("/a/new.bin", ondisk: 50_000_000, birth: now - day),
            row("/a/folder", ondisk: 2_000_000_000, birth: now, kind: 1)
        ]
        model.createdWindow = .week
        XCTAssertEqual(Set(model.filtered.map(\.name)), ["new.bin", "folder"])

        model.createdWindow = .all
        XCTAssertEqual(model.filtered.count, 3)

        model.kindFilter = .files
        XCTAssertEqual(model.filtered.count, 2)

        model.kindFilter = .all
        model.sizePreset = .gb1
        XCTAssertEqual(model.filtered.map(\.name), ["folder"])

        model.sizePreset = .all
        model.sizeBasis = .logical
        XCTAssertEqual(model.filtered.count, 3)
    }

    func testRelativeRequiresPathBoundary() {
        XCTAssertEqual(EntryRow.relative(Array("/a/b".utf8), to: Array("/a".utf8)), Array("b".utf8))
        XCTAssertEqual(
            EntryRow.relative(Array("/ab/c".utf8), to: Array("/a".utf8)), Array("/ab/c".utf8)
        )
    }

    func testJunkIsRelativeToScanRoot() {
        let caches = "/r/Library/Caches"
        let inside = row("\(caches)/a/b.bin", ondisk: 1, root: caches)
        XCTAssertEqual(inside.junk, .none)
        let wider = row("\(caches)/a/b.bin", ondisk: 1, root: "/r")
        XCTAssertEqual(wider.junk, .likely)

        let model = ScanModel()
        model.scanRoot = wider.path
        model.createdWindow = .all
        model.rows = [wider]
        model.showLikelyJunk = false
        XCTAssertTrue(model.filtered.isEmpty)
        model.showLikelyJunk = true
        XCTAssertEqual(model.filtered.count, 1)
    }

    func testMetadataAndApproximateFlags() throws {
        let dir = try repoScratch("flags-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: dir) }
        let plain = dir.appendingPathComponent("notes.txt")
        try Data("x".utf8).write(to: plain)
        let vmImage = dir.appendingPathComponent("machine.qcow2")
        try Data("x".utf8).write(to: vmImage)

        XCTAssertTrue(row(vmImage.path, ondisk: 1).protected)
        XCTAssertTrue(row("/System/x", ondisk: 1).protected)
        // Display is lexical; the action path fails closed on unresolved paths.
        XCTAssertFalse(row("/x/does-not-exist", ondisk: 1).protected)
        XCTAssertTrue(ScanModel.reallyProtected(row("/x/does-not-exist", ondisk: 1)))
        // HOME-independent: a path outside /Users is never "another user's".
        XCTAssertFalse(row("/Volumes/SomeDrive/notes.txt", ondisk: 1).protected)
        _ = plain

        let meta = row("\(dir.path)/._y", ondisk: 1)
        XCTAssertEqual(meta.junk, .metadata)
        XCTAssertTrue(meta.approximateDate)
        let dated = row(plain.path, ondisk: 1, birth: 123)
        XCTAssertFalse(dated.approximateDate)
        XCTAssertEqual(dated.createdStamp, 123)
    }

    private func waitForTrash(_ model: ScanModel) {
        let idle = XCTNSPredicateExpectation(
            predicate: NSPredicate { _, _ in !model.isTrashing }, object: nil
        )
        XCTAssertEqual(XCTWaiter.wait(for: [idle], timeout: 5), .completed)
    }

    func testTrashFlowIsConfirmedAndAudited() throws {
        let model = ScanModel()
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("DiskDiffTrash-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let file = dir.appendingPathComponent("junk.zip")
        try Data(repeating: 3, count: 2048).write(to: file)
        model.scanRoot = dir.path
        let target = row(file.path, ondisk: 2048)
        model.rows = [target]
        model.confirmTrash = { _ in false }
        model.trash(selection: [target.id])
        waitForTrash(model)
        XCTAssertNil(model.trashMessage)
        XCTAssertTrue(FileManager.default.fileExists(atPath: file.path)) // declined

        model.confirmTrash = { _ in true }
        model.trash(selection: [target.id])
        let moved = XCTNSPredicateExpectation(
            predicate: NSPredicate { _, _ in !model.isTrashing && model.trashMessage != nil },
            object: nil
        )
        XCTAssertEqual(XCTWaiter.wait(for: [moved], timeout: 5), .completed)
        XCTAssertTrue(model.rows.isEmpty)
        XCTAssertEqual(model.trashMessage, "Moved 1 item(s) to the Trash (audited).")
        XCTAssertFalse(FileManager.default.fileExists(atPath: file.path))
        model.trash(selection: []) // empty selection is a no-op
        try? FileManager.default.removeItem(at: dir)
    }

    func testProtectedItemIsSkipped() throws {
        let model = ScanModel()
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("DiskDiffProtected-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let vmImage = dir.appendingPathComponent("machine.qcow2")
        try Data(repeating: 1, count: 1024).write(to: vmImage)
        model.scanRoot = dir.path
        let target = row(vmImage.path, ondisk: 1024)
        model.rows = [target]
        model.confirmTrash = { _ in true }
        model.trash(selection: [target.id])
        waitForTrash(model)
        XCTAssertTrue(FileManager.default.fileExists(atPath: vmImage.path))
        XCTAssertTrue(model.trashMessage?.contains("protected") ?? false)
        XCTAssertFalse(model.rows.isEmpty)
        try? FileManager.default.removeItem(at: dir)
    }

    func testTopNIsBoundedAndSorted() {
        let model = ScanModel()
        model.createdWindow = .all
        model.rows = (0 ..< 600).map { row("/f\($0)", ondisk: UInt64($0)) }
        XCTAssertEqual(model.displayRows.count, ScanModel.displayCap)
        XCTAssertEqual(model.displayRows.first?.ondisk, 599)
    }

    func testContainerKeyIncludesRoot() {
        let home = NSHomeDirectory()
        let base = ScanModel.containerId(for: home)
        let sub = ScanModel.containerId(for: home + "/Library")
        XCTAssertNotEqual(base, sub)
        XCTAssertTrue(base.contains(home))
    }

    func testModifiedWindowFilter() {
        let model = ScanModel()
        let now = UInt64(Date().timeIntervalSince1970 * 1_000_000_000)
        let day: UInt64 = 86400 * 1_000_000_000
        model.createdWindow = .all
        model.modifiedWindow = .week
        model.rows = [
            row("/a/old", ondisk: 1, mtime: now - 60 * day),
            row("/a/new", ondisk: 1, mtime: now)
        ]
        XCTAssertEqual(model.filtered.map(\.name), ["new"])
        model.modifiedWindow = .all
        XCTAssertEqual(model.filtered.count, 2)
    }

    func testRefusalResetsState() {
        let model = ScanModel()
        model.hasScanned = true
        model.scannedAt = Date()
        model.rows = [row("/x", ondisk: 1)]
        let done = expectation(description: "refused")
        model.start(root: "/Volumes/Backup/Backups.backupdb") { done.fulfill() }
        wait(for: [done], timeout: 10)
        XCTAssertFalse(model.hasScanned)
        XCTAssertNil(model.scannedAt)
        XCTAssertTrue(model.rows.isEmpty)
        XCTAssertTrue(model.status.contains("Time Machine"))
    }

    func testIssueClassification() {
        let text = "/a\tPermission denied\n/b\tskipped by user\n"
            + "/c\tslow directory: 1200 ms\n/d\tOperation not permitted\n"
        let samples = ScanModel.classifyIssues(text)
        XCTAssertEqual(samples.unreadable, ["/a", "/d"])
        XCTAssertEqual(samples.skipped, ["/b"])
        XCTAssertEqual(samples.slow, ["/c"])
        XCTAssertEqual(ScanModel.classifyIssues(""), ScanModel.IssueSamples())
    }

    func testSkipSelectionIsANoOpWhenIdle() {
        let model = ScanModel()
        model.skipSelection(["/x"]) // not running: must not crash
        XCTAssertFalse(model.running)
        XCTAssertEqual(model.slowDirs, 0)
        XCTAssertEqual(model.skippedDirs, 0)
    }

    func testNonUtf8IdentityIsLossless() {
        let first = EntryRow(
            pathBytes: [47, 120, 0xFF], kind: 0, ondisk: 1, logical: 1, birth: 0, mtime: 0, root: ""
        )
        let second = EntryRow(
            pathBytes: [47, 120, 0xFE], kind: 0, ondisk: 1, logical: 1, birth: 0, mtime: 0, root: ""
        )
        XCTAssertNotEqual(first.id, second.id, "distinct raw names must not share an id")
        XCTAssertNotEqual(first.path, second.path, "display falls back to hex, not U+FFFD")
        XCTAssertEqual(first.id, "2f78ff")
        XCTAssertEqual(first.auditPath, "hex:2f78ff")
        let utf8 = EntryRow(
            pathBytes: Array("/a/b".utf8), kind: 0, ondisk: 1, logical: 1, birth: 0, mtime: 0, root: ""
        )
        XCTAssertEqual(utf8.auditPath, "/a/b")
        // Display is lexical; the action layer resolves and fails closed
        // for paths that cannot be resolved.
        XCTAssertTrue(ScanModel.reallyProtected(first))
    }

    func testRecentRowsSurviveTheSizeCap() {
        let model = ScanModel()
        model.createdWindow = .all
        model.recentRows = [row("/recent/tiny", ondisk: 1, birth: 100)]
        let host = NSHostingView(rootView: ContentView(model: model))
        host.frame = NSRect(x: 0, y: 0, width: 1080, height: 700)
        host.layoutSubtreeIfNeeded()
        XCTAssertEqual(model.filtered.map(\.name), ["tiny"])
    }
}
