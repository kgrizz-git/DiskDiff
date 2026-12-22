import SwiftUI

@main
struct DiskDiffApp: App {
    var body: some Scene {
        WindowGroup {
            ContentView()
                .task {
                    // Never block launch on a subprocess.
                    await Task.detached(priority: .utility) {
                        ScanModel.refreshTimeMachineDestinations()
                    }.value
                }
        }
    }
}
