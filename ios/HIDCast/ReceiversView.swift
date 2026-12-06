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
                        Text("Add a receiver with its ID and key from the computer that set it up.")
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
    /// first receiver at launch.
    private func openFromLaunchEnvironment() {
        guard path.isEmpty, let r = store.receivers.first,
              let what = ProcessInfo.processInfo.environment["HIDCAST_OPEN"]
        else { return }
        path = what == "diagnostics" ? [.control(r), .diagnostics(r)] : [.control(r)]
    }
    #endif
}

/// Type or paste a receiver's ID and key (until QR pairing exists).
struct AddReceiverView: View {
    @Environment(ReceiverStore.self) private var store
    @Environment(\.dismiss) private var dismiss
    @State private var name = ""
    @State private var devId = ""
    @State private var key = ""
    @State private var problem: String?

    var body: some View {
        NavigationStack {
            Form {
                Section("Name") {
                    TextField("Office PC", text: $name)
                }
                Section {
                    TextField("Receiver ID (16 characters)", text: $devId)
                        .font(.body.monospaced())
                    // Not a SecureField: iOS takes that for a password and
                    // offers to save it to iCloud Keychain, where a receiver
                    // key must never go.
                    TextField("Key (64 characters)", text: $key, axis: .vertical)
                        .font(.body.monospaced())
                        .privacySensitive()
                        .accessibilityIdentifier("receiver-key")
                    Button("Paste ID and key", systemImage: "doc.on.clipboard") { paste() }
                } header: {
                    Text("Key")
                } footer: {
                    Text("Both are in HIDCast's key file (keys.json) on the computer that set the receiver up: the ID is the name of an entry and the key is its value. \"Paste ID and key\" takes them copied together as ID:key.")
                }
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()

                if let problem {
                    Section {
                        Label(problem, systemImage: "exclamationmark.triangle.fill")
                            .foregroundStyle(.red)
                    }
                }
            }
            .navigationTitle("Add a receiver")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Save") { save() }
                        .disabled(devId.isEmpty)
                }
            }
        }
    }

    /// Reads the clipboard only on this tap (iOS shows its paste notice).
    private func paste() {
        guard let text = UIPasteboard.general.string else {
            problem = "There is no text on the clipboard."
            return
        }
        do {
            let parsed = try ReceiverKey.parse(devId: text, key: "")
            devId = String(format: "%016llx", parsed.devId)
            key = parsed.psk.map { String(format: "%02x", $0) }.joined()
            problem = nil
        } catch {
            problem = "The clipboard doesn't hold an ID and key (expected 16 characters, a colon, then 64 characters)."
        }
    }

    private func save() {
        do {
            let parsed = try ReceiverKey.parse(devId: devId, key: key)
            let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
            try store.save(parsed, name: trimmed.isEmpty ? "Receiver" : trimmed)
            dismiss()
        } catch {
            problem = error.localizedDescription
        }
    }
}
