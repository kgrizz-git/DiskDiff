import AppKit
@testable import DiskDiff
import SwiftUI
import XCTest

final class ListControlTests: XCTestCase {
    private func row(
        _ path: String, ondisk: UInt64 = 0, logical: UInt64 = 0, birth: UInt64 = 1, mtime: UInt64 = 1,
        kind: UInt8 = 0
    ) -> EntryRow {
        EntryRow(
            pathBytes: Array(path.utf8), kind: kind, ondisk: ondisk, logical: logical,
            birth: birth, mtime: mtime, root: "/r"
        )
    }

    private func model(_ rows: [EntryRow]) -> ScanModel {
        let model = ScanModel()
        model.createdWindow = .all
        model.rows = rows
        return model
    }

    func testEveryColumnSortsBothWays() {
        let model = model([
            row("/r/z/Alpha", ondisk: 10, logical: 1, birth: 3, mtime: 2),
            row("/r/y/beta", ondisk: 5, logical: 9, birth: 1, mtime: 3, kind: 2),
            row("/r/x/Gamma", ondisk: 7, logical: 4, birth: 2, mtime: 1, kind: 3)
        ])
        let firstClick: [SortColumn: [String]] = [
            .ondisk: ["Alpha", "Gamma", "beta"],
            .logical: ["beta", "Gamma", "Alpha"],
            .created: ["Alpha", "Gamma", "beta"],
            .modified: ["beta", "Alpha", "Gamma"],
            .name: ["Alpha", "beta", "Gamma"],
            .path: ["Gamma", "beta", "Alpha"],
            .kind: ["Alpha", "beta", "Gamma"]
        ]
        for column in SortColumn.allCases {
            model.sort = RowSort(column)
            XCTAssertEqual(model.filtered.map(\.name), firstClick[column], "\(column)")
            model.sort.order = model.sort.order == .forward ? .reverse : .forward
            XCTAssertEqual(
                model.filtered.map(\.name), firstClick[column]?.reversed(), "\(column) reversed"
            )
        }
    }

    func testUnknownValuesStayLastAndTiesUsePathOrder() {
        let model = model([
            row("/r/pending", kind: 1), row("/r/b", ondisk: 5), row("/r/a", ondisk: 5),
            row("/r/big", ondisk: 9)
        ])
        XCTAssertEqual(model.filtered.map(\.name), ["big", "a", "b", "pending"])
        model.sort.order = .forward
        XCTAssertEqual(model.filtered.map(\.name), ["a", "b", "big", "pending"])
    }

    func testNamesSortByBytesLikeTheEngine() {
        let model = model([row("/r/zebra"), row("/r/e\u{301}clair")])
        model.sort = RowSort(.name)
        XCTAssertEqual(model.filtered.first?.path, "/r/e\u{301}clair")
        model.rows = [row("/r/zebra"), row("/r/\u{e9}clair")]
        XCTAssertEqual(model.filtered.first?.path, "/r/zebra")
    }

    func testClearFiltersShowsEverythingAndKeepsTheSort() {
        let model = ScanModel()
        XCTAssertEqual(model.activeFilters, ["Created"], "the launch view shows recent items only")
        model.rows = [row("/r/old"), row("/r/node_modules/x"), row("/r/.DS_Store")]
        model.modifiedWindow = .day
        model.kindFilter = .folders
        model.sizePreset = .gb1
        model.maxDepth = 2
        model.extensionFilter = "txt"
        model.nameFilter = "q"
        model.showLikelyJunk = false
        model.showMetadataJunk = true
        model.sort = RowSort(.name)
        XCTAssertEqual(model.activeFilters.count, 8)
        XCTAssertTrue(model.filtered.isEmpty)

        model.clearFilters()
        XCTAssertTrue(model.activeFilters.isEmpty)
        XCTAssertFalse(model.showMetadataJunk)
        XCTAssertEqual(model.filtered.map(\.name), ["old", "x"], "metadata stays hidden")
        XCTAssertEqual(model.sort, RowSort(.name))
    }

    func testLiveRowsRefreshAfterEveryChange() {
        let model = model([row("/r/b", ondisk: 2), row("/r/a", ondisk: 1)])
        XCTAssertEqual(model.filtered.map(\.name), ["b", "a"])
        model.rows.append(row("/r/c", ondisk: 3))
        XCTAssertEqual(model.filtered.map(\.name), ["c", "b", "a"])
        model.nameFilter = "c"
        XCTAssertEqual(model.filtered.map(\.name), ["c"])
        XCTAssertFalse(model.loadedRowsAreCapped)
    }

    func testStatusNamesTheSizeBasisOnlyWhileFilteringBySize() {
        let model = model([])
        model.hasScanned = true
        model.sizeBasis = .logical
        XCTAssertFalse(ContentView(model: model).provenanceText.contains("logical"))
        model.sizePreset = .gb1
        XCTAssertTrue(ContentView(model: model).provenanceText.contains("size filter: logical > 1 GB"))
    }

    func testEqualSortKeysFallBackToPathOrder() {
        let later = row("/r/b", ondisk: 10)
        let earlier = row("/r/a", ondisk: 10)
        let sort = RowSort(.ondisk)
        XCTAssertEqual(sort.compare(earlier, later), .orderedAscending)
        XCTAssertEqual(sort.compare(later, earlier), .orderedDescending)
        XCTAssertEqual(sort.sorted([later, earlier]).map(\.name), ["a", "b"])
        let reverse = RowSort(.ondisk, order: .forward)
        XCTAssertEqual(reverse.sorted([later, earlier]).map(\.name), ["a", "b"])
    }

    func testSortingAFullListIsQuick() {
        let rows = (0 ..< 40000).map { row("/r/folder/Some File Name \($0 * 7919 % 40000).dat") }
        let started = Date()
        XCTAssertEqual(RowSort(.name).sorted(rows).count, 40000)
        let elapsed = Date().timeIntervalSince(started)
        XCTAssertLessThan(elapsed, 5, "generous: CI machines run unoptimized builds")
    }

    private func tables(in view: NSView) -> [NSTableView] {
        (view as? NSTableView).map { [$0] } ?? view.subviews.flatMap(tables)
    }

    /// Sorts through the real table header, the way a click does.
    func testColumnHeadersDriveTheSort() throws {
        let now = UInt64(Date().timeIntervalSince1970 * 1_000_000_000)
        let model = model([
            row(
                "/r/Movies/holiday.mov",
                ondisk: 4_000_000_000,
                logical: 4_100_000_000,
                birth: now,
                mtime: now
            ),
            row("/r/archive.zip", ondisk: 900_000_000, logical: 2_000_000, birth: now, mtime: now)
        ])
        model.nameFilter = "i"
        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 1080, height: 700), styleMask: [.titled],
            backing: .buffered, defer: false
        )
        window.isReleasedWhenClosed = false
        let host = NSHostingView(rootView: ContentView(model: model))
        window.contentView = host
        host.layoutSubtreeIfNeeded()
        RunLoop.main.run(until: Date().addingTimeInterval(0.5))
        XCTAssertLessThanOrEqual(host.fittingSize.width, 1080, "controls fit the minimum window")

        let table = try XCTUnwrap(tables(in: host).first)
        func click(_ title: String) throws {
            let column = try XCTUnwrap(table.tableColumns.first { $0.title == title })
            let prototype = try XCTUnwrap(column.sortDescriptorPrototype, title)
            let current = table.sortDescriptors.first
            let next = current?.key == prototype.key
                ? current?.reversedSortDescriptor as? NSSortDescriptor : prototype
            table.sortDescriptors = try [XCTUnwrap(next)]
            RunLoop.main.run(until: Date().addingTimeInterval(0.2))
        }
        try click("Name")
        XCTAssertEqual(model.sort, RowSort(.name, order: .forward))
        try click("Name")
        XCTAssertEqual(model.sort, RowSort(.name, order: .reverse))
        try click("Logical")
        XCTAssertEqual(model.sort, RowSort(.logical, order: .reverse))

        let image = try XCTUnwrap(host.bitmapImageRepForCachingDisplay(in: host.bounds))
        host.cacheDisplay(in: host.bounds, to: image)
        let shot = try XCTAttachment(data: XCTUnwrap(image.representation(using: .png, properties: [:])))
        shot.name = "list-controls"
        shot.lifetime = .keepAlways
        add(shot)
    }
}
