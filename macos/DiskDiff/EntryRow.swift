import DiskScan
import Foundation
import SwiftUI

enum JunkClass: Int32 {
    case none = 0
    case metadata = 1
    case likely = 2
}

/// One row shown in the list. Junk class and protection are computed once at
/// receive time (they are pure functions of the path), never per render.
struct EntryRow: Identifiable, Equatable {
    let path: String
    let name: String
    let kind: UInt8
    let ondisk: UInt64
    let logical: UInt64
    let birth: UInt64
    let mtime: UInt64
    let junk: JunkClass
    let protected: Bool

    var id: String { path }
    var isDir: Bool { kind == 1 }
    /// Birthtime missing: the date shown is the mtime fallback (FR-012/FR-026).
    var approximateDate: Bool { birth == 0 }
    var createdStamp: UInt64 { birth > 0 ? birth : mtime }

    var kindLabel: String {
        switch kind {
        case 1: return "Folder"
        case 2: return "Symlink"
        case 3: return "Other"
        default: return "File"
        }
    }

    init(
        path: String, kind: UInt8, ondisk: UInt64, logical: UInt64, birth: UInt64, mtime: UInt64,
        root: String
    ) {
        self.path = path
        name = (path as NSString).lastPathComponent
        self.kind = kind
        self.ondisk = ondisk
        self.logical = logical
        self.birth = birth
        self.mtime = mtime
        let rel = Self.relative(path, to: root)
        junk = rel.withCString {
            JunkClass(rawValue: diskscan_junk_class($0, Int32(kind))) ?? .none
        }
        // Lexical (no syscall) for display; the action path re-checks the
        // resolved path before any mutation.
        protected = path.withCString { diskscan_trash_denylisted_lexical($0, Int32(kind)) != 0 }
    }

    /// Path relative to the scan root, as the engine classifies junk.
    static func relative(_ path: String, to root: String) -> String {
        let base = root.hasSuffix("/") ? String(root.dropLast()) : root
        guard !base.isEmpty, path.hasPrefix(base) else { return path }
        var rel = String(path.dropFirst(base.count))
        if rel.hasPrefix("/") { rel.removeFirst() }
        return rel.isEmpty ? path : rel
    }
}

enum KindFilter: String, CaseIterable, Identifiable {
    case all = "All"
    case files = "Files"
    case folders = "Folders"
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
