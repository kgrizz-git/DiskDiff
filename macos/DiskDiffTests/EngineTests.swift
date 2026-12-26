import DiskScan
import Foundation
import XCTest

final class EngineTests: XCTestCase {
    func testVersion() {
        let version = String(cString: diskscan_version())
        XCTAssertTrue(version.hasPrefix("diskscan"), "unexpected version: \(version)")
    }

    private final class Counter {
        var entries: UInt64 = 0
        var bytes: UInt64 = 0
        var pathsValid = true
    }

    private static let countingCallback: DiskBatchCb = { entries, count, user in
        guard let user, let entries else { return 1 }
        let counter = Unmanaged<Counter>.fromOpaque(user).takeUnretainedValue()
        for index in 0 ..< count {
            let entry = entries[index]
            guard let path = entry.path else {
                counter.pathsValid = false
                continue
            }
            // The path must be NUL-terminated and path_len must match it.
            let length = strlen(path)
            if UInt32(length) != entry.path_len {
                counter.pathsValid = false
            }
            counter.entries += 1
            counter.bytes += entry.size_ondisk
        }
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
        var opts = DiskOptions(
            root: nil, threads: 2, prune_mounts: 1, db_path: nil,
            container_id: nil, floor_bytes: 0, full_keep: 0, tail_cap: 0
        )
        var handle: OpaquePointer?
        let result: Int32 = dir.path.withCString { cstr in
            opts.root = cstr
            return diskscan_scan_start(&opts, Self.countingCallback, user, &handle)
        }
        XCTAssertEqual(result, 0)
        guard let handle else { return XCTFail("no handle") }
        var stats = DiskStats()
        XCTAssertEqual(diskscan_scan_wait(handle, &stats), 0)
        let folders = Counter()
        var visible: UInt32 = 0
        XCTAssertEqual(
            diskscan_scan_folders_visible(
                handle, 0, Self.countingCallback,
                Unmanaged.passUnretained(folders).toOpaque(), &visible
            ),
            0
        )
        XCTAssertEqual(visible, 1)
        XCTAssertEqual(folders.entries, 1)
        diskscan_scan_free(handle)

        XCTAssertEqual(stats.entries, 2) // a.bin + sub
        XCTAssertEqual(counter.entries, 2)
        XCTAssertTrue(counter.pathsValid)
        XCTAssertEqual(stats.files, 1)
        XCTAssertEqual(stats.dirs, 1)
        XCTAssertGreaterThan(stats.ondisk_deduped, 0)
    }

    func testNullCallbackRejected() {
        var opts = DiskOptions(
            root: nil, threads: 1, prune_mounts: 1, db_path: nil,
            container_id: nil, floor_bytes: 0, full_keep: 0, tail_cap: 0
        )
        var handle: OpaquePointer?
        let result: Int32 = "/tmp".withCString { cstr in
            opts.root = cstr
            return diskscan_scan_start(&opts, nil, nil, &handle)
        }
        XCTAssertEqual(result, -1)
        XCTAssertNil(handle)
    }
}
