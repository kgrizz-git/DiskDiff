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
