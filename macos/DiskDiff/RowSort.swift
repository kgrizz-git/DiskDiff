import Foundation

/// Sortable list columns; raw values are the engine's `sort_order` codes.
enum SortColumn: Int32, CaseIterable {
    case created = 1
    case modified = 2
    case ondisk = 3
    case logical = 4
    case name = 5
    case path = 6
    case kind = 7
}

/// The list order, set by clicking a column header. Live rows are ordered
/// here and saved results by the engine, using the same rules.
struct RowSort: SortComparator {
    typealias Compared = EntryRow

    let column: SortColumn
    var order: SortOrder

    /// Sizes and dates start with the largest or newest; text starts at A.
    init(_ column: SortColumn, order: SortOrder? = nil) {
        self.column = column
        self.order = order ?? ([.name, .path, .kind].contains(column) ? .forward : .reverse)
    }

    private enum Key {
        case unknown
        case number(UInt64)
        case text([UInt8])
    }

    private func key(_ row: EntryRow) -> Key {
        switch column {
        case .created: row.createdStamp > 0 ? .number(row.createdStamp) : .unknown
        case .modified: row.mtime > 0 ? .number(row.mtime) : .unknown
        case .ondisk: row.sizeKnown ? .number(row.ondisk) : .unknown
        case .logical: row.sizeKnown ? .number(row.logical) : .unknown
        case .name: .text(Array(row.name.lowercased().utf8))
        case .path: .text(row.pathBytes)
        case .kind: .number(UInt64(row.kind))
        }
    }

    /// Negative when `lhs` sorts first. memcmp, because comparing arrays element
    /// by element makes sorting a full list about ten times slower.
    private static func byteOrder(_ lhs: [UInt8], _ rhs: [UInt8]) -> Int {
        let order = memcmp(lhs, rhs, min(lhs.count, rhs.count))
        return order == 0 ? lhs.count - rhs.count : Int(order)
    }

    /// Unknown values come last in both directions.
    private func compareKeys(_ lhs: Key, _ rhs: Key) -> ComparisonResult {
        let ascending: Bool
        switch (lhs, rhs) {
        case (.unknown, .unknown): return .orderedSame
        case (.unknown, _): return .orderedDescending
        case (_, .unknown): return .orderedAscending
        case let (.number(left), .number(right)):
            if left == right { return .orderedSame }
            ascending = left < right
        case let (.text(left), .text(right)):
            // Bytes, like the engine: String order treats é and e + ´ as equal.
            let bytes = Self.byteOrder(left, right)
            if bytes == 0 { return .orderedSame }
            ascending = bytes < 0
        default: return .orderedSame
        }
        return ascending == (order == .forward) ? .orderedAscending : .orderedDescending
    }

    /// Equal keys fall back to ascending path order, matching `sorted(_:)`.
    func compare(_ lhs: EntryRow, _ rhs: EntryRow) -> ComparisonResult {
        switch compareKeys(key(lhs), key(rhs)) {
        case .orderedSame:
            let bytes = Self.byteOrder(lhs.pathBytes, rhs.pathBytes)
            if bytes == 0 { return .orderedSame }
            return bytes < 0 ? .orderedAscending : .orderedDescending
        case let order:
            return order
        }
    }

    /// Keys are built once per row; equal keys fall back to path order.
    func sorted(_ rows: [EntryRow]) -> [EntryRow] {
        rows.map { (key: key($0), row: $0) }.sorted {
            switch compareKeys($0.key, $1.key) {
            case .orderedAscending: true
            case .orderedDescending: false
            case .orderedSame: Self.byteOrder($0.row.pathBytes, $1.row.pathBytes) < 0
            }
        }.map(\.row)
    }
}
