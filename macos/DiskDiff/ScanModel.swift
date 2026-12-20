import DiskScan
import Foundation

/// Drives one scan through the C ABI and publishes streamed counts.
///
/// The engine runs the scan on its own thread; this class only starts it,
/// receives batches, and waits for the final statistics off the main thread.
final class ScanModel: ObservableObject {
    @Published var entries: UInt64 = 0
    @Published var files: UInt64 = 0
    @Published var dirs: UInt64 = 0
    @Published var logical: UInt64 = 0
    @Published var ondisk: UInt64 = 0
    @Published var durationMS: UInt64 = 0
    @Published var running = false
    @Published var status = "idle"

    private var handle: OpaquePointer?

    func start(root: String) {
        guard !running else { return }
        entries = 0
        files = 0
        dirs = 0
        logical = 0
        ondisk = 0
        durationMS = 0
        running = true
        status = "scanning \(root)"

        let user = Unmanaged.passUnretained(self).toOpaque()
        var opts = DiskOptions(root: nil, threads: 8, stay_on_device: 1)
        var scanHandle: OpaquePointer?
        let result: Int32 = root.withCString { cstr in
            opts.root = cstr
            return diskscan_scan_start(&opts, batchTrampoline, user, &scanHandle)
        }
        guard result == 0, let scanHandle else {
            running = false
            status = "start failed rc=\(result)"
            return
        }
        handle = scanHandle

        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            var stats = DiskStats()
            let waitResult = diskscan_scan_wait(scanHandle, &stats)
            diskscan_scan_free(scanHandle)
            DispatchQueue.main.async {
                guard let self else { return }
                if waitResult == 0 {
                    self.entries = stats.entries
                    self.files = stats.files
                    self.dirs = stats.dirs
                    self.logical = stats.logical_bytes
                    self.ondisk = stats.ondisk_deduped
                    self.durationMS = stats.duration_ms
                    self.status = "done · complete=\(stats.complete) · cancelled=\(stats.cancelled)"
                        + " · mount boundaries=\(stats.mount_boundaries)"
                } else {
                    self.status = "wait failed rc=\(waitResult)"
                }
                self.handle = nil
                self.running = false
            }
        }
    }

    func cancel() {
        if let handle {
            _ = diskscan_scan_cancel(handle)
        }
    }

    /// Called on the engine's scan thread; hop to main for UI updates.
    fileprivate func batch(count: Int) {
        DispatchQueue.main.async { [weak self] in
            self?.entries += UInt64(count)
        }
    }
}

/// C function pointer trampoline: no captures allowed, so the model arrives
/// through the opaque `user` pointer.
private let batchTrampoline: DiskBatchCb = { _, count, user in
    guard let user else { return 1 }
    Unmanaged<ScanModel>.fromOpaque(user).takeUnretainedValue().batch(count: Int(count))
    return 0
}
