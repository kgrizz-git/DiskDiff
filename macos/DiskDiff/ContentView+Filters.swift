import DiskScan
import SwiftUI

extension ContentView {
    var filters: some View {
        HStack(spacing: 12) {
            Picker("Created", selection: $model.createdWindow) {
                ForEach(CreatedWindow.allCases) { window in
                    Text(window.label).tag(window)
                }
            }
            .labelsHidden()
            .frame(maxWidth: 170)

            Picker("Modified", selection: $model.modifiedWindow) {
                ForEach(CreatedWindow.allCases) { window in
                    Text(window.label).tag(window)
                }
            }
            .labelsHidden()
            .frame(maxWidth: 150)

            Picker("Kind", selection: $model.kindFilter) {
                ForEach(KindFilter.allCases) { Text($0.rawValue).tag($0) }
            }
            .labelsHidden()
            .frame(maxWidth: 120)

            Picker("Size basis", selection: $model.sizeBasis) {
                ForEach(SizeBasis.allCases) { Text($0.rawValue).tag($0) }
            }
            .labelsHidden()
            .frame(maxWidth: 130)

            Picker("Size", selection: $model.sizePreset) {
                ForEach(SizePreset.allCases) { Text($0.rawValue).tag($0) }
            }
            .labelsHidden()
            .frame(maxWidth: 130)

            Picker("Sort", selection: $model.sortOrder) {
                ForEach(SortOrder.allCases) { Text($0.rawValue).tag($0) }
            }
            .labelsHidden()
            .frame(maxWidth: 100)

            Picker("Depth", selection: $model.maxDepth) {
                Text("Any depth").tag(0)
                Text("Depth 2").tag(2)
                Text("Depth 3").tag(3)
                Text("Depth 5").tag(5)
            }
            .labelsHidden()
            .frame(maxWidth: 120)

            TextField("ext", text: $model.extensionFilter)
                .textFieldStyle(.roundedBorder)
                .frame(maxWidth: 70)
            TextField("name", text: $model.nameFilter)
                .textFieldStyle(.roundedBorder)
                .frame(maxWidth: 100)

            Toggle("Metadata", isOn: $model.showMetadataJunk)
                .toggleStyle(.checkbox)
                .help("Show AppleDouble, .DS_Store, Spotlight/FSEvents data")
            Toggle("Likely junk", isOn: $model.showLikelyJunk)
                .toggleStyle(.checkbox)
                .help("Show caches, node_modules, build output")
            Spacer()
            Text(
                model.usesSavedQueryResults
                    ? "Top \(model.displayRows.count) of \(model.filteredTotal) matching (saved results)"
                    : "Top \(model.displayRows.count) of \(model.filtered.count) matching in "
                    + "\(model.mergedRows.count) loaded (cap \(ScanModel.rowCap))"
            )
            .font(.system(size: 11, design: .monospaced))
            .foregroundStyle(.secondary)
            .monospacedDigit()
        }
    }

    var provenance: some View {
        Text(provenanceText)
            .font(.system(size: 11, design: .monospaced))
            .foregroundStyle(Graphite.secondary(increasedContrast: contrast == .increased))
            .lineLimit(3)
    }

    var provenanceText: String {
        if !model.hasScanned && model.status != "idle" {
            return model.status
        }
        if model.running {
            return "Scanning \(model.scanRoot) · size basis: \(model.sizeBasis.rawValue.lowercased())"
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
        return "Scanned \(model.scanRoot) · \(when) · size basis: "
            + "\(model.sizeBasis.rawValue.lowercased()) · \(model.status)"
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
            Button("Recheck") { model.start(root: model.scanRoot) }
                .disabled(model.running)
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

    static func incompleteText(for model: ScanModel) -> String {
        if model.status.hasPrefix("wait failed") {
            return "Scan failed: final statistics are unavailable; results are incomplete"
                + " and cannot become a baseline."
        }
        if model.status.hasPrefix("cancelled") {
            return "Scan cancelled: results are partial and cannot become a baseline."
        }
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
