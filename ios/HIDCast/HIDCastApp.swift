import SwiftUI

@main
struct HIDCastApp: App {
    @State private var store = ReceiverStore()
    @State private var link = LinkModel()
    @Environment(\.scenePhase) private var scenePhase

    var body: some Scene {
        WindowGroup {
            RootView()
                .environment(store)
                .environment(link)
                .tint(Theme.control)
        }
        .onChange(of: scenePhase) { _, phase in
            switch phase {
            case .active: link.appBecameActive()
            // Control Centre, an incoming call, the app switcher: let go of
            // everything on the target, but keep the connection.
            case .inactive: link.appBecameInactive()
            // No background Bluetooth: release, then disconnect.
            case .background: link.appEnteredBackground()
            @unknown default: break
            }
        }
    }
}
