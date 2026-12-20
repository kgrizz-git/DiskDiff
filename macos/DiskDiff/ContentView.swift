import DiskScan
import SwiftUI

struct ContentView: View {
    @StateObject private var model = ScanModel()
    @State private var folder = NSHomeDirectory()

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("DiskDiff")
                .font(.system(size: 28, weight: .bold, design: .rounded))
            Text(String(cString: diskscan_version()))
                .font(.system(size: 11, design: .monospaced))
                .foregroundStyle(.secondary)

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

            Grid(alignment: .leading, horizontalSpacing: 18, verticalSpacing: 6) {
                GridRow { Text("Entries"); Text("\(model.entries)").monospacedDigit() }
                GridRow { Text("Files"); Text("\(model.files)").monospacedDigit() }
                GridRow { Text("Folders"); Text("\(model.dirs)").monospacedDigit() }
                GridRow { Text("Logical"); Text(byteString(model.logical)).monospacedDigit() }
                GridRow { Text("On disk"); Text(byteString(model.ondisk)).monospacedDigit() }
                GridRow { Text("Duration"); Text("\(model.durationMS) ms").monospacedDigit() }
            }
            .font(.system(size: 12, design: .monospaced))

            Text(model.status)
                .font(.system(size: 11, design: .monospaced))
                .foregroundStyle(.secondary)

            Spacer()
        }
        .padding(20)
        .frame(minWidth: 620, minHeight: 320)
    }

    private func chooseFolder() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = false
        if panel.runModal() == .OK, let url = panel.url {
            folder = url.path
        }
    }

    private func byteString(_ bytes: UInt64) -> String {
        ByteCountFormatter.string(fromByteCount: Int64(bytes), countStyle: .file)
    }
}
