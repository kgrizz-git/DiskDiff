import SwiftUI

@main
struct DiskDiffApp: App {
    init() {
        #if DEBUG
            // UI tests run the real app against a disposable database.
            if let store = ProcessInfo.processInfo.environment["DISKDIFF_STORE"] {
                ScanModel.storeOverride = URL(fileURLWithPath: store)
            }
        #endif
    }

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
