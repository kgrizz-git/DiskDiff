import SwiftUI

@main
struct DiskDiffApp: App {
    var body: some Scene {
        WindowGroup {
            ContentView()
                .task { ScanModel.refreshTimeMachineDestinations() }
        }
    }
}
