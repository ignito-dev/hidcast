import SwiftUI

/// Where the screens under the receivers list lead.
enum Route: Hashable {
    /// The remote for a receiver.
    case control(Receiver)
    /// Link tests and measurements for the receiver being controlled.
    case diagnostics(Receiver)
}

/// The first screen: the receivers this phone holds a key for.
struct ReceiversView: View {
    @Environment(ReceiverStore.self) private var store
    @Environment(LinkModel.self) private var link
    @State private var adding = false
    @State private var path: [Route] = []

    var body: some View {
        NavigationStack(path: $path) {
            Group {
                if store.receivers.isEmpty {
                    ContentUnavailableView {
                        Label("No receivers yet", systemImage: "cable.connector")
                    } description: {
                        Text("Add one from the computer that set it up: in HIDCast's Settings there, choose Pair a phone…")
                    } actions: {
                        Button("Add a receiver") { adding = true }
                            .buttonStyle(.borderedProminent)
                    }
                } else {
                    List {
                        ForEach(store.receivers) { r in
                            NavigationLink(value: Route.control(r)) {
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(r.name)
                                    Text(r.devIdHex)
                                        .font(.caption.monospaced())
                                        .foregroundStyle(.secondary)
                                }
                            }
                        }
                        .onDelete { offsets in
                            for r in offsets.map({ store.receivers[$0] }) {
                                store.forget(r)
                            }
                        }
                    }
                }
            }
            .navigationTitle("Receivers")
            .navigationDestination(for: Route.self) { route in
                switch route {
                case let .control(r): ControlView(receiver: r)
                case let .diagnostics(r): TestView(receiver: r)
                }
            }
            .toolbar {
                ToolbarItem(placement: .primaryAction) {
                    Button("Add a receiver", systemImage: "plus") { adding = true }
                }
            }
            .sheet(isPresented: $adding) { AddReceiverView() }
        }
        // Back at the list: nothing is being controlled, so let go of the
        // receiver (it accepts one controller at a time).
        .onChange(of: path) { _, now in
            if now.isEmpty {
                link.disconnect()
            }
        }
        #if DEBUG
        .onAppear(perform: openFromLaunchEnvironment)
        #endif
    }

    #if DEBUG
    /// Debug builds only: `HIDCAST_OPEN` = `control`, `keyboard` (control
    /// with the keyboard up) or `diagnostics` opens that screen for the
    /// first receiver at launch; `add` opens Add a receiver.
    private func openFromLaunchEnvironment() {
        let what = ProcessInfo.processInfo.environment["HIDCAST_OPEN"]
        if what == "add" {
            adding = true
            return
        }
        guard path.isEmpty, let r = store.receivers.first, let what else { return }
        path = what == "diagnostics" ? [.control(r), .diagnostics(r)] : [.control(r)]
    }
    #endif
}
