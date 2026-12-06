import HIDCastCore
import SwiftUI

/// Link tests and measurements, behind the control screen's menu. The
/// connection is the control screen's: this screen only uses it.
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
        .navigationTitle("Diagnostics")
        .navigationBarTitleDisplayMode(.inline)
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

/// What the link is doing, in words and colour: green when connected (this
/// screen does not control the target), red for a problem.
struct StatusBanner: View {
    let phase: LinkPhase
    let name: String

    var body: some View {
        let filled = phase == .active || phase.isProblem
        HStack(spacing: 12) {
            if phase.isBusy {
                ProgressView()
            } else if filled {
                Image(systemName: phase.isProblem ? "exclamationmark.triangle.fill" : "checkmark.circle.fill").font(.title3)
            }
            VStack(alignment: .leading, spacing: 2) {
                Text(phase.title(name, controlling: false)).font(.headline)
                if let detail = phase.detail {
                    Text(detail).font(.footnote)
                }
            }
            Spacer(minLength: 0)
        }
        .foregroundStyle(filled ? Color.white : Color.primary)
        .padding()
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(phase == .active ? Theme.linked : phase.isProblem ? Theme.problem : Color.clear)
    }
}

struct LockLight: View {
    let label: String
    let on: Bool

    var body: some View {
        HStack(spacing: 4) {
            Circle()
                .fill(on ? Theme.linked : Color.secondary.opacity(0.3))
                .frame(width: 9, height: 9)
            Text(label).font(.footnote)
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("\(label) Lock \(on ? "on" : "off")")
    }
}
