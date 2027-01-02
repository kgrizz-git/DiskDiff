import DiskScan
import SwiftUI

extension ContentView {
    var results: some View {
        Table(model.displayRows, selection: $selection, sortOrder: columnSort) {
            TableColumn("Name", sortUsing: RowSort(.name)) { row in
                HStack(spacing: 6) {
                    Image(systemName: row.isDir ? "folder" : "doc")
                        .foregroundStyle(.secondary)
                    Text(row.name).lineLimit(1).truncationMode(.middle)
                    if row.protected {
                        Image(systemName: "lock.fill")
                            .font(.system(size: 9))
                            .foregroundStyle(.secondary)
                            .accessibilityLabel("Protected from deletion")
                    }
                }
            }
            .width(min: 200)
            TableColumn("On disk", sortUsing: RowSort(.ondisk)) { row in
                Text(row.sizeText(.ondisk))
                    .font(.system(size: 12, weight: .medium, design: .monospaced))
                    .frame(width: 112, alignment: .trailing)
                    .monospacedDigit()
                    .help(row.sizeHelp)
                    .accessibilityLabel(row.sizeAccessibilityText(.ondisk))
            }
            .width(120)
            TableColumn("Logical", sortUsing: RowSort(.logical)) { row in
                Text(row.sizeText(.logical))
                    .font(.system(size: 12, design: .monospaced))
                    .frame(width: 96, alignment: .trailing)
                    .monospacedDigit()
                    .help(row.sizeHelp)
                    .accessibilityLabel(row.sizeAccessibilityText(.logical))
            }
            .width(104)
            TableColumn("Created", sortUsing: RowSort(.created)) { row in
                Text((row.approximateDate ? "~ " : "") + dateText(row.createdStamp))
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(.secondary)
                    .help(row.approximateDate ? "Birthtime unavailable: approximate (mtime)" : "")
            }
            .width(150)
            TableColumn("Modified", sortUsing: RowSort(.modified)) { row in
                Text(dateText(row.mtime))
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(.secondary)
            }
            .width(150)
            TableColumn("Kind", sortUsing: RowSort(.kind)) { row in
                Text(row.kindLabel)
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(.secondary)
            }
            .width(70)
            TableColumn("Path", sortUsing: RowSort(.path)) { row in
                Text(row.path).lineLimit(1).truncationMode(.middle)
            }
            .width(min: 180)
        }
        .environment(\.defaultMinListRowHeight, 30)
        .onDeleteCommand { model.trash(selection: selection) }
    }

    /// The clicked header is the only sort key; ties fall back to path order.
    private var columnSort: Binding<[RowSort]> {
        Binding(
            get: { [model.sort] },
            set: { if let first = $0.first { model.sort = first } }
        )
    }

    var footer: some View {
        HStack(spacing: 14) {
            Button(role: .destructive) {
                model.trash(selection: selection)
            } label: {
                Label("Move to Trash…", systemImage: "trash")
            }
            .disabled(selection.isEmpty || model.running)

            Button {
                model.skipSelection(selection)
            } label: {
                Label("Skip", systemImage: "forward")
            }
            .disabled(selection.isEmpty || !model.isScanning || !model.selectionHasDirectory(selection))

            Button {
                revealSelection()
            } label: {
                Label("Reveal", systemImage: "folder")
            }
            .disabled(selection.isEmpty)

            Button {
                copySelection()
            } label: {
                Label("Copy Path", systemImage: "doc.on.doc")
            }
            .disabled(selection.isEmpty)

            Spacer()

            ForEach(statLabels, id: \.0) { label, value in
                Text("\(label) \(value)")
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(.secondary)
                    .monospacedDigit()
                    .help(statHelp[label] ?? "")
            }
        }
    }

    /// Per-number Explain (FR-036): every figure states its formula/basis.
    var statHelp: [String: String] {
        [
            "entries": "Every filesystem entry streamed (raw progress; includes metadata files).",
            "files": "Regular files only; directories, symlinks and other kinds excluded.",
            "folders": "Directories, including mount points (not descended).",
            "logical": "Sum of st_size; inspectable per row.",
            "on disk": "Physical footprint: st_blocks × 512 (bulk DATAALLOCSIZE on exFAT); "
                + "hardlinks once and APFS clone groups once.",
            "time": "Wall time of the last scan."
        ]
    }

    var statLabels: [(String, String)] {
        if model.running {
            // Only the streamed entry count is live; final statistics arrive
            // when the scan finishes, so never show zero bytes beside it.
            return [
                ("entries", "\(model.entries)"),
                ("files", "—"),
                ("folders", "—"),
                ("logical", "—"),
                ("on disk", "—"),
                ("time", "—")
            ]
        }
        return [
            ("entries", "\(model.entries)"),
            ("files", model.fileCountUnknown ? "—" : "\(model.files)"),
            ("folders", "\(model.dirs)"),
            ("logical", ByteFormat.string(model.logical)),
            ("on disk", ByteFormat.string(model.ondisk)),
            ("time", "\(model.durationMS) ms")
        ]
    }

    var explain: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("How these numbers are made").font(.headline)
            Group {
                Text("On-disk size: bulk DATAALLOCSIZE; the lstat fallback uses st_blocks")
                Text("  × 512 (unreliable on exFAT). Logical size is always available.")
                Text("Folder sizes add up everything inside, including hidden junk, and")
                Text("  appear when the scan ends. ≥ marks folders with uncounted contents.")
                Text("Hardlink and clone groups count once per folder, so sibling folders")
                Text("  can add up to more than their parent. The logical total in the")
                Text("  footer counts every path instead.")
                Text("Online-only (dataless) files count no local bytes.")
                Text("Aggregation floor: 10 MiB. Smaller files roll up per folder/month/kind;")
                Text("  rollup rows cannot answer arbitrary per-file queries.")
                Text("Retention: newest 2 full snapshots + a rollup-only tail capped at 3.")
                Text("AppleDouble, .DS_Store, Spotlight and FSEvents data are metadata junk,")
                Text("  hidden by default and revealed with Show metadata.")
                Text("Likely junk (caches, node_modules, build output) is shown in lists by")
                Text("  default and hidden in aggregate views (FR-031).")
                Text("Hardlinked inodes count once in the physical total; APFS clones")
                Text("  dedupe by clone-ID. The du gate compares a per-path sum instead.")
                Text("Dates marked ~ are approximate (mtime fallback, birthtime missing).")
                Text("A scan is partial if any directory or entry was unreadable; mount")
                Text("  points are skipped while APFS firmlinks stay in the same tree.")
            }
            .font(.system(size: 11, design: .monospaced))
            .foregroundStyle(.secondary)
        }
        .padding(12)
        .frame(maxWidth: 460)
    }

    func dateText(_ nanoseconds: UInt64) -> String {
        guard nanoseconds > 0 else { return "unknown" }
        return Date(timeIntervalSince1970: TimeInterval(nanoseconds) / 1_000_000_000)
            .formatted(date: .abbreviated, time: .shortened)
    }

    func selectedRows() -> [EntryRow] {
        model.knownRows.filter { selection.contains($0.id) }
    }

    func selectedPaths() -> [String] {
        selectedRows().map(\.path)
    }

    func revealSelection() {
        // FR-041: operate on the selected path; never follow symlinks here.
        let urls = selectedRows().map(\.fileURL)
        guard !urls.isEmpty else { return }
        NSWorkspace.shared.activateFileViewerSelecting(urls)
    }

    func copySelection() {
        let rows = selectedRows()
        guard !rows.isEmpty else { return }
        // Non-UTF-8 names have no text form: copy their file URL instead of
        // the hexadecimal display fallback.
        let text = rows.map { $0.utf8PathString ?? $0.fileURL.absoluteString }
            .joined(separator: "\n")
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
    }

    func chooseFolder() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = false
        if panel.runModal() == .OK, let url = panel.url {
            folder = url.path
            model.showCheckpoint(for: folder)
        }
    }
}
