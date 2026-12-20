import DiskScan
import XCTest

final class EngineTests: XCTestCase {
    func testVersion() {
        let version = String(cString: diskscan_version())
        XCTAssertTrue(version.hasPrefix("diskscan"), "unexpected version: \(version)")
    }

    private final class Counter {
        var entries: UInt64 = 0
    }

    private static let countingCallback: DiskBatchCb = { _, count, user in
        guard let user else { return 1 }
        Unmanaged<Counter>.fromOpaque(user).takeUnretainedValue().entries += UInt64(count)
        return 0
    }

    func testScanThroughCAbi() throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("DiskDiffSwiftTests-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        try Data(repeating: 7, count: 4096).write(to: dir.appendingPathComponent("a.bin"))
        try FileManager.default.createDirectory(
            at: dir.appendingPathComponent("sub"), withIntermediateDirectories: true
        )

        let counter = Counter()
        let user = Unmanaged.passUnretained(counter).toOpaque()
        var opts = DiskOptions(root: nil, threads: 2, stay_on_device: 1)
        var handle: OpaquePointer?
        let result: Int32 = dir.path.withCString { cstr in
            opts.root = cstr
            return diskscan_scan_start(&opts, Self.countingCallback, user, &handle)
        }
        XCTAssertEqual(result, 0)
        guard let handle else { return XCTFail("no handle") }
        var stats = DiskStats()
        XCTAssertEqual(diskscan_scan_wait(handle, &stats), 0)
        diskscan_scan_free(handle)

        XCTAssertEqual(stats.entries, 2) // a.bin + sub
        XCTAssertEqual(counter.entries, 2)
        XCTAssertEqual(stats.files, 1)
        XCTAssertEqual(stats.dirs, 1)
        XCTAssertGreaterThan(stats.ondisk_deduped, 0)
    }
}
