import DiskScan
import Foundation

/// Drives one scan through the C ABI and publishes streamed counts.
///
/// The engine runs the scan on its own thread. This class starts it, receives
/// batches, and waits for the final statistics off the main thread. The
/// background work keeps a strong reference to the model, so the `user`
/// pointer handed to the engine cannot dangle while the scan runs.
final class ScanModel: ObservableObject {
    @Published var entries: UInt64 = 0
    @Published var files: UInt64 = 0
    @Published var dirs: UInt64 = 0
    @Published var logical: UInt64 = 0
    @Published var ondisk: UInt64 = 0
    @Published var durationMS: UInt64 = 0
    @Published var running = false
    @Published var status = "idle"

    /// Only touched on the main thread (button actions and the completion hop).
    private var handle: OpaquePointer?

    func start(root: String, onFinish: (() -> Void)? = nil) {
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
        var opts = DiskOptions(
            root: nil, threads: 8, prune_mounts: 1, db_path: nil,
            container_id: nil, floor_bytes: 0, full_keep: 0, tail_cap: 0
        )
        var scanHandle: OpaquePointer?
        let result: Int32 = root.withCString { cstr in
            opts.root = cstr
            return diskscan_scan_start(&opts, batchTrampoline, user, &scanHandle)
        }
        guard result == 0, let scanHandle else {
            running = false
            status = "start failed rc=\(result)"
            onFinish?()
            return
        }
        handle = scanHandle

        DispatchQueue.global(qos: .userInitiated).async { [self] in
            var stats = DiskStats()
            let waitResult = diskscan_scan_wait(scanHandle, &stats)
            DispatchQueue.main.async {
                // Free on main, before clearing the handle, so a Cancel
                // click can never touch a freed pointer.
                diskscan_scan_free(scanHandle)
                self.handle = nil
                self.running = false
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
                onFinish?()
            }
        }
    }

    func cancel() {
        guard let handle else { return }
        _ = diskscan_scan_cancel(handle)
    }

    /// Called on an engine worker thread; hop to main for UI updates.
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
