import HIDCastCore
import SwiftUI
import UIKit

/// The colours of the receiver's light, used the same way in the app:
/// blue while this phone controls the target, green when it is only
/// connected, red for a problem.
enum Theme {
    static let control = Color(red: 0x2F / 255.0, green: 0x6F / 255.0, blue: 0xED / 255.0)
    static let linked = Color(red: 0x2E / 255.0, green: 0x9E / 255.0, blue: 0x6A / 255.0)
    static let problem = Color(red: 0xD6 / 255.0, green: 0x45 / 255.0, blue: 0x41 / 255.0)
}

extension LinkPhase {
    /// `controlling`: the control screen is up, so a connection means the
    /// phone's touches reach the target.
    func title(_ name: String, controlling: Bool) -> String {
        switch self {
        case .idle: "Not connected"
        case .bluetoothUnavailable: "Bluetooth isn't available"
        case .searching: "Searching for \(name)…"
        case .connecting: "Connecting…"
        case .securing: "Checking the key…"
        case .active: controlling ? "Controlling \(name)" : "Connected to \(name)"
        case .waiting: "Not connected. Trying again…"
        case .stopped: "Can't connect"
        }
    }

    var detail: String? {
        switch self {
        case let .bluetoothUnavailable(why): why
        case let .waiting(reason): Self.sentence(reason)
        case let .stopped(reason): Self.sentence(reason)
        case .searching: "Is it plugged in? It accepts one controller at a time."
        default: nil
        }
    }

    var isBusy: Bool {
        switch self {
        case .searching, .connecting, .securing, .waiting: true
        default: false
        }
    }

    var isProblem: Bool {
        switch self {
        case .bluetoothUnavailable, .stopped: true
        default: false
        }
    }

    private static func sentence(_ s: String) -> String {
        guard let first = s.first else { return s }
        let text = first.uppercased() + s.dropFirst()
        return text.hasSuffix(".") ? text : text + "."
    }
}

/// The remote: a trackpad, the phone's keyboard and the keys it can't type,
/// for the receiver in use. While this screen is up and connected, the
/// phone controls the target. It is the app's first screen: the menu in its
/// title changes receiver.
struct ControlView: View {
    let receiver: Receiver
    /// The receiver in use, by its ID in hex.
    @Binding var selection: String
    /// Add a receiver is open.
    @Binding var adding: Bool
    @Environment(ReceiverStore.self) private var store
    @Environment(LinkModel.self) private var link
    @State private var moreKeys = false
    @State private var gestures = false
    /// The phone's keyboard is up, typing on the target.
    @State private var keyboard = false
    @State private var forgetting = false
    /// A factor on the default pointer speed, the same for every receiver.
    @AppStorage("pointerSpeed") private var pointerSpeed = 1.0

    private static let pointerSpeeds: [(String, Double)] = [("Slow", 0.6), ("Normal", 1.0), ("Fast", 1.5), ("Very fast", 2.25)]

    var body: some View {
        let layout = store.current(receiver).layout
        VStack(spacing: 12) {
            StatusCard(receiver: receiver, connect: connect)
            if let notice = link.notice {
                NoticeRow(text: notice) { link.dismissNotice() }
            }
            TrackpadPanel()
            // The keys depend on the target's system, which is only known
            // once connected.
            if link.isActive {
                KeyBar(keyboard: $keyboard)
                // While typing, the room goes to the trackpad.
                if !keyboard {
                    SoftKeyBar(moreKeys: $moreKeys)
                }
            }
        }
        .background {
            KeyboardCatcher(isOn: $keyboard) { text in
                link.typed(text, layout: layout)
            } onBackspace: {
                link.tapKey(KeyUsage.backspace)
            }
            .frame(width: 0, height: 0)
        }
        .padding(.horizontal, 12)
        .padding(.top, 8)
        .padding(.bottom, 8)
        .background(Color(.systemGroupedBackground))
        .animation(.default, value: link.notice)
        .navigationTitle(receiver.name)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            // The receiver in use, and the way to another one.
            ToolbarItem(placement: .principal) {
                Menu {
                    Picker("Receiver", selection: Binding(get: { receiver.devIdHex }, set: { selection = $0 })) {
                        ForEach(store.receivers) { r in
                            Text(r.name).tag(r.devIdHex)
                        }
                    }
                    Button("Add a receiver…", systemImage: "plus") { adding = true }
                } label: {
                    HStack(spacing: 4) {
                        Text(receiver.name)
                            .font(.headline)
                            .lineLimit(1)
                        Image(systemName: "chevron.down")
                            .font(.caption.weight(.semibold))
                            .foregroundStyle(.secondary)
                    }
                    .foregroundStyle(.primary)
                }
                .accessibilityLabel("Receiver: \(receiver.name)")
            }
            ToolbarItem(placement: .primaryAction) {
                Menu("More", systemImage: "ellipsis.circle") {
                    Button("Blink the receiver's light", systemImage: "lightbulb") { link.identify() }
                        .disabled(!link.isActive)
                    Button("Trackpad gestures", systemImage: "hand.tap") { gestures = true }
                    Menu("Pointer speed", systemImage: "cursorarrow.motionlines") {
                        Picker("Pointer speed", selection: $pointerSpeed) {
                            ForEach(Self.pointerSpeeds, id: \.1) { name, factor in
                                Text(name).tag(factor)
                            }
                        }
                    }
                    // What the phone types depends on the layout the target is set to.
                    Menu("Target's keyboard layout", systemImage: "keyboard") {
                        Picker("Target's keyboard layout", selection: Binding(get: { layout }, set: { store.setLayout($0, for: receiver) })) {
                            ForEach(Receiver.layouts, id: \.self) { l in
                                Text(Receiver.title(l)).tag(l)
                            }
                        }
                    }
                    NavigationLink(value: Route.diagnostics(receiver)) {
                        Label("Diagnostics", systemImage: "waveform.path.ecg")
                    }
                    Button("Forget this receiver…", systemImage: "trash", role: .destructive) { forgetting = true }
                }
            }
        }
        .sheet(isPresented: $moreKeys) { MoreKeysSheet() }
        .sheet(isPresented: $gestures) { GesturesSheet() }
        .confirmationDialog("Forget “\(receiver.name)”?", isPresented: $forgetting, titleVisibility: .visible) {
            Button("Forget", role: .destructive) { store.forget(receiver) }
        } message: {
            Text("Its key is removed from this phone. To use it again, pair it again from the computer.")
        }
        .onChange(of: pointerSpeed) { _, speed in link.setPointerSpeed(speed) }
        // Another receiver chosen, or this one saved again (maybe with a
        // new key): connect to what is saved now.
        .onChange(of: [receiver.devId, UInt64(store.saves)]) { _, _ in
            keyboard = false
            connect()
        }
        .onAppear {
            if link.receiver?.devId != receiver.devId || !link.isRunning {
                connect()
            }
            link.setPointerSpeed(pointerSpeed)
            link.setControlling(true)
            #if DEBUG
            if ProcessInfo.processInfo.environment["HIDCAST_OPEN"] == "keyboard" {
                keyboard = true
            }
            #endif
        }
        .onDisappear {
            keyboard = false
            link.setControlling(false)
        }
        .onChange(of: link.isActive) { _, active in
            if !active {
                keyboard = false
            }
        }
    }

    private func connect() {
        guard let key = store.key(for: receiver) else { return }
        link.connect(receiver, key: key)
    }
}

// MARK: - Status

/// Always says, in words and colour, what the link is doing. Blue: this
/// phone is controlling the target.
private struct StatusCard: View {
    let receiver: Receiver
    let connect: () -> Void
    @Environment(LinkModel.self) private var link

    var body: some View {
        let phase = link.phase
        let filled = phase == .active || phase.isProblem
        HStack(alignment: .center, spacing: 12) {
            if phase.isBusy {
                ProgressView()
            } else if phase.isProblem {
                Image(systemName: "exclamationmark.triangle.fill").font(.title3)
            }
            VStack(alignment: .leading, spacing: 3) {
                Text(phase.title(receiver.name, controlling: true))
                    .font(.headline)
                    .lineLimit(1)
                    .minimumScaleFactor(0.8)
                if let detail = phase.detail {
                    Text(detail).font(.footnote).opacity(filled ? 0.9 : 0.6)
                } else if phase == .active {
                    HStack(spacing: 10) {
                        if let target {
                            Text(target).font(.footnote).opacity(0.9).lineLimit(1)
                        }
                        Spacer(minLength: 0)
                        LockLights(leds: link.leds, os: link.os)
                    }
                }
            }
            Spacer(minLength: 0)
            if phase == .idle || phase.isProblem, !isBluetoothProblem {
                Button(phase == .idle ? "Connect" : "Try again", action: connect)
                    .buttonStyle(.bordered)
                    .tint(filled ? .white : .accentColor)
            }
        }
        .foregroundStyle(filled ? Color.white : Color.primary)
        .padding(.horizontal, 16)
        .padding(.vertical, 12)
        .frame(maxWidth: .infinity, minHeight: 64, alignment: .leading)
        .background(background(phase), in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .accessibilityElement(children: .contain)
    }

    private var isBluetoothProblem: Bool {
        if case .bluetoothUnavailable = link.phase { return true }
        return false
    }

    /// What is known about the target: its system, and why it would not
    /// take keys now.
    private var target: String? {
        var parts: [String] = []
        if link.os != .unknown {
            parts.append(osName(os: link.os))
        }
        if let s = link.status {
            if !s.usbConfigured {
                parts.append("Not ready")
            } else if s.usbSuspended {
                parts.append("Asleep")
            } else if s.bootProtocol, link.os != .bios {
                parts.append("BIOS mode")
            }
        }
        return parts.isEmpty ? nil : parts.joined(separator: " · ")
    }

    private func background(_ phase: LinkPhase) -> Color {
        if phase == .active { return Theme.control }
        if phase.isProblem { return Theme.problem }
        return Color(.secondarySystemGroupedBackground)
    }
}

/// The target's lock lights, on the blue status card. A Mac or an iPad has
/// only Caps Lock.
private struct LockLights: View {
    let leds: UInt8
    let os: TargetOs

    var body: some View {
        HStack(spacing: 10) {
            light("Caps", 2)
            if os != .macOs, os != .ios {
                light("Num", 1)
                light("Scroll", 4)
            }
        }
    }

    private func light(_ label: String, _ bit: UInt8) -> some View {
        let on = leds & bit != 0
        return HStack(spacing: 4) {
            Circle()
                .fill(Color.white.opacity(on ? 1 : 0.001))
                .overlay(Circle().strokeBorder(Color.white.opacity(on ? 1 : 0.6), lineWidth: 1))
                .frame(width: 8, height: 8)
            Text(label).font(.footnote).opacity(on ? 1 : 0.75)
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("\(label) Lock \(on ? "on" : "off")")
    }
}

/// Something that was not sent, or may not have arrived.
private struct NoticeRow: View {
    let text: String
    let dismiss: () -> Void

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Image(systemName: "exclamationmark.circle.fill").foregroundStyle(Theme.problem)
            Text(text).font(.subheadline).frame(maxWidth: .infinity, alignment: .leading)
            Button("Dismiss", systemImage: "xmark", action: dismiss)
                .labelStyle(.iconOnly)
                .foregroundStyle(.secondary)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 12)
        .background(Color(.secondarySystemGroupedBackground), in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .transition(.opacity)
    }
}

// MARK: - Trackpad

/// The trackpad: every touch goes to the gesture mapper in the core. Its
/// edge is blue while touches reach the target.
private struct TrackpadPanel: View {
    @Environment(LinkModel.self) private var link

    var body: some View {
        let live = link.isActive
        let shape = RoundedRectangle(cornerRadius: 22, style: .continuous)
        ZStack(alignment: .bottomLeading) {
            TrackpadSurface { id, phase, x, y in
                link.touch(id: id, phase: phase, x: x, y: y)
            }
            .allowsHitTesting(live)
            if link.dragLocked {
                Button {
                    link.releasePointer()
                } label: {
                    Label(heldName, systemImage: "xmark.circle.fill")
                        .font(.footnote.weight(.medium))
                        .padding(.horizontal, 12)
                        .padding(.vertical, 8)
                        .background(Theme.control, in: Capsule())
                        .foregroundStyle(.white)
                }
                .padding(12)
                .accessibilityHint("Lets go of the button")
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Color(.secondarySystemGroupedBackground), in: shape)
        .overlay(shape.strokeBorder(live ? Theme.control : Color(.separator), lineWidth: live ? 2 : 1))
        .opacity(live ? 1 : 0.5)
    }

    private var heldName: String {
        if link.pointerHeld & 2 != 0 { return "Right button held" }
        if link.pointerHeld & 4 != 0 { return "Middle button held" }
        return "Left button held"
    }
}

/// A view that reports raw touches: an id that stays the same for a
/// touch's life, its phase, and where it is in points.
private struct TrackpadSurface: UIViewRepresentable {
    let onTouch: (UInt64, TouchPhase, Float, Float) -> Void

    func makeUIView(context: Context) -> TouchView {
        let v = TouchView()
        v.onTouch = onTouch
        return v
    }

    func updateUIView(_ v: TouchView, context: Context) {
        v.onTouch = onTouch
    }

    final class TouchView: UIView {
        var onTouch: ((UInt64, TouchPhase, Float, Float) -> Void)?

        override init(frame: CGRect) {
            super.init(frame: frame)
            isMultipleTouchEnabled = true
            backgroundColor = .clear
            isAccessibilityElement = true
            accessibilityLabel = "Trackpad"
            accessibilityTraits = .allowsDirectInteraction
        }

        @available(*, unavailable)
        required init?(coder: NSCoder) { fatalError("not used") }

        private func report(_ touches: Set<UITouch>, _ phase: TouchPhase) {
            for t in touches {
                let p = t.location(in: self)
                onTouch?(UInt64(UInt(bitPattern: ObjectIdentifier(t).hashValue)), phase, Float(p.x), Float(p.y))
            }
        }

        /// A touch that starts on the trackpad stays the trackpad's: no pan
        /// of a view above it (a swipe back, most of all) takes it over.
        override func gestureRecognizerShouldBegin(_ g: UIGestureRecognizer) -> Bool {
            !(g is UIPanGestureRecognizer) || g.view === self
        }

        override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) { report(touches, .began) }
        override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) { report(touches, .moved) }
        override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) { report(touches, .ended) }
        override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) { report(touches, .cancelled) }
    }
}

private struct GesturesSheet: View {
    @Environment(\.dismiss) private var dismiss

    private static let rows: [(String, String, String)] = [
        ("Move the pointer", "Drag with one finger", "hand.point.up.left"),
        ("Click", "Tap", "hand.tap"),
        ("Right click", "Tap with two fingers", "hand.tap"),
        ("Middle click", "Tap with three fingers", "hand.tap"),
        ("Double click", "Tap twice", "hand.tap"),
        ("Scroll", "Drag with two fingers", "arrow.up.and.down"),
        ("Drag", "Tap, then touch again and move", "hand.draw"),
    ]

    var body: some View {
        NavigationStack {
            List(Self.rows, id: \.0) { row in
                LabeledContent {
                    Text(row.1)
                } label: {
                    Label(row.0, systemImage: row.2)
                }
            }
            .navigationTitle("Trackpad gestures")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
        }
        .presentationDetents([.medium])
    }
}

// MARK: - Soft keys

/// The key combinations a phone can't type, for the target's system: the
/// most used in a row, the rest behind "More keys".
private struct SoftKeyBar: View {
    @Binding var moreKeys: Bool
    @Environment(LinkModel.self) private var link

    var body: some View {
        let blocked = link.sendBlocked
        VStack(alignment: .leading, spacing: 8) {
            // Why every button below is off, where it can't be missed.
            if let blocked {
                Text(blocked).font(.footnote).foregroundStyle(.secondary).padding(.horizontal, 4)
            }
            HStack(spacing: 8) {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 8) {
                        ForEach(Array(softKeys(os: link.os).filter(\.primary).enumerated()), id: \.offset) { _, key in
                            Button(key.label) { link.send(key) }
                        }
                    }
                }
                .disabled(blocked != nil)
                // Stays in view however many keys the row holds.
                Button {
                    moreKeys = true
                } label: {
                    // As tall as the keys next to it.
                    Image(systemName: "ellipsis").frame(width: 24, height: 20)
                }
                .accessibilityLabel("More keys")
            }
            .buttonStyle(.bordered)
            .buttonBorderShape(.capsule)
            .tint(.primary)
        }
    }
}

private struct MoreKeysSheet: View {
    @Environment(LinkModel.self) private var link
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        let keys = softKeys(os: link.os)
        NavigationStack {
            List {
                ForEach(softKeyGroups(os: link.os), id: \.self) { group in
                    Section(group) {
                        ForEach(Array(keys.filter { $0.group == group }.enumerated()), id: \.offset) { _, key in
                            Button {
                                link.send(key)
                                dismiss()
                            } label: {
                                LabeledContent(key.label, value: key.hint)
                            }
                            .tint(.primary)
                        }
                    }
                }
            }
            .disabled(!link.isActive || link.sendBlocked != nil)
            .navigationTitle("Send keys")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
            }
        }
        .presentationDetents([.medium, .large])
    }
}
