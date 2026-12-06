import SwiftUI

/// What is pushed on top of the control screen.
enum Route: Hashable {
    case diagnostics(Receiver)
}

/// The app opens on the control screen of the receiver used last (or the
/// only one); the menu in its title changes receiver. With no receiver
/// yet, it says how to add one.
struct RootView: View {
    @Environment(ReceiverStore.self) private var store
    @Environment(LinkModel.self) private var link
    /// The receiver in use, by its ID; kept for the next launch.
    @AppStorage("lastReceiver") private var lastReceiver = ""
    @State private var adding = false
    @State private var path: [Route] = []

    private var current: Receiver? {
        store.receivers.first { $0.devIdHex == lastReceiver } ?? store.receivers.first
    }

    var body: some View {
        NavigationStack(path: $path) {
            Group {
                if let current {
                    ControlView(receiver: current, selection: $lastReceiver, adding: $adding)
                } else {
                    ContentUnavailableView {
                        Label("No receivers yet", systemImage: "cable.connector")
                    } description: {
                        Text("Add one from the computer that set it up: in HIDCast's Settings there, choose Pair a phone…")
                    } actions: {
                        Button("Add a receiver") { adding = true }
                            .buttonStyle(.borderedProminent)
                    }
                    .navigationTitle("HIDCast")
                    .navigationBarTitleDisplayMode(.inline)
                }
            }
            .navigationDestination(for: Route.self) { route in
                switch route {
                case let .diagnostics(r): TestView(receiver: r)
                }
            }
            .sheet(isPresented: $adding) { AddReceiverView() }
        }
        .onChange(of: store.receivers.map(\.devId)) { old, now in
            // A receiver just added is the one to use.
            if let added = now.first(where: { !old.contains($0) }) {
                lastReceiver = String(format: "%016llx", added)
            }
            // One that is gone has no screens left open.
            path = []
            if now.isEmpty {
                link.disconnect()
            }
        }
        #if DEBUG
        .onAppear(perform: openFromLaunchEnvironment)
        #endif
    }

    #if DEBUG
    /// Debug builds only: `HIDCAST_OPEN` = `keyboard` (the keyboard up),
    /// `diagnostics` (that screen, for the receiver in use) or `add` (Add a
    /// receiver) at launch.
    private func openFromLaunchEnvironment() {
        switch ProcessInfo.processInfo.environment["HIDCAST_OPEN"] {
        case "add": adding = true
        case "diagnostics":
            if path.isEmpty, let current {
                path = [.diagnostics(current)]
            }
        default: break
        }
    }
    #endif
}
