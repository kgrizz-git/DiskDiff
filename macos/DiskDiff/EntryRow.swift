import DiskScan
import Foundation

enum JunkClass: Int32 {
    case none = 0
    case metadata = 1
    case likely = 2
}

/// What a folder row's sizes mean (`DiskEntry.folder_size`).
enum FolderSize: UInt8 {
    /// Not computed yet (the scan is still running), or not a folder.
    case unknown = 0
    case total = 1
    /// Something below was unreadable, skipped, private or not reached.
    case atLeast = 2
}

/// One row shown in the list.
///
/// Identity is the raw path bytes (hex), never the lossy display string:
/// exFAT/HFS+ allow non-UTF-8 names that would otherwise collapse into one
/// id and could trash the wrong file. Filesystem actions use the raw bytes
/// through `fileURL`.
struct EntryRow: Identifiable, Equatable {
    let pathBytes: [UInt8]
    /// Lossy display form (never used for identity or filesystem actions).
    let path: String
    let name: String
    let kind: UInt8
    /// Folders: descendant totals, meaningful unless `folderSize` is unknown.
    private(set) var ondisk: UInt64
    private(set) var logical: UInt64
    private(set) var folderSize: FolderSize
    /// The scanned size includes hardlinked or cloned content.
    let shared: Bool
    let birth: UInt64
    let mtime: UInt64
    let junk: JunkClass
    let protected: Bool
    let id: String

    var isDir: Bool { kind == 1 }
    /// Birthtime missing: the shown date is the mtime fallback (FR-012/FR-026).
    var approximateDate: Bool { birth == 0 }
    var createdStamp: UInt64 { birth > 0 ? birth : mtime }

    /// False only for folders whose totals have not arrived yet.
    var sizeKnown: Bool { !isDir || folderSize != .unknown }

    /// A folder's streamed zero is never shown as its size.
    func sizeText(_ basis: SizeBasis) -> String {
        guard sizeKnown else { return "—" }
        let text = ByteFormat.string(basis.value(self))
        return folderSize == .atLeast ? "≥ \(text)" : text
    }

    func sizeAccessibilityText(_ basis: SizeBasis) -> String {
        guard sizeKnown else { return "Folder size not computed yet" }
        let text = ByteFormat.string(basis.value(self))
        return folderSize == .atLeast ? "At least \(text)" : text
    }

    var sizeHelp: String {
        guard isDir else { return "" }
        switch folderSize {
        case .unknown: return "Folder sizes appear when the scan ends"
        case .total: return "Includes everything inside this folder"
        case .atLeast: return "At least this much: some contents could not be counted"
        }
    }

    /// Take a removed descendant out of this folder's totals. Shared content
    /// may still exist elsewhere in the folder, leaving a lower bound.
    mutating func subtract(_ removed: RemovedItem) {
        guard isDir, folderSize != .unknown else { return }
        ondisk -= min(ondisk, removed.ondisk)
        logical -= min(logical, removed.logical)
        if removed.shared { folderSize = .atLeast }
    }

    /// True when `other` lies strictly below this path.
    func contains(_ other: EntryRow) -> Bool {
        other.pathBytes.count > pathBytes.count
            && other.pathBytes.starts(with: pathBytes)
            && other.pathBytes[pathBytes.count] == UInt8(ascii: "/")
    }

    var kindLabel: String {
        switch kind {
        case 1: return "Folder"
        case 2: return "Symlink"
        case 3: return "Other"
        default: return "File"
        }
    }

    /// Non-nil only when the raw bytes are valid UTF-8 (the engine's C ABI
    /// takes UTF-8 strings for path arguments).
    var utf8PathString: String? {
        String(bytes: pathBytes, encoding: .utf8)
    }

    /// Audit-log spelling: UTF-8 when possible, otherwise `hex:<lowercase hex
    /// of the raw path bytes>` (explicit, lossless encoding).
    var auditPath: String { utf8PathString ?? "hex:\(id)" }

    /// The real filesystem URL, built from the raw bytes.
    var fileURL: URL {
        Self.withCString(pathBytes) { chars in
            URL(fileURLWithFileSystemRepresentation: chars, isDirectory: isDir, relativeTo: nil)
        }
    }

    init(
        pathBytes: [UInt8], kind: UInt8, ondisk: UInt64, logical: UInt64, birth: UInt64,
        mtime: UInt64, root: String, folderSize: FolderSize = .unknown, shared: Bool = false
    ) {
        self.pathBytes = pathBytes
        path = Self.display(pathBytes)
        name = Self.lastComponent(pathBytes)
        self.kind = kind
        self.ondisk = ondisk
        self.logical = logical
        self.folderSize = folderSize
        self.shared = shared
        self.birth = birth
        self.mtime = mtime
        id = pathBytes.map { String(format: "%02x", $0) }.joined()
        let rel = Self.relative(pathBytes, to: [UInt8](root.utf8))
        junk = Self.withCString(rel) {
            JunkClass(rawValue: diskscan_junk_class($0, Int32(kind))) ?? .none
        }
        protected = Self.withCString(pathBytes) {
            diskscan_trash_denylisted_lexical($0, Int32(kind)) != 0
        }
    }

    /// UTF-8 when possible, hex otherwise (never silently identical for
    /// distinct raw names).
    static func display(_ bytes: [UInt8]) -> String {
        String(bytes: bytes, encoding: .utf8) ?? bytes.map { String(format: "%02x", $0) }.joined()
    }

    static func withCString<T>(_ bytes: [UInt8], _ body: (UnsafePointer<CChar>) -> T) -> T {
        var terminated = bytes
        terminated.append(0)
        return terminated.withUnsafeBufferPointer { buf in
            // The buffer always has at least the appended NUL.
            // swiftlint:disable:next force_unwrapping
            buf.baseAddress!.withMemoryRebound(to: CChar.self, capacity: buf.count) { chars in
                body(chars)
            }
        }
    }

    static func lastComponent(_ bytes: [UInt8]) -> String {
        let trimmed = bytes.last == UInt8(ascii: "/") ? bytes.dropLast() : bytes[...]
        let start = trimmed.lastIndex(of: UInt8(ascii: "/")).map { $0 + 1 } ?? trimmed.startIndex
        return display(Array(trimmed[start...]))
    }

    /// Path relative to the scan root, as the engine classifies junk.
    static func relative(_ path: [UInt8], to root: [UInt8]) -> [UInt8] {
        let base = root.last == UInt8(ascii: "/") ? root.dropLast() : root[...]
        guard !base.isEmpty, path.count >= base.count, path.starts(with: base) else { return path }
        if path.count > base.count, path[base.count] != UInt8(ascii: "/") { return path }
        var rel = path.dropFirst(base.count)
        if rel.first == UInt8(ascii: "/") { rel = rel.dropFirst() }
        return rel.isEmpty ? path : Array(rel)
    }
}

extension EntryRow {
    /// `DiskEntry.folder_size` bit: the folder's total includes shared content.
    private static let folderShared: UInt8 = 4

    /// Copy one engine record; nil without a path.
    init?(_ record: DiskEntry, root: String) {
        guard let rawPath = record.path else { return nil }
        let isDir = record.kind == 1
        self.init(
            pathBytes: Array(UnsafeRawBufferPointer(start: rawPath, count: Int(record.path_len))),
            kind: record.kind,
            ondisk: record.size_ondisk,
            logical: record.size_logical,
            birth: record.birth_unix_ns,
            mtime: record.mtime_unix_ns,
            root: root,
            folderSize: FolderSize(rawValue: record.folder_size & ~Self.folderShared) ?? .unknown,
            shared: isDir
                ? record.folder_size & Self.folderShared != 0
                : record.kind == 0 && (record.nlink > 1 || record.clone_id != 0)
        )
    }
}

enum KindFilter: String, CaseIterable, Identifiable {
    case all = "All"
    case files = "Files"
    case folders = "Folders"
    var id: String { rawValue }
}

enum SortOrder: String, CaseIterable, Identifiable {
    case size = "Size"
    case created = "Created"
    case modified = "Modified"
    var id: String { rawValue }
}

enum SizeBasis: String, CaseIterable, Identifiable {
    case ondisk = "On disk"
    case logical = "Logical"
    var id: String { rawValue }
    func value(_ row: EntryRow) -> UInt64 { self == .ondisk ? row.ondisk : row.logical }
}

enum SizePreset: String, CaseIterable, Identifiable {
    case all = "Any size"
    case mb100 = "> 100 MB"
    case gb1 = "> 1 GB"
    case gb10 = "> 10 GB"
    var id: String { rawValue }
    var floor: UInt64 {
        switch self {
        case .all: return 0
        case .mb100: return 100_000_000
        case .gb1: return 1_000_000_000
        case .gb10: return 10_000_000_000
        }
    }
}

enum CreatedWindow: Int, CaseIterable, Identifiable {
    case all = 0
    case day = 1
    case week = 7
    case month = 30
    case quarter = 90
    var id: Int { rawValue }
    var label: String {
        switch self {
        case .all: return "Any time"
        case .day: return "Last 24 hours"
        case .week: return "Last 7 days"
        case .month: return "Last 30 days"
        case .quarter: return "Last 90 days"
        }
    }
}
