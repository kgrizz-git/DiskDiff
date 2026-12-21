import DiskScan
import Foundation

extension ScanModel {
    /// Test hook: a disposable database instead of the user's app data.
    static var storeOverride: URL?

    /// FR-046: the one per-machine database.
    static var storeURL: URL {
        if let storeOverride { return storeOverride }
        let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("DiskDiff", isDirectory: true)
        try? FileManager.default.createDirectory(at: base, withIntermediateDirectories: true)
        return base.appendingPathComponent("index.db")
    }

    /// FR-052 (1A portion): refuse Time Machine destinations. Checks the path
    /// chain and the volume root for backup databases or backup bundles.
    static func timeMachineReason(for root: String) -> String? {
        for component in (root as NSString).pathComponents {
            if component.hasSuffix(".backupbundle") || component == "Backups.backupdb" {
                return "Time Machine backup location"
            }
        }
        let url = URL(fileURLWithPath: root)
        guard let volume = try? url.resourceValues(forKeys: [.volumeURLKey]).volume else {
            return nil
        }
        let entries = (try? FileManager.default.contentsOfDirectory(atPath: volume.path)) ?? []
        let hasBackupDb = entries.contains("Backups.backupdb")
        let hasBackupBundle = entries.contains { $0.hasSuffix(".backupbundle") }
        if hasBackupDb || hasBackupBundle {
            return "Time Machine destination volume"
        }
        // APFS Time Machine volumes keep machine directories at the root with
        // no backup store: ask the system for the configured destinations.
        if let destination = timeMachineDestinationPath(), destination == volume.path {
            return "Time Machine destination volume"
        }
        return nil
    }

    /// Mount path of a configured Time Machine destination, if any.
    static func timeMachineDestinationPath() -> String? {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/tmutil")
        process.arguments = ["destinationinfo"]
        let pipe = Pipe()
        process.standardOutput = pipe
        process.standardError = Pipe()
        guard (try? process.run()) != nil else { return nil }
        process.waitUntilExit()
        let data = pipe.fileHandleForReading.readDataToEndOfFile()
        let text = String(data: data, encoding: .utf8) ?? ""
        for line in text.split(separator: "\n") where line.contains("URL :") {
            let value = line.split(separator: ":", maxSplits: 1).last
                .map { $0.trimmingCharacters(in: .whitespaces) } ?? ""
            if let url = URL(string: value) {
                return url.path
            }
        }
        return nil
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
