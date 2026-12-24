@testable import DiskDiff
import XCTest

final class TrashProtectionTests: XCTestCase {
    private var storeDir: URL?
    private var models: [ScanModel] = []

    override func setUp() {
        super.setUp()
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("DiskDiffTrashStore-\(UUID().uuidString)")
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        storeDir = dir
        ScanModel.storeOverride = dir.appendingPathComponent("index.db")
        models = []
    }

    override func tearDown() {
        let deadline = Date().addingTimeInterval(5)
        while models.contains(where: \.isTrashing), Date() < deadline {
            RunLoop.current.run(until: Date().addingTimeInterval(0.05))
        }
        XCTAssertFalse(models.contains(where: \.isTrashing))
        ScanModel.storeOverride = nil
        if let storeDir { try? FileManager.default.removeItem(at: storeDir) }
        super.tearDown()
    }

    private func makeModel() -> ScanModel {
        let model = ScanModel()
        models.append(model)
        return model
    }

    private func assertDisposableStore() {
        XCTAssertEqual(ScanModel.storeURL, ScanModel.storeOverride)
        XCTAssertTrue(ScanModel.storeURL.path.contains("DiskDiffTrashStore-"))
    }

    private func makeDir() throws -> URL {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("DiskDiffTrashSubtree-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }

    private func dirRow(_ url: URL) -> EntryRow {
        EntryRow(
            pathBytes: Array(url.path.utf8), kind: 1, ondisk: 0, logical: 0,
            birth: 0, mtime: 0, root: url.deletingLastPathComponent().path
        )
    }

    private func sizedRow(_ path: String, bytes: UInt64) -> EntryRow {
        EntryRow(
            pathBytes: Array(path.utf8), kind: 0, ondisk: bytes, logical: bytes,
            birth: 0, mtime: 0, root: "/a"
        )
    }

    func testFolderSizesAreNotShownAsZero() {
        let model = makeModel()
        let file = sizedRow("/a/f.bin", bytes: 2048)
        let folder = dirRow(URL(fileURLWithPath: "/a/folder", isDirectory: true))
        XCTAssertEqual(file.sizeText(.ondisk), ByteFormat.string(2048))
        XCTAssertEqual(sizedRow("/a/empty", bytes: 0).sizeText(.logical), ByteFormat.string(0))
        XCTAssertEqual(folder.sizeText(.ondisk), "—")
        XCTAssertEqual(folder.sizeText(.logical), "—")
        XCTAssertEqual(folder.sizeAccessibilityText(.ondisk), "Folder size not computed")

        let known = "On disk: \(ByteFormat.string(2048)) · Logical: \(ByteFormat.string(2048))"
        XCTAssertEqual(model.confirmation(for: [file], protected: 0).sizeSummary, known)
        XCTAssertEqual(
            model.confirmation(for: [folder], protected: 0).sizeSummary,
            "Size: not computed for 1 folder"
        )
        XCTAssertEqual(
            model.confirmation(for: [file, folder], protected: 0).sizeSummary,
            "\(known) (excluding folders; not computed for 1 folder)"
        )
    }

    func testFolderWithInFlightDescendantIsProtected() throws {
        assertDisposableStore()
        let dir = try makeDir()
        defer { try? FileManager.default.removeItem(at: dir) }
        let project = dir.appendingPathComponent("project", isDirectory: true)
        try FileManager.default.createDirectory(at: project, withIntermediateDirectories: true)
        try Data("partial".utf8).write(to: project.appendingPathComponent("download.partial"))
        XCTAssertTrue(ScanModel.reallyProtected(dirRow(project)))

        let model = makeModel()
        model.scanRoot = dir.path
        let row = dirRow(project)
        model.rows = [row]
        model.confirmTrash = { _ in true }
        model.trash(selection: [row.id])
        let done = XCTNSPredicateExpectation(
            predicate: NSPredicate { _, _ in model.trashMessage != nil && !model.isTrashing },
            object: nil
        )
        XCTAssertEqual(XCTWaiter.wait(for: [done], timeout: 5), .completed)
        XCTAssertTrue(FileManager.default.fileExists(atPath: project.path))
        XCTAssertTrue(model.trashMessage?.contains("protected") ?? false)
    }

    func testUnenumerableFolderFailsClosed() throws {
        assertDisposableStore()
        let dir = try makeDir()
        let project = dir.appendingPathComponent("project", isDirectory: true)
        let locked = project.appendingPathComponent("locked", isDirectory: true)
        try FileManager.default.createDirectory(at: locked, withIntermediateDirectories: true)
        defer {
            try? FileManager.default.setAttributes(
                [.posixPermissions: 0o755],
                ofItemAtPath: locked.path
            )
            try? FileManager.default.removeItem(at: dir)
        }
        try FileManager.default.setAttributes([.posixPermissions: 0o000], ofItemAtPath: locked.path)
        XCTAssertTrue(ScanModel.subtreeContainsProtected(project))
        let leftover = try FileManager.default.attributesOfItem(atPath: locked.path)
        XCTAssertEqual(leftover[.posixPermissions] as? Int, 0o000)
    }

    func testFolderWithOnlyOrdinaryDescendantsIsAllowed() throws {
        assertDisposableStore()
        let dir = try makeDir()
        defer { try? FileManager.default.removeItem(at: dir) }
        let project = dir.appendingPathComponent("project", isDirectory: true)
        try FileManager.default.createDirectory(at: project, withIntermediateDirectories: true)
        try Data("ok".utf8).write(to: project.appendingPathComponent("notes.txt"))
        XCTAssertFalse(ScanModel.reallyProtected(dirRow(project)))
    }

    func testFileReplacedByProtectedDirectoryIsRefused() throws {
        assertDisposableStore()
        let dir = try makeDir()
        defer { try? FileManager.default.removeItem(at: dir) }
        let target = dir.appendingPathComponent("target")
        try Data("plain".utf8).write(to: target)
        let row = EntryRow(
            pathBytes: Array(target.path.utf8), kind: 0, ondisk: 8, logical: 8,
            birth: 0, mtime: 0, root: dir.path
        )
        let model = makeModel()
        model.scanRoot = dir.path
        model.rows = [row]
        model.confirmTrash = { _ in
            try? FileManager.default.removeItem(at: target)
            try? FileManager.default.createDirectory(at: target, withIntermediateDirectories: true)
            try? Data("partial".utf8).write(to: target.appendingPathComponent("download.partial"))
            return true
        }
        model.trash(selection: [row.id])
        let done = XCTNSPredicateExpectation(
            predicate: NSPredicate { _, _ in model.trashMessage != nil && !model.isTrashing },
            object: nil
        )
        XCTAssertEqual(XCTWaiter.wait(for: [done], timeout: 5), .completed)
        XCTAssertTrue(FileManager.default.fileExists(atPath: target.path))
        XCTAssertTrue(model.trashMessage?.contains("now protected") ?? false)
        XCTAssertFalse(model.rows.isEmpty)
        XCTAssertTrue(FileManager.default.fileExists(atPath: ScanModel.storeURL.path))
    }

    func testAppBundleRootStaysRefusedIn1A() throws {
        assertDisposableStore()
        let dir = try makeDir()
        defer { try? FileManager.default.removeItem(at: dir) }
        let app = dir.appendingPathComponent("Foo.app", isDirectory: true)
        let binary = app.appendingPathComponent("Contents/MacOS/Foo")
        try FileManager.default.createDirectory(
            at: binary.deletingLastPathComponent(), withIntermediateDirectories: true
        )
        try Data("ok".utf8).write(to: binary)
        XCTAssertTrue(ScanModel.reallyProtected(dirRow(app)))
        let inner = EntryRow(
            pathBytes: Array(binary.path.utf8), kind: 0, ondisk: 2, logical: 2,
            birth: 0, mtime: 0, root: app.path
        )
        XCTAssertTrue(ScanModel.reallyProtected(inner))
    }
}
