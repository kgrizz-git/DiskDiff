import DiskScan
import SwiftUI

/// Graphite Instrument scan-state surfaces (Phase 1A): the list row is the
/// product, every number carries provenance, and metadata is neutral.
struct ContentView: View {
    @StateObject var model: ScanModel
    @State var folder = NSHomeDirectory()
    @State var selection = Set<String>()
    @State var showExplain = false
    @Environment(\.accessibilityReduceMotion) var reduceMotion
    @Environment(\.accessibilityReduceTransparency) var reduceTransparency
    @Environment(\.colorSchemeContrast) var contrast

    init(model: ScanModel = ScanModel()) {
        _model = StateObject(wrappedValue: model)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            header
            controls
            whatsNew
            filters
            provenance
            if showsIncompleteBanner {
                incompleteBanner
            }
            results
            footer
        }
        .padding(14)
        .frame(minWidth: 1080, minHeight: 700)
        .background(Graphite.background)
        .foregroundStyle(Graphite.primaryText)
        .preferredColorScheme(.dark)
        .animation(reduceMotion ? nil : .easeInOut(duration: 0.15), value: model.entries)
        .transaction { if reduceMotion { $0.disablesAnimations = true } }
        .alert(
            "Notice",
            isPresented: Binding(
                get: { model.trashMessage != nil },
                set: { if !$0 { model.trashMessage = nil } }
            )
        ) {
            Button("OK") { model.trashMessage = nil }
        } message: {
            Text(model.trashMessage ?? "")
        }
    }

    private var showsIncompleteBanner: Bool {
        guard model.hasScanned, !model.running else { return false }
        return model.status == "partial" || model.status == "cancelled"
            || model.status.hasPrefix("wait failed")
            || model.status.hasPrefix("store error")
            || model.unreadable > 0 || model.skippedDirs > 0
    }

    private var header: some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Text("DiskDiff")
                .font(.system(size: 26, weight: .bold, design: .rounded))
            Text(String(cString: diskscan_version()))
                .font(.system(size: 11, design: .monospaced))
                .foregroundStyle(.secondary)
            Spacer()
            Button {
                showExplain.toggle()
            } label: {
                Label("Explain", systemImage: "info.circle")
            }
            .popover(isPresented: $showExplain, arrowEdge: .bottom) {
                explain
            }
        }
    }

    private var controls: some View {
        HStack(spacing: 8) {
            TextField("Folder to scan", text: $folder)
                .textFieldStyle(.roundedBorder)
            Button("Choose…") { chooseFolder() }
            Button(model.running ? "Cancel" : "Scan") {
                if model.running {
                    model.cancel()
                } else {
                    model.start(root: folder)
                }
            }
            .keyboardShortcut(.defaultAction)
        }
    }

    private var whatsNew: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Text("What's new")
                .font(.system(size: 15, weight: .semibold))
            Text(createdPill)
                .font(.system(size: 11, weight: .medium, design: .monospaced))
                .foregroundStyle(.secondary)
            Spacer()
        }
    }

    private var createdPill: String {
        "Created · \(model.createdWindow.label) ▾"
    }
}
