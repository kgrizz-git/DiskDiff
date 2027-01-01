import AppKit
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
            if Self.showsIncompleteBanner(for: model) {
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

    static func showsIncompleteBanner(for model: ScanModel) -> Bool {
        guard model.hasScanned, !model.running else { return false }
        // A refused resume or scan replaces the status, but the checkpoint
        // still holds an incomplete result.
        return model.canResume || model.checkpointBlocked
            || model.status == "partial" || model.status == "cancelled"
            || model.status == "failed" || model.status == "incomplete"
            || model.status == "interrupted" || model.status == "checkpoint blocked"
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
                .onSubmit { model.showCheckpoint(for: folder) }
                .accessibilityIdentifier("folderField")
            Button("Choose…") { chooseFolder() }
            Button(model.running ? "Cancel" : (model.canResume ? "New scan" : "Scan")) {
                if model.running {
                    model.cancel()
                } else {
                    model.start(root: folder)
                }
            }
            .keyboardShortcut(.defaultAction)
            .accessibilityIdentifier("scanButton")
            // Only the blocked checkpoint's own folder is refused.
            .disabled(!model.running && model.checkpointBlocked && folder == model.scanRoot)
            if model.canResume && !model.running {
                Button("Resume") { model.resume() }
                    .accessibilityIdentifier("resumeButton")
            }
            if model.checkpointBlocked && !model.running {
                Button("Check again") { model.showCheckpoint(for: model.scanRoot) }
                    .help("See whether the scan that owns this checkpoint has ended")
                    .accessibilityIdentifier("checkAgainButton")
                Button("Discard checkpoint") { model.discardBlockedCheckpoint() }
                    .accessibilityIdentifier("discardButton")
            }
        }
        .task {
            model.confirmDiscard = { root in
                Self.confirmDiscard(root: root)
            }
            let typed = folder
            await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
                model.restoreLatestCheckpoint { continuation.resume() }
            }
            // Keep a folder the user typed while the checkpoint was loading.
            if folder == typed, model.hasScanned, !model.scanRoot.isEmpty {
                folder = model.scanRoot
            }
        }
    }

    /// Ask before discarding a checkpoint whose owner cannot be proven dead.
    static func confirmDiscard(root: String) -> Bool {
        let alert = NSAlert()
        alert.messageText = "Discard the incomplete scan?"
        alert.informativeText = "The partial result for \(root) will be removed."
        alert.addButton(withTitle: "Discard")
        alert.addButton(withTitle: "Cancel")
        return alert.runModal() == .alertFirstButtonReturn
    }

    private var whatsNew: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Text(model.createdWindow == .all ? "All items" : "What's new")
                .font(.system(size: 15, weight: .semibold))
            Spacer()
        }
    }
}
