import DiskScan
import SwiftUI

extension ContentView {
    var filters: some View {
        VStack(alignment: .leading, spacing: 8) {
            filterMenus
            filterFields
            if model.loadedRowsAreCapped, !model.usesSavedQueryResults {
                Text("Showing and sorting only the largest and newest items loaded, not the whole scan")
                    .font(.system(size: 11))
                    .foregroundStyle(Graphite.warning)
            }
            if model.savedResultsUpdating {
                Text("Saved results are updating")
                    .font(.system(size: 11))
                    .foregroundStyle(Graphite.warning)
            }
            if !model.activeFilters.isEmpty {
                HStack(spacing: 8) {
                    Text("Filters may be hiding items: \(model.activeFilters.joined(separator: ", "))")
                        .font(.system(size: 11))
                        .foregroundStyle(Graphite.warning)
                    Button("Clear filters") { model.clearFilters() }
                        .controlSize(.small)
                        .help("Show everything except metadata files")
                }
            }
        }
    }

    private var filterMenus: some View {
        HStack(spacing: 8) {
            filterMenu("Created", $model.createdWindow, CreatedWindow.allCases, \.label)
            filterMenu("Modified", $model.modifiedWindow, CreatedWindow.allCases, \.label)
            filterMenu("Kind", $model.kindFilter, KindFilter.allCases, \.rawValue)
            filterMenu("Size", $model.sizePreset, SizePreset.allCases, \.rawValue)
            filterMenu("Size measured", $model.sizeBasis, SizeBasis.allCases, \.rawValue)
                .disabled(model.sizePreset == .all)
                .help("Which size the Size filter checks")
            filterMenu("Depth", $model.maxDepth, [0, 2, 3, 5], \.depthLabel)
                .help("How many folder levels below the scanned folder to list")
        }
    }

    /// A menu whose button always names the filter and its current value.
    private func filterMenu<Value: Hashable>(
        _ title: String, _ selection: Binding<Value>, _ options: [Value],
        _ text: KeyPath<Value, String>
    ) -> some View {
        Menu("\(title): \(selection.wrappedValue[keyPath: text])") {
            Picker(title, selection: selection) {
                ForEach(options, id: \.self) { Text($0[keyPath: text]).tag($0) }
            }
            .pickerStyle(.inline)
            .labelsHidden()
        }
        .fixedSize()
    }

    private var filterFields: some View {
        HStack(spacing: 12) {
            TextField("Extension", text: $model.extensionFilter)
                .textFieldStyle(.roundedBorder)
                .frame(maxWidth: 100)
            TextField("Name contains", text: $model.nameFilter)
                .textFieldStyle(.roundedBorder)
                .frame(maxWidth: 160)

            Toggle("Show metadata", isOn: $model.showMetadataJunk)
                .toggleStyle(.checkbox)
                .help("Show AppleDouble, .DS_Store, Spotlight/FSEvents data")
            Toggle("Show likely junk", isOn: $model.showLikelyJunk)
                .toggleStyle(.checkbox)
                .help("Show caches, node_modules, build output")
            Spacer()
            Text(
                model.usesSavedQueryResults
                    ? "Top \(model.displayRows.count) of \(model.filteredTotal) matching "
                    + "(saved; files under 10 MiB logical size not listed, except AppleDouble)"
                    : "Top \(model.displayRows.count) of \(model.filtered.count) matching in "
                    + "\(model.mergedRows.count) loaded"
            )
            .font(.system(size: 11, design: .monospaced))
            .foregroundStyle(.secondary)
            .monospacedDigit()
        }
    }

    var provenance: some View {
        Text(provenanceText)
            .accessibilityIdentifier("provenance")
            .font(.system(size: 11, design: .monospaced))
            .foregroundStyle(Graphite.secondary(increasedContrast: contrast == .increased))
            .lineLimit(3)
    }

    /// The size basis matters only while the Size filter is on.
    private var sizeFilterText: String {
        guard model.sizePreset != .all else { return "" }
        return " · size filter: \(model.sizeBasis.rawValue.lowercased()) \(model.sizePreset.rawValue)"
    }

    var provenanceText: String {
        if !model.hasScanned && model.status != "idle" {
            return model.status
        }
        if model.running {
            return "Scanning \(model.scanRoot)\(sizeFilterText)"
                + " · partial results stream live"
        }
        if !model.hasScanned {
            return "No scan yet · pick a folder and scan · the list is the product"
        }
        let persisted = switch model.persisted {
        case 1: "snapshot \(model.snapshotId)"
        case -1: "store error"
        default: "not persisted"
        }
        let when = model.scannedAt.map {
            $0.formatted(date: .abbreviated, time: .shortened)
        } ?? "unknown time"
        return "Scanned \(model.scanRoot) · \(when)\(sizeFilterText) · \(model.status)"
            + " · \(model.unreadable) unreadable paths · \(model.mountBoundaries) mount points"
            + " skipped · \(persisted) · created: \(model.createdWindow.label)"
            + " · metadata junk: \(model.showMetadataJunk ? "shown" : "hidden")"
            + " · likely junk: \(model.showLikelyJunk ? "shown" : "hidden")"
            + " · \(model.slowDirs) slow · \(model.skippedDirs) skipped"
    }

    var incompleteBanner: some View {
        HStack(spacing: 8) {
            Image(systemName: model.unreadable > 0 ? "lock.fill" : "xmark.circle")
                .foregroundStyle(.secondary)
            VStack(alignment: .leading, spacing: 3) {
                Text(incompleteText)
                    .font(.system(size: 12))
                ForEach(model.issueSamples, id: \.self) { sample in
                    Text("unreadable: \(sample)")
                        .font(.system(size: 10, design: .monospaced))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
                ForEach(model.skippedSamples, id: \.self) { sample in
                    Text("skipped: \(sample) (snapshot not complete)")
                        .font(.system(size: 10, design: .monospaced))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
                ForEach(model.slowSamples, id: \.self) { sample in
                    Text("slow: \(sample)")
                        .font(.system(size: 10, design: .monospaced))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
            }
            Spacer()
            Button("Open Full Disk Access Settings…") { openFDASettings() }
            Button(model.canResume ? "Resume" : "Recheck") {
                if model.canResume {
                    model.resume()
                } else {
                    model.start(root: model.scanRoot)
                }
            }
            .disabled(model.running || model.checkpointBlocked)
        }
        .padding(8)
        .background(
            reduceTransparency ? Graphite.surface : Color(nsColor: .windowBackgroundColor),
            in: RoundedRectangle(cornerRadius: 8)
        )
        .overlay(RoundedRectangle(cornerRadius: 8).stroke(.quaternary))
    }

    func openFDASettings() {
        let url = URL(
            string: "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_AllFiles"
        )
        if let url { NSWorkspace.shared.open(url) }
    }

    var incompleteText: String { Self.incompleteText(for: model) }

    /// Banner text for the states a checkpoint adds.
    static func checkpointText(for status: String) -> String? {
        switch status {
        case "failed":
            return "Scan failed: results are incomplete and cannot become a baseline."
        case "incomplete", "interrupted":
            return "Incomplete scan: results are partial and cannot become a baseline."
        case "checkpoint blocked":
            return "Checkpoint blocked: resume and a new scan of this folder stay unavailable"
                + " until the checkpoint is discarded or its owner is proven dead."
        default:
            return nil
        }
    }

    static func incompleteText(for model: ScanModel) -> String {
        if model.status.hasPrefix("wait failed") {
            return "Scan failed: final statistics are unavailable; results are incomplete"
                + " and cannot become a baseline."
        }
        if model.status.hasPrefix("cancelled") {
            return "Scan cancelled: results are partial and cannot become a baseline."
        }
        if let text = checkpointText(for: model.status) { return text }
        if model.status.hasPrefix("store error") {
            let detail: String
            if model.unreadable > 0 && model.skippedDirs > 0 {
                detail = "\(model.unreadable) paths were unreadable and"
                    + " \(model.skippedDirs) subtree(s) were skipped by you."
            } else if model.unreadable > 0 {
                detail = "\(model.unreadable) paths were unreadable (permissions or vanished);"
                    + " grant Full Disk Access in System Settings → Privacy & Security to include"
                    + " protected directories."
            } else if model.skippedDirs > 0 {
                detail = "\(model.skippedDirs) subtree(s) were skipped by you."
            } else {
                detail = "the scan cannot become a baseline."
            }
            return "Store error: results were not saved. \(detail)"
        }
        if model.skippedDirs > 0 && model.unreadable == 0 {
            return "Partial scan: \(model.skippedDirs) subtree(s) skipped by you."
                + " The snapshot is not complete and cannot become a baseline."
        }
        if model.unreadable == 0 && model.skippedDirs == 0 {
            return "Partial scan: results are incomplete and cannot become a baseline."
        }
        return "Partial scan: \(model.unreadable) paths were unreadable (permissions or vanished)."
            + " Grant Full Disk Access in System Settings → Privacy & Security to include protected"
            + " directories; nothing was silently omitted."
    }
}

private extension Int {
    var depthLabel: String { self == 0 ? "Any" : "Up to \(self) levels" }
}
