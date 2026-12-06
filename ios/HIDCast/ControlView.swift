import HIDCastCore
import SwiftUI
import UIKit

/// The colours of the receiver's light, used the same way in the app:
/// blue while this phone controls the target, green when it is only
/// connected, red for a problem.
enum Theme {
    /// Blue for lights, lines and tints: lighter on a dark screen, so it
    /// reads without glaring on either.
    static let controlUI = UIColor { traits in
        traits.userInterfaceStyle == .dark
            ? UIColor(red: 0.42, green: 0.61, blue: 0.98, alpha: 1)
            : UIColor(red: 0.18, green: 0.40, blue: 0.85, alpha: 1)
    }
    static let control = Color(uiColor: controlUI)
    /// Blue under white text (a held key).
    static let controlFill = Color(red: 0.20, green: 0.41, blue: 0.84)
    static let linked = Color(red: 0x2E / 255.0, green: 0x9E / 255.0, blue: 0x6A / 255.0)
    static let problem = Color(uiColor: UIColor { traits in
        traits.userInterfaceStyle == .dark
            ? UIColor(red: 0.94, green: 0.38, blue: 0.35, alpha: 1)
            : UIColor(red: 0.80, green: 0.24, blue: 0.22, alpha: 1)
    })
    /// The page's side margins, and the corners of its panels.
    static let margin: CGFloat = 16
    static let corner: CGFloat = 20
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

extension Animation {
    /// The motion of the phone's own keyboard, near enough: what moves
    /// with the keyboard uses it, so the two travel as one.
    static let keyboard = Animation.interpolatingSpring(mass: 3, stiffness: 1000, damping: 500, initialVelocity: 0)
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
        VStack(spacing: 10) {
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
                        .transition(.move(edge: .bottom).combined(with: .opacity))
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
        .padding(.horizontal, Theme.margin)
        .padding(.top, 8)
        .padding(.bottom, 8)
        .background(Color(.systemGroupedBackground))
        .animation(.default, value: link.notice)
        // The soft keys go and come with the phone's keyboard, in step with it.
        .animation(.keyboard, value: keyboard)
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
                .tint(.primary)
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
                .tint(.primary)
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

/// Always says, in words and colour, what the link is doing. A blue light
/// and a blue cast: this phone is controlling the target.
private struct StatusCard: View {
    let receiver: Receiver
    let connect: () -> Void
    @Environment(LinkModel.self) private var link

    var body: some View {
        let phase = link.phase
        let tint: Color? = phase == .active ? Theme.control : phase.isProblem ? Theme.problem : nil
        let shape = RoundedRectangle(cornerRadius: Theme.corner, style: .continuous)
        HStack(alignment: .center, spacing: 12) {
            Group {
                if phase.isBusy {
                    ProgressView()
                } else if phase.isProblem {
                    Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(Theme.problem)
                } else {
                    StatusLight(on: phase == .active)
                }
            }
            .frame(width: 22)
            VStack(alignment: .leading, spacing: 2) {
                Text(phase.title(receiver.name, controlling: true))
                    .font(.headline)
                    .lineLimit(1)
                    .minimumScaleFactor(0.8)
                if let detail = phase.detail {
                    Text(detail).font(.footnote).foregroundStyle(.secondary)
                } else if phase == .active {
                    HStack(spacing: 10) {
                        if let target {
                            Text(target).font(.footnote).foregroundStyle(.secondary).lineLimit(1)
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
                    .buttonBorderShape(.capsule)
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 12)
        .frame(maxWidth: .infinity, minHeight: 62, alignment: .leading)
        .background {
            shape.fill(Color(.secondarySystemGroupedBackground))
            if let tint {
                shape.fill(tint.opacity(0.14))
            }
        }
        .overlay {
            if let tint {
                shape.strokeBorder(tint.opacity(0.3), lineWidth: 1)
            }
        }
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
}

/// The receiver's light as the phone shows it: lit blue while this phone
/// controls the target.
private struct StatusLight: View {
    let on: Bool

    var body: some View {
        Circle()
            .fill(on ? Theme.control : Color(.tertiaryLabel))
            .frame(width: 10, height: 10)
            .shadow(color: on ? Theme.control.opacity(0.9) : .clear, radius: 5)
            .accessibilityHidden(true)
    }
}

/// The target's lock lights, on the status card. A Mac or an iPad has only
/// Caps Lock.
private struct LockLights: View {
    let leds: UInt8
    let os: TargetOs

    var body: some View {
        HStack(spacing: 12) {
            light("Caps", 2)
            if os != .macOs, os != .ios {
                light("Num", 1)
                light("Scroll", 4)
            }
        }
    }

    private func light(_ label: String, _ bit: UInt8) -> some View {
        let on = leds & bit != 0
        return HStack(spacing: 5) {
            Circle()
                .fill(on ? Color.primary : Color.clear)
                .overlay(Circle().strokeBorder(on ? Color.primary : Color(.tertiaryLabel), lineWidth: 1))
                .frame(width: 7, height: 7)
            Text(label).font(.footnote).foregroundStyle(on ? .primary : .secondary)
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
        .background(Color(.secondarySystemGroupedBackground), in: RoundedRectangle(cornerRadius: Theme.corner, style: .continuous))
        .transition(.opacity)
    }
}

// MARK: - Trackpad

/// The trackpad: every touch goes to the gesture mapper in the core. Its
/// edge is blue while touches reach the target, and its dots light up
/// under each finger.
private struct TrackpadPanel: View {
    @Environment(LinkModel.self) private var link
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        let live = link.isActive
        let shape = RoundedRectangle(cornerRadius: 28, style: .continuous)
        ZStack(alignment: .bottomLeading) {
            TrackpadSurface(live: live) { id, phase, x, y in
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
                        .background(Theme.controlFill, in: Capsule())
                        .foregroundStyle(.white)
                }
                .padding(14)
                .accessibilityHint("Lets go of the button")
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background {
            shape.fill(Color(.secondarySystemGroupedBackground))
            // Light from above, as on a real surface.
            shape.fill(LinearGradient(colors: [Color.white.opacity(scheme == .dark ? 0.05 : 0), .clear], startPoint: .top, endPoint: .center))
        }
        // The light under a finger stops at the edge.
        .clipShape(shape)
        .overlay {
            if live {
                shape.strokeBorder(
                    LinearGradient(colors: [Theme.control.opacity(0.9), Theme.control.opacity(0.35)], startPoint: .topLeading, endPoint: .bottomTrailing),
                    lineWidth: 1.5
                )
            } else {
                shape.strokeBorder(Color(.separator), lineWidth: 1)
            }
        }
        .shadow(color: live ? Theme.control.opacity(scheme == .dark ? 0.2 : 0.1) : .clear, radius: 14)
        .opacity(live ? 1 : 0.5)
    }

    private var heldName: String {
        if link.pointerHeld & 2 != 0 { return "Right button held" }
        if link.pointerHeld & 4 != 0 { return "Middle button held" }
        return "Left button held"
    }
}

/// A view that reports raw touches: an id that stays the same for a
/// touch's life, its phase, and where it is in points. It draws the
/// trackpad's texture, a field of dots, and lights the dots under each
/// finger.
private struct TrackpadSurface: UIViewRepresentable {
    /// Touches reach the target.
    let live: Bool
    let onTouch: (UInt64, TouchPhase, Float, Float) -> Void

    func makeUIView(context: Context) -> TouchView {
        let v = TouchView()
        v.onTouch = onTouch
        v.live = live
        return v
    }

    func updateUIView(_ v: TouchView, context: Context) {
        v.onTouch = onTouch
        v.live = live
    }

    final class TouchView: UIView {
        var onTouch: ((UInt64, TouchPhase, Float, Float) -> Void)?
        var live = false {
            didSet {
                if !live, oldValue {
                    letGo(Array(marks.keys))
                }
                #if DEBUG
                setNeedsLayout()
                #endif
            }
        }

        /// The dots: their spacing, their size and the least room to the edge.
        private static let pitch: CGFloat = 16
        private static let dot: CGFloat = 2
        private static let inset: CGFloat = 18

        /// A soft light under each finger.
        private let glows = CALayer()
        /// The dots, at rest and lit. They are drawn once for the tallest
        /// the trackpad has been and stay where they are while it changes
        /// height (the keyboard coming and going): only `trim` moves.
        private let field = CALayer()
        private let dots = CALayer()
        /// The same dots in blue, seen only through `lit`.
        private let litDots = CALayer()
        private let lit = CALayer()
        /// The rows shown: those that keep their distance from the lower edge.
        private let trim = CALayer()
        private var trimming: DispatchWorkItem?
        /// What follows one finger: its light, and where it lights the dots.
        private var marks: [ObjectIdentifier: (glow: CALayer, lit: CALayer)] = [:]
        /// The size the dots are drawn for, and where their first row is.
        private var drawn = CGSize.zero
        private var firstRow: CGFloat = 0

        override init(frame: CGRect) {
            super.init(frame: frame)
            isMultipleTouchEnabled = true
            backgroundColor = .clear
            isAccessibilityElement = true
            accessibilityLabel = "Trackpad"
            accessibilityTraits = .allowsDirectInteraction
            layer.addSublayer(glows)
            layer.addSublayer(field)
            field.addSublayer(dots)
            field.addSublayer(litDots)
            litDots.mask = lit
            trim.backgroundColor = UIColor.black.cgColor
            trim.anchorPoint = .zero
            field.mask = trim
            registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (view: TouchView, _: UITraitCollection) in
                view.drawn = .zero
                view.setNeedsLayout()
            }
        }

        @available(*, unavailable)
        required init?(coder: NSCoder) { fatalError("not used") }

        override func layoutSubviews() {
            super.layoutSubviews()
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            glows.frame = bounds
            let size = bounds.size
            // Wider or narrower, or taller than ever before: draw again.
            if size.width > 0, size.height > 0, size.width != drawn.width || size.height > drawn.height {
                drawn = size
                let rows = max(floor((size.height - 2 * Self.inset) / Self.pitch), 0)
                firstRow = (size.height - rows * Self.pitch) / 2
                let scale = traitCollection.displayScale
                for (l, color) in [(dots, UIColor.label.withAlphaComponent(0.2)), (litDots, Theme.controlUI)] {
                    l.contents = dotField(color.resolvedColor(with: traitCollection)).cgImage
                    l.contentsScale = scale
                }
                for l in [field, dots, litDots, lit] {
                    l.frame = CGRect(origin: .zero, size: size)
                }
                trim.bounds.size.width = size.width
            }
            #if DEBUG
            showLaunchTouch()
            #endif
            CATransaction.commit()
            settleTrim()
        }

        /// Show the rows that fit this height. More rows show at once, as
        /// the trackpad grows over them; fewer only once it has stopped
        /// shrinking, so none goes while it is still in view.
        private func settleTrim() {
            let rows = floor((bounds.height - Self.inset - firstRow) / Self.pitch)
            let want = rows < 0 ? 0 : firstRow + (rows + 0.5) * Self.pitch
            trimming?.cancel()
            trimming = nil
            if want >= trim.bounds.height {
                CATransaction.begin()
                CATransaction.setDisableActions(true)
                trim.bounds.size.height = want
                CATransaction.commit()
            } else {
                let work = DispatchWorkItem { [weak self] in
                    CATransaction.begin()
                    CATransaction.setAnimationDuration(0.25)
                    self?.trim.bounds.size.height = want
                    CATransaction.commit()
                }
                trimming = work
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.45, execute: work)
            }
        }

        /// The field of dots in one colour, for the size in `drawn`.
        private func dotField(_ color: UIColor) -> UIImage {
            let (size, pitch, d) = (drawn, Self.pitch, Self.dot)
            let columns = max(Int((size.width - 2 * Self.inset) / pitch), 0) + 1
            let rows = max(Int((size.height - 2 * Self.inset) / pitch), 0) + 1
            let x0 = (size.width - CGFloat(columns - 1) * pitch) / 2
            let y0 = firstRow
            return UIGraphicsImageRenderer(size: size).image { context in
                color.setFill()
                for row in 0..<rows {
                    for column in 0..<columns {
                        let at = CGPoint(x: x0 + CGFloat(column) * pitch, y: y0 + CGFloat(row) * pitch)
                        context.cgContext.fillEllipse(in: CGRect(x: at.x - d / 2, y: at.y - d / 2, width: d, height: d))
                    }
                }
            }
        }

        /// A round patch that fades to nothing at its rim.
        private static func patch(radius: CGFloat, _ colors: [UIColor], _ stops: [NSNumber]) -> CALayer {
            let g = CAGradientLayer()
            g.type = .radial
            g.startPoint = CGPoint(x: 0.5, y: 0.5)
            g.endPoint = CGPoint(x: 1, y: 1)
            g.colors = colors.map(\.cgColor)
            g.locations = stops
            g.bounds = CGRect(x: 0, y: 0, width: 2 * radius, height: 2 * radius)
            g.opacity = 0
            return g
        }

        private static func fade(_ l: CALayer, to opacity: Float, in seconds: CFTimeInterval, then: (() -> Void)? = nil) {
            let a = CABasicAnimation(keyPath: "opacity")
            a.fromValue = l.presentation()?.opacity ?? l.opacity
            a.toValue = opacity
            a.duration = seconds
            a.timingFunction = CAMediaTimingFunction(name: .easeOut)
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            CATransaction.setCompletionBlock(then)
            l.opacity = opacity
            l.add(a, forKey: "fade")
            CATransaction.commit()
        }

        private func letGo(_ ids: [ObjectIdentifier]) {
            for id in ids {
                guard let m = marks.removeValue(forKey: id) else { continue }
                for l in [m.glow, m.lit] {
                    Self.fade(l, to: 0, in: 0.45) { l.removeFromSuperlayer() }
                }
            }
        }

        /// A finger's light and its lit dots, in place but not yet visible.
        private func newMark(at p: CGPoint) -> (glow: CALayer, lit: CALayer) {
            let blue = Theme.controlUI.resolvedColor(with: traitCollection)
            let m = (
                glow: Self.patch(radius: 76, [blue.withAlphaComponent(0.2), blue.withAlphaComponent(0.07), blue.withAlphaComponent(0)], [0, 0.45, 1]),
                lit: Self.patch(radius: 92, [.black, .black, .clear], [0, 0.3, 1])
            )
            glows.addSublayer(m.glow)
            lit.addSublayer(m.lit)
            m.glow.position = p
            m.lit.position = p
            return m
        }

        #if DEBUG
        private var launchTouch: (glow: CALayer, lit: CALayer)?

        /// Debug builds only: `HIDCAST_TOUCH` = `x,y`, as fractions of the
        /// trackpad, shows a finger there (the simulator's screenshots
        /// can't hold one down).
        private func showLaunchTouch() {
            guard live, launchTouch == nil, bounds.width > 0,
                  let at = ProcessInfo.processInfo.environment["HIDCAST_TOUCH"]?.split(separator: ",").compactMap({ Double($0) }), at.count == 2
            else { return }
            let m = newMark(at: CGPoint(x: bounds.width * at[0], y: bounds.height * at[1]))
            m.glow.opacity = 1
            m.lit.opacity = 1
            launchTouch = m
        }
        #endif

        /// Show where the fingers are.
        private func mark(_ touches: Set<UITouch>, _ phase: TouchPhase) {
            guard live else { return }
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            for t in touches {
                let (id, p) = (ObjectIdentifier(t), t.location(in: self))
                switch phase {
                case .began:
                    let m = newMark(at: p)
                    marks[id] = m
                    for l in [m.glow, m.lit] {
                        Self.fade(l, to: 1, in: 0.12)
                    }
                case .moved:
                    marks[id]?.glow.position = p
                    marks[id]?.lit.position = p
                case .ended, .cancelled:
                    letGo([id])
                }
            }
            CATransaction.commit()
        }

        private func report(_ touches: Set<UITouch>, _ phase: TouchPhase) {
            mark(touches, phase)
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
            HStack(spacing: 0) {
                KeyScroller(pinned: .trailing) {
                    ForEach(Array(softKeys(os: link.os).filter(\.primary).enumerated()), id: \.offset) { _, key in
                        Button(key.label) { link.send(key) }
                    }
                }
                .disabled(blocked != nil)
                // Stays in view however many keys the row holds.
                Button {
                    moreKeys = true
                } label: {
                    Image(systemName: "ellipsis")
                }
                .accessibilityLabel("More keys")
            }
            .buttonStyle(KeycapStyle())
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
