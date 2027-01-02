import DiskScan
import Foundation

extension ScanModel {
    /// Test hook: a disposable database instead of the user's app data.
    static var storeOverride: URL?

    /// FR-046: the one per-machine database.
    static var storeURL: URL {
        if let storeOverride { return storeOverride }
        #if DEBUG
            // Unit tests run inside the app, which restores a checkpoint at
            // launch. Keep that away from the user's database.
            let process = ProcessInfo.processInfo
            if process.environment["XCTestConfigurationFilePath"] != nil {
                return FileManager.default.temporaryDirectory
                    .appendingPathComponent("DiskDiff-tests-\(process.processIdentifier).db")
            }
        #endif
        let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("DiskDiff", isDirectory: true)
        try? FileManager.default.createDirectory(at: base, withIntermediateDirectories: true)
        return base.appendingPathComponent("index.db")
    }

    /// FR-052 (1A portion): refuse Time Machine destinations. Checks the
    /// resolved path chain, configured destinations, and marker children at
    /// both the volume and scanned root.
    static func timeMachineReason(for root: String) -> String? {
        let resolved = URL(fileURLWithPath: root)
            .resolvingSymlinksInPath()
            .standardizedFileURL
        if resolved.pathComponents.contains(where: isBackupMarkerName) {
            return "Time Machine backup location"
        }
        guard let volume = try? resolved.resourceValues(forKeys: [.volumeURLKey]).volume else {
            return "Time Machine volume could not be verified"
        }
        return timeMachineVolumeReason(
            volumePath: volume.path,
            destinations: timeMachineDestinationPaths(),
            scanPath: resolved.path
        )
    }

    /// Backup-store marker names, matched case-insensitively.
    static func isBackupMarkerName(_ name: String) -> Bool {
        let lower = name.lowercased()
        return lower == "backups.backupdb" || lower.hasSuffix(".backupbundle")
    }

    static func timeMachineVolumeReason(
        volumePath: String, destinations: [String]?, scanPath: String? = nil
    ) -> String? {
        timeMachineVolumeReason(
            volumePath: volumePath,
            destinations: destinations,
            scanPath: scanPath,
            mountedVolumeCheck: isSeparatelyMountedVolume
        )
    }

    static func timeMachineVolumeReason(
        volumePath: String, destinations: [String]?, scanPath: String?,
        mountedVolumeCheck: (String) -> Bool
    ) -> String? {
        let normalized = normalizedPath(volumePath)
        let scan = normalizedPath(scanPath ?? volumePath)
        let matchesDestination = destinations?.contains(where: { destination in
            destinationConflicts(
                normalizedScan: scan,
                normalizedDestination: normalizedPath(destination),
                normalizedScanVolume: normalized,
                destinationIsMountedVolume: mountedVolumeCheck(destination)
            )
        }) ?? false
        if matchesDestination {
            // Configured TM destinations are refused when scanned, inside a
            // folder destination, or on the destination volume. Ancestor
            // scans stay allowed only for a real mount-root destination that
            // `prune_mounts` skips; firmlinks/Data aliases are traversed and
            // are not a safety rationale.
            return "Time Machine destination volume"
        }
        // Marker checks still apply when tmutil knows other destinations (or
        // status is unknown).
        guard let entries = try? FileManager.default.contentsOfDirectory(atPath: volumePath) else {
            return "Time Machine status could not be verified"
        }
        if entries.contains(where: isBackupMarkerName) {
            return "Time Machine destination volume"
        }
        if let scanPath, scanPath != volumePath {
            let scanEntries = try? FileManager.default.contentsOfDirectory(atPath: scanPath)
            if scanEntries?.contains(where: isBackupMarkerName) == true {
                return "Time Machine destination volume"
            }
        }
        // Unknown status is refused at any depth, not only at the volume root.
        if destinations == nil {
            return "Time Machine status could not be verified"
        }
        return nil
    }

    /// Conflict matrix for one configured destination; paths are normalized.
    static func destinationConflicts(
        normalizedScan: String,
        normalizedDestination: String,
        normalizedScanVolume: String,
        destinationIsMountedVolume: Bool
    ) -> Bool {
        if normalizedDestination == normalizedScanVolume { return true }
        if isSameOrInside(normalizedScan, normalizedDestination) { return true }
        if isSameOrInside(normalizedDestination, normalizedScan) {
            return !destinationIsMountedVolume
        }
        return false
    }

    /// True when `path` resolves to a real volume mount root whose volume URL
    /// is that same path. Missing/unresolvable paths fail closed (false).
    static func isSeparatelyMountedVolume(_ path: String) -> Bool {
        let resolved = URL(fileURLWithPath: path)
            .standardizedFileURL
            .resolvingSymlinksInPath()
        guard let volume = try? resolved.resourceValues(forKeys: [.volumeURLKey]).volume else {
            return false
        }
        return normalizedPath(resolved.path) == normalizedPath(volume.path)
    }

    /// True when normalized paths are equal or one contains the other.
    private static func isSameOrInside(_ child: String, _ parent: String) -> Bool {
        if parent == "/" { return child.hasPrefix("/") }
        return child == parent || child.hasPrefix(parent + "/")
    }

    /// Standardized, symlink-resolved, case-folded path for comparison.
    static func normalizedPath(_ path: String) -> String {
        URL(fileURLWithPath: path)
            .standardizedFileURL
            .resolvingSymlinksInPath()
            .path
            .lowercased()
    }

    /// Mount paths of the configured Time Machine destinations.
    /// nil means "unknown" (tmutil missing or failed), never "no destination".
    /// Cached Time Machine destinations so the scan preflight never blocks
    /// (or hangs) on a subprocess. Guarded: the detached refresh and a scan
    /// preflight run on different queues.
    private static let destinationLock = NSLock()
    private static let refreshLock = NSLock()
    private static var storedTimeMachineDestinations: [String]?

    static var cachedTimeMachineDestinations: [String]? {
        get {
            destinationLock.lock()
            defer { destinationLock.unlock() }
            return storedTimeMachineDestinations
        }
        set {
            destinationLock.lock()
            defer { destinationLock.unlock() }
            storedTimeMachineDestinations = newValue
        }
    }

    /// Query `tmutil` off the caller's path and publish the result. `force`
    /// re-queries so a destination configured after launch is noticed; a
    /// failed query stays unknown (nil), never an empty allow-list.
    static func refreshTimeMachineDestinations(force: Bool = false) {
        if !force, cachedTimeMachineDestinations != nil { return }
        refreshLock.lock()
        defer { refreshLock.unlock() }
        if !force, cachedTimeMachineDestinations != nil { return }
        cachedTimeMachineDestinations = queryTimeMachineDestinations()
    }

    static func timeMachineDestinationPaths() -> [String]? {
        cachedTimeMachineDestinations
    }

    static func queryTimeMachineDestinations() -> [String]? {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/tmutil")
        process.arguments = ["destinationinfo"]
        let pipe = Pipe()
        process.standardOutput = pipe
        // Stderr is discarded: no second pipe to deadlock on.
        process.standardError = FileHandle.nullDevice
        guard (try? process.run()) != nil else { return nil }
        guard waitUntilExit(process, timeout: 3) else {
            process.terminate()
            return nil
        }
        let data = pipe.fileHandleForReading.readDataToEndOfFile()
        guard process.terminationStatus == 0,
              let text = String(data: data, encoding: .utf8) else { return nil }
        return parseTimeMachineDestinations(text)
    }

    /// Poll a child process against a monotonic deadline (wall-clock steps
    /// must not extend the bound). Returns whether it exited in time.
    static func waitUntilExit(_ process: Process, timeout: TimeInterval) -> Bool {
        let deadline = ProcessInfo.processInfo.systemUptime + timeout
        while process.isRunning, ProcessInfo.processInfo.systemUptime < deadline {
            usleep(50000)
        }
        return !process.isRunning
    }

    /// `tmutil destinationinfo` prints "Label : value" lines with padded
    /// labels, so the key is trimmed, not substring-matched. Returns `nil` for
    /// empty or unrecognized output (unknown status, never an empty allow-list);
    /// only the explicit "no destinations" message means a known empty list.
    static func parseTimeMachineDestinations(_ text: String) -> [String]? {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        let diagnostic = trimmed.lowercased()
        let knownDiagnostics = [
            "no destinations configured",
            "no destinations configured.",
            "tmutil: no destinations configured",
            "tmutil: no destinations configured."
        ]
        if knownDiagnostics.contains(diagnostic) {
            return []
        }
        var paths: [String] = []
        var sawDestination = false
        for line in trimmed.split(separator: "\n") {
            guard let colon = line.firstIndex(of: ":") else { continue }
            let key = line[..<colon].trimmingCharacters(in: .whitespaces)
            let value = line[line.index(after: colon)...].trimmingCharacters(in: .whitespaces)
            if key == "Name" || key == "URL" || key == "Mount Point" {
                sawDestination = true
            }
            if key == "Mount Point", !value.isEmpty {
                paths.append(value)
            } else if key == "URL", let url = URL(string: value), url.isFileURL {
                paths.append(url.path)
            }
        }
        // A recognized destination block with no local path (for example an
        // unmounted network target) is a known list, not a parse failure.
        return sawDestination ? paths : nil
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

    /// Start the engine scan with the app's single store and container key.
    func beginScan(
        root: String, user: UnsafeMutableRawPointer, handle: inout OpaquePointer?
    ) -> Int32 {
        var opts = DiskOptions(
            root: nil, threads: 8, prune_mounts: 1, db_path: nil,
            container_id: nil, floor_bytes: 10 << 20, full_keep: 2, tail_cap: 3
        )
        let container = Self.containerId(for: root)
        let store = Self.storeURL.path
        return root.withCString { rootC in
            container.withCString { containerC in
                store.withCString { storeC in
                    opts.root = rootC
                    opts.container_id = containerC
                    opts.db_path = storeC
                    return diskscan_scan_start(&opts, batchTrampoline, user, &handle)
                }
            }
        }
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
