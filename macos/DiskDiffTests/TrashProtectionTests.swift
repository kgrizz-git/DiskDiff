@testable import DiskDiff
import XCTest

final class TrashProtectionTests: XCTestCase {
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

    func testFolderWithInFlightDescendantIsProtected() throws {
        let dir = try makeDir()
        defer { try? FileManager.default.removeItem(at: dir) }
        let project = dir.appendingPathComponent("project", isDirectory: true)
        try FileManager.default.createDirectory(at: project, withIntermediateDirectories: true)
        try Data("partial".utf8).write(to: project.appendingPathComponent("download.partial"))
        XCTAssertTrue(ScanModel.reallyProtected(dirRow(project)))

        let model = ScanModel()
        model.scanRoot = dir.path
        let row = dirRow(project)
        model.rows = [row]
        model.confirmTrash = { _ in true }
        model.trash(selection: [row.id])
        let done = XCTNSPredicateExpectation(
            predicate: NSPredicate { _, _ in model.trashMessage != nil }, object: nil
        )
        XCTAssertEqual(XCTWaiter.wait(for: [done], timeout: 5), .completed)
        XCTAssertTrue(FileManager.default.fileExists(atPath: project.path))
        XCTAssertTrue(model.trashMessage?.contains("protected") ?? false)
    }

    func testUnenumerableFolderFailsClosed() throws {
        let dir = try makeDir()
        defer {
            try? FileManager.default.setAttributes(
                [.posixPermissions: 0o755],
                ofItemAtPath: dir.appendingPathComponent("locked").path
            )
            try? FileManager.default.removeItem(at: dir)
        }
        let project = dir.appendingPathComponent("project", isDirectory: true)
        let locked = project.appendingPathComponent("locked", isDirectory: true)
        try FileManager.default.createDirectory(at: locked, withIntermediateDirectories: true)
        try FileManager.default.setAttributes([.posixPermissions: 0o000], ofItemAtPath: locked.path)
        XCTAssertTrue(ScanModel.subtreeContainsProtected(project))
    }

    func testFolderWithOnlyOrdinaryDescendantsIsAllowed() throws {
        let dir = try makeDir()
        defer { try? FileManager.default.removeItem(at: dir) }
        let project = dir.appendingPathComponent("project", isDirectory: true)
        try FileManager.default.createDirectory(at: project, withIntermediateDirectories: true)
        try Data("ok".utf8).write(to: project.appendingPathComponent("notes.txt"))
        XCTAssertFalse(ScanModel.reallyProtected(dirRow(project)))
    }

    func testFileReplacedByProtectedDirectoryIsRefused() throws {
        let dir = try makeDir()
        defer { try? FileManager.default.removeItem(at: dir) }
        let target = dir.appendingPathComponent("target")
        try Data("plain".utf8).write(to: target)
        let row = EntryRow(
            pathBytes: Array(target.path.utf8), kind: 0, ondisk: 8, logical: 8,
            birth: 0, mtime: 0, root: dir.path
        )
        let model = ScanModel()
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
    }
}
