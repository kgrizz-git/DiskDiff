import DiskScan
import Foundation

extension ScanModel {
    /// Representative unreadable paths for the remediation banner.
    func loadIssues() {
        issueSamples = []
        slowSamples = []
        skippedSamples = []
        guard unreadable > 0 || slowDirs > 0 || skippedDirs > 0, runId > 0 else { return }
        var store: OpaquePointer?
        guard diskscan_store_open(Self.storeURL.path, &store) == 0, let store else { return }
        defer { diskscan_store_close(store) }
        var buffer = [CChar](repeating: 0, count: 8192)
        let count = diskscan_run_issues(store, runId, &buffer, buffer.count)
        guard count > 0 else {
            issueSamples = []
            return
        }
        let samples = Self.classifyIssues(String(cString: buffer))
        issueSamples = samples.unreadable
        skippedSamples = samples.skipped
        slowSamples = samples.slow
    }

    struct IssueSamples: Equatable {
        var unreadable: [String] = []
        var skipped: [String] = []
        var slow: [String] = []
    }

    /// Split "path<TAB>detail" issue lines into at most three samples each.
    static func classifyIssues(_ text: String) -> IssueSamples {
        var out = IssueSamples()
        for line in text.split(separator: "\n") {
            let parts = line.split(separator: "\t", maxSplits: 1).map(String.init)
            let path = parts.first ?? ""
            let detail = parts.count > 1 ? parts[1] : ""
            if detail.hasPrefix("slow directory") {
                if out.slow.count < 3 { out.slow.append(path) }
            } else if detail.hasPrefix("skipped") {
                if out.skipped.count < 3 { out.skipped.append(path) }
            } else if out.unreadable.count < 3 {
                out.unreadable.append(path)
            }
        }
        return out
    }

    // Skip the selected subtrees while the scan runs (FR-006).
}
