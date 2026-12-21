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

            Picker("Depth", selection: $model.maxDepth) {
                Text("Any depth").tag(0)
                Text("Depth 2").tag(2)
                Text("Depth 3").tag(3)
                Text("Depth 5").tag(5)
            }
            .labelsHidden()
            .frame(maxWidth: 120)

            Toggle("Metadata", isOn: $model.showMetadataJunk)
                .toggleStyle(.checkbox)
                .help("Show AppleDouble, .DS_Store, Spotlight/FSEvents data")
            Toggle("Likely junk", isOn: $model.showLikelyJunk)
                .toggleStyle(.checkbox)
                .help("Show caches, node_modules, build output")
            Spacer()
            Text("Top \(model.displayRows.count) of \(model.filtered.count) matching")
                .font(.system(size: 11, design: .monospaced))
                .foregroundStyle(.secondary)
                .monospacedDigit()
        }
    }

    var provenance: some View {
        Text(provenanceText)
            .font(.system(size: 11, design: .monospaced))
            .foregroundStyle(.secondary)
            .lineLimit(2)
    }

    var provenanceText: String {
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
        return "Scanned \(model.scanRoot) · size basis: \(model.sizeBasis.rawValue.lowercased())"
            + " · \(model.status) · \(model.unreadable) unreadable paths"
            + " · \(model.mountBoundaries) mount points skipped · \(persisted)"
    }

    var incompleteBanner: some View {
        HStack(spacing: 8) {
            Image(systemName: model.unreadable > 0 ? "lock.fill" : "xmark.circle")
                .foregroundStyle(.secondary)
            Text(incompleteText)
                .font(.system(size: 12))
            Spacer()
        }
        .padding(8)
        .background(Color(nsColor: .windowBackgroundColor), in: RoundedRectangle(cornerRadius: 8))
        .overlay(RoundedRectangle(cornerRadius: 8).stroke(.quaternary))
    }

    var incompleteText: String {
        if model.status.hasPrefix("cancelled") {
            return "Scan cancelled: results are partial and cannot become a baseline."
        }
        return "Partial scan: \(model.unreadable) paths were unreadable (permissions or vanished)."
            + " Grant Full Disk Access in System Settings → Privacy & Security to include protected"
            + " directories; nothing was silently omitted."
    }
}
