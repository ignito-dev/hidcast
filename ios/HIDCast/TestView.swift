import HIDCastCore
import SwiftUI

/// Milestone 1 test screen: connect to a receiver and check the link.
struct TestView: View {
    let receiver: Receiver
    @Environment(ReceiverStore.self) private var store
    @Environment(LinkModel.self) private var link

    var body: some View {
        List {
            Section {
                StatusBanner(phase: link.phase, name: receiver.name)
                    .listRowInsets(EdgeInsets())
                if link.isRunning {
                    Button("Disconnect", role: .destructive) { link.disconnect() }
                } else {
                    Button("Connect") { connect() }
                }
            }

            Section("Target computer") {
                LabeledContent("System", value: link.targetOs.map(Self.name) ?? "—")
                LabeledContent("USB", value: link.status.map(Self.describe) ?? "—")
                LabeledContent("Lock lights") {
                    HStack(spacing: 10) {
                        LockLight(label: "Num", on: link.leds & 1 != 0)
                        LockLight(label: "Caps", on: link.leds & 2 != 0)
                        LockLight(label: "Scroll", on: link.leds & 4 != 0)
                    }
                }
                LabeledContent("Signal at the receiver", value: link.rssi.map { "\($0) dBm" } ?? "—")
            }

            Section {
                Button("Blink the receiver's light") { link.identify() }
                Button("Press Caps Lock") { link.tapCapsLock() }
                Button("Type \"hello\"") { link.typeHello() }
                Toggle("Hold the A key", isOn: Binding(get: { link.holdingKey }, set: { link.setHoldingKey($0) }))
                Button("Pointer test (5 seconds)") { link.stressPointer() }
                Button("Release everything") { link.releaseAll() }
            } header: {
                Text("Tests")
            } footer: {
                Text("These act on the target computer. To test the safety release: turn on \"Hold the A key\" with a text field focused on the target, then close this app from the app switcher. The A's must stop at once.")
            }
            .disabled(!link.isActive)

            Section("Measurements") {
                LabeledContent("Bytes per write", value: link.stats.writeLength.map(String.init) ?? "—")
                LabeledContent("Bluetooth connect", value: link.stats.connectMs.map { "\($0) ms" } ?? "—")
                LabeledContent("Key check", value: link.stats.handshakeMs.map { "\($0) ms" } ?? "—")
                LabeledContent("Sent", value: link.isActive ? "\(link.stats.sentPerSecond) per second" : "—")
                LabeledContent("Received", value: link.isActive ? "\(link.stats.receivedPerSecond) per second" : "—")
            }

            Section("Log") {
                if link.log.isEmpty {
                    Text("Nothing yet").foregroundStyle(.secondary)
                }
                ForEach(link.log.reversed()) { line in
                    HStack(alignment: .firstTextBaseline, spacing: 8) {
                        Text(line.time, format: .dateTime.hour().minute().second())
                            .foregroundStyle(.secondary)
                        Text(line.text)
                    }
                    .font(.caption.monospaced())
                }
            }
        }
        .navigationTitle(receiver.name)
        .navigationBarTitleDisplayMode(.inline)
        .onAppear {
            if link.receiver != receiver || !link.isRunning {
                connect()
            }
        }
        .onDisappear { link.disconnect() }
    }

    private func connect() {
        guard let key = store.key(for: receiver) else { return }
        link.connect(receiver, key: key)
    }

    private static func name(_ os: TargetOs) -> String {
        switch os {
        case .unknown: "Not detected yet"
        case .windows: "Windows"
        case .macOs: "macOS"
        case .linux: "Linux"
        case .ios: "iPadOS or iOS"
        case .bios: "BIOS or UEFI setup"
        }
    }

    private static func describe(_ s: DeviceStatus) -> String {
        if !s.usbConfigured { return "Not plugged into a computer that's on" }
        if s.usbSuspended { return "The computer is asleep" }
        if s.bootProtocol { return "Ready (basic keyboard mode)" }
        return "Ready"
    }
}

/// Always says, in words and colour, what the link is doing.
struct StatusBanner: View {
    let phase: LinkPhase
    let name: String

    var body: some View {
        HStack(spacing: 12) {
            if busy {
                ProgressView().tint(.white)
            } else {
                Image(systemName: symbol).font(.title3)
            }
            VStack(alignment: .leading, spacing: 2) {
                Text(title).font(.headline)
                if let detail {
                    Text(detail).font(.footnote)
                }
            }
            Spacer(minLength: 0)
        }
        .foregroundStyle(.white)
        .padding()
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(colour)
    }

    private var title: String {
        switch phase {
        case .idle: "Not connected"
        case .bluetoothUnavailable: "Bluetooth isn't available"
        case .searching: "Searching for \(name)…"
        case .connecting: "Connecting…"
        case .securing: "Checking the key…"
        case .active: "Connected to \(name)"
        case .waiting: "Not connected. Trying again…"
        case .stopped: "Can't connect"
        }
    }

    private var detail: String? {
        switch phase {
        case let .bluetoothUnavailable(why): why
        case let .waiting(reason): Self.sentence(reason)
        case let .stopped(reason): Self.sentence(reason)
        case .searching: "Is it plugged in? It accepts one controller at a time."
        default: nil
        }
    }

    private var busy: Bool {
        switch phase {
        case .searching, .connecting, .securing, .waiting: true
        default: false
        }
    }

    private var symbol: String {
        switch phase {
        case .active: "checkmark.circle.fill"
        case .bluetoothUnavailable, .stopped: "exclamationmark.triangle.fill"
        default: "circle.dashed"
        }
    }

    private var colour: Color {
        switch phase {
        case .idle: .gray
        case .active: .green
        case .bluetoothUnavailable, .stopped: .red
        case .waiting: .orange
        case .searching, .connecting, .securing: .blue
        }
    }

    private static func sentence(_ s: String) -> String {
        guard let first = s.first else { return s }
        let text = first.uppercased() + s.dropFirst()
        return text.hasSuffix(".") ? text : text + "."
    }
}

struct LockLight: View {
    let label: String
    let on: Bool

    var body: some View {
        HStack(spacing: 4) {
            Circle()
                .fill(on ? Color.green : Color.secondary.opacity(0.3))
                .frame(width: 9, height: 9)
            Text(label).font(.footnote)
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("\(label) Lock \(on ? "on" : "off")")
    }
}
