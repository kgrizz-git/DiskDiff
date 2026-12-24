@testable import DiskDiff
import XCTest

final class TimeMachineTests: XCTestCase {
    func testDestinationParsingFailsClosed() {
        let local = """
        ======================================================
        Name          : Backup
        Kind          : Local
        URL           : file:///Volumes/Backup/
        Mount Point   : /Volumes/Backup
        """
        XCTAssertEqual(ScanModel.parseTimeMachineDestinations(local), ["/Volumes/Backup", "/Volumes/Backup"])
        let network = """
        Name          : NAS
        Kind          : Network
        URL           : smb://nas/tm
        Mount Point   : /Volumes/tm
        """
        XCTAssertEqual(ScanModel.parseTimeMachineDestinations(network), ["/Volumes/tm"])
        XCTAssertEqual(ScanModel.parseTimeMachineDestinations("tmutil: No destinations configured."), [])
        let unmounted = """
        Name          : NAS
        Kind          : Network
        URL           : smb://nas/tm
        """
        XCTAssertEqual(ScanModel.parseTimeMachineDestinations(unmounted), [])
        let named = """
        Name          : No destinations configured
        Kind          : Local
        URL           : file:///Volumes/TM/
        Mount Point   : /Volumes/TM
        """
        XCTAssertEqual(ScanModel.parseTimeMachineDestinations(named), ["/Volumes/TM", "/Volumes/TM"])
        XCTAssertNil(ScanModel.parseTimeMachineDestinations(""))
        XCTAssertNil(ScanModel.parseTimeMachineDestinations("tmutil: unexpected failure\n"))
        XCTAssertNil(ScanModel.parseTimeMachineDestinations("prefix: No destinations configured"))
    }

    func testTimeMachineDetection() {
        XCTAssertEqual(
            ScanModel.timeMachineReason(for: "/Volumes/Backup/Backups.backupdb/Mac"),
            "Time Machine backup location"
        )
        XCTAssertEqual(
            ScanModel.timeMachineReason(for: "/Volumes/X/Mac.backupbundle"),
            "Time Machine backup location"
        )
        let saved = ScanModel.cachedTimeMachineDestinations
        defer { ScanModel.cachedTimeMachineDestinations = saved }
        ScanModel.cachedTimeMachineDestinations = []
        XCTAssertNil(ScanModel.timeMachineReason(for: NSHomeDirectory()))
        ScanModel.cachedTimeMachineDestinations = nil
        XCTAssertEqual(
            ScanModel.timeMachineReason(for: NSHomeDirectory() + "/Library"),
            "Time Machine status could not be verified"
        )
    }

    func testVolumeMarkersFailClosed() throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("DiskDiffTM-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        XCTAssertNil(ScanModel.timeMachineVolumeReason(
            volumePath: dir.path,
            destinations: ["/Volumes/Other"]
        ))
        XCTAssertEqual(
            ScanModel.timeMachineVolumeReason(volumePath: dir.path, destinations: [dir.path]),
            "Time Machine destination volume"
        )
        XCTAssertEqual(
            ScanModel.timeMachineVolumeReason(volumePath: dir.path, destinations: nil),
            "Time Machine status could not be verified"
        )
        try FileManager.default.createDirectory(
            at: dir.appendingPathComponent("Backups.backupdb"), withIntermediateDirectories: false
        )
        XCTAssertEqual(
            ScanModel.timeMachineVolumeReason(volumePath: dir.path, destinations: ["/Volumes/Other"]),
            "Time Machine destination volume"
        )
        XCTAssertEqual(
            ScanModel.timeMachineVolumeReason(
                volumePath: dir.path + "/missing", destinations: ["/Volumes/Other"]
            ),
            "Time Machine status could not be verified"
        )
    }

    func testSymlinkRootAndFolderDestinationsAreRefused() throws {
        let base = FileManager.default.temporaryDirectory
            .appendingPathComponent("DiskDiffTM-\(UUID().uuidString)")
        let target = base.appendingPathComponent("target", isDirectory: true)
        let backupDb = target.appendingPathComponent("BACKUPS.BACKUPDB", isDirectory: true)
        let link = base.appendingPathComponent("alias")
        try FileManager.default.createDirectory(at: backupDb, withIntermediateDirectories: true)
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: target)
        defer { try? FileManager.default.removeItem(at: base) }
        let saved = ScanModel.cachedTimeMachineDestinations
        defer { ScanModel.cachedTimeMachineDestinations = saved }
        ScanModel.cachedTimeMachineDestinations = []
        XCTAssertEqual(
            ScanModel.timeMachineReason(for: link.path), "Time Machine destination volume"
        )

        let dest = base.appendingPathComponent("TM", isDirectory: true)
        let child = dest.appendingPathComponent("sub", isDirectory: true)
        let sibling = base.appendingPathComponent("other", isDirectory: true)
        try FileManager.default.createDirectory(at: child, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: sibling, withIntermediateDirectories: true)
        for path in [dest.path, child.path, base.path] {
            XCTAssertEqual(
                ScanModel.timeMachineVolumeReason(
                    volumePath: base.path, destinations: [dest.path], scanPath: path
                ),
                "Time Machine destination volume"
            )
        }
        XCTAssertNil(
            ScanModel.timeMachineVolumeReason(
                volumePath: base.path, destinations: [dest.path], scanPath: sibling.path
            )
        )
    }

    func testDestinationConflictMatrix() {
        let root = "/"
        let volumes = "/volumes"
        let tmPath = "/volumes/tm"
        // A mounted destination inside the scan is skipped by mount pruning.
        XCTAssertFalse(ScanModel.destinationConflicts(
            normalizedScan: root, normalizedDestination: tmPath,
            normalizedScanVolume: root, destinationIsMountedVolume: true
        ))
        XCTAssertFalse(ScanModel.destinationConflicts(
            normalizedScan: volumes, normalizedDestination: tmPath,
            normalizedScanVolume: root, destinationIsMountedVolume: true
        ))
        // A folder destination must still block ancestor scans.
        XCTAssertTrue(ScanModel.destinationConflicts(
            normalizedScan: root, normalizedDestination: tmPath,
            normalizedScanVolume: root, destinationIsMountedVolume: false
        ))
        // The destination itself, descendants, and a scan on its volume refuse.
        XCTAssertTrue(ScanModel.destinationConflicts(
            normalizedScan: tmPath, normalizedDestination: tmPath,
            normalizedScanVolume: tmPath, destinationIsMountedVolume: true
        ))
        XCTAssertTrue(ScanModel.destinationConflicts(
            normalizedScan: tmPath + "/sub", normalizedDestination: tmPath,
            normalizedScanVolume: tmPath, destinationIsMountedVolume: true
        ))
        XCTAssertTrue(ScanModel.destinationConflicts(
            normalizedScan: "/users", normalizedDestination: "/users/me/tm",
            normalizedScanVolume: "/", destinationIsMountedVolume: false
        ))
        // Unrelated trees do not conflict.
        XCTAssertFalse(ScanModel.destinationConflicts(
            normalizedScan: "/users", normalizedDestination: tmPath,
            normalizedScanVolume: "/", destinationIsMountedVolume: false
        ))
    }

    func testMountedDestinationCheckIsUsedForAncestorScans() throws {
        let base = FileManager.default.temporaryDirectory
            .appendingPathComponent("DiskDiffTM-\(UUID().uuidString)")
        let dest = base.appendingPathComponent("TM", isDirectory: true)
        try FileManager.default.createDirectory(at: dest, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: base) }
        XCTAssertEqual(
            ScanModel.timeMachineVolumeReason(
                volumePath: base.path, destinations: [dest.path], scanPath: base.path,
                mountedVolumeCheck: { _ in false }
            ),
            "Time Machine destination volume"
        )
        XCTAssertNil(
            ScanModel.timeMachineVolumeReason(
                volumePath: base.path, destinations: [dest.path], scanPath: base.path,
                mountedVolumeCheck: { _ in true }
            )
        )
    }

    func testSeparatelyMountedVolumeDetection() throws {
        let base = FileManager.default.temporaryDirectory
            .appendingPathComponent("DiskDiffTM-\(UUID().uuidString)")
        let folder = base.appendingPathComponent("folder", isDirectory: true)
        let folderLink = base.appendingPathComponent("folder-link")
        let rootLink = base.appendingPathComponent("root-link")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        try FileManager.default.createSymbolicLink(at: folderLink, withDestinationURL: folder)
        try FileManager.default.createSymbolicLink(
            at: rootLink, withDestinationURL: URL(fileURLWithPath: "/")
        )
        defer { try? FileManager.default.removeItem(at: base) }
        XCTAssertFalse(ScanModel.isSeparatelyMountedVolume(folder.path))
        XCTAssertFalse(ScanModel.isSeparatelyMountedVolume(folderLink.path))
        XCTAssertTrue(ScanModel.isSeparatelyMountedVolume("/"))
        XCTAssertTrue(ScanModel.isSeparatelyMountedVolume(rootLink.path))
    }

    func testSymlinkRootOntoBackupBundleRefusesByComponent() throws {
        let base = FileManager.default.temporaryDirectory
            .appendingPathComponent("DiskDiffTM-\(UUID().uuidString)")
        let bundle = base.appendingPathComponent("Mac.backupbundle", isDirectory: true)
        let link = base.appendingPathComponent("alias")
        try FileManager.default.createDirectory(at: bundle, withIntermediateDirectories: true)
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: bundle)
        defer { try? FileManager.default.removeItem(at: base) }
        XCTAssertEqual(
            ScanModel.timeMachineReason(for: link.path), "Time Machine backup location"
        )
    }

    func testBoundedWaitUsesMonotonicDeadline() throws {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/sleep")
        process.arguments = ["5"]
        try process.run()
        defer {
            if process.isRunning { process.terminate() }
            process.waitUntilExit()
        }
        let started = ProcessInfo.processInfo.systemUptime
        XCTAssertFalse(ScanModel.waitUntilExit(process, timeout: 0.1))
        XCTAssertLessThan(ProcessInfo.processInfo.systemUptime - started, 1.5)
    }
}
