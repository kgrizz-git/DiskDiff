import DiskScan
import Foundation

extension ScanModel {
    /// FR-046: the one per-machine database.
    static var storeURL: URL {
        let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("DiskDiff", isDirectory: true)
        try? FileManager.default.createDirectory(at: base, withIntermediateDirectories: true)
        return base.appendingPathComponent("index.db")
    }

    /// Container key for retention. Until the app has the IOKit container
    /// route and a volume picker, the scanned root is part of the key so a
    /// subfolder scan cannot evict full-volume history (Q1 fallback).
    static func containerId(for root: String) -> String {
        let url = URL(fileURLWithPath: root)
        let volume = (try? url.resourceValues(forKeys: [.volumeUUIDStringKey]).volumeUUIDString)
            ?? "unknown-volume"
        return "\(volume)#\(root)"
    }
}

/// Immutable context handed to the C trampoline through `user`. The model
/// owns it, and the model itself is kept alive by the scan's background work,
/// so the unowned reference cannot dangle during a scan.
final class CallbackContext {
    unowned let model: ScanModel
    let root: String
    init(model: ScanModel, root: String) {
        self.model = model
        self.root = root
    }
}

/// C function pointer trampoline: no captures allowed, so the context arrives
/// through the opaque `user` pointer.
let batchTrampoline: DiskBatchCb = { entries, count, user in
    guard let user else { return 1 }
    let context = Unmanaged<CallbackContext>.fromOpaque(user).takeUnretainedValue()
    context.model.receive(entries, Int(count), root: context.root)
    return 0
}
