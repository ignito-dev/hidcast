import Foundation
import HIDCastCore
import Observation
import UIKit

struct LogLine: Identifiable {
    let id: Int
    let time: Date
    let text: String
}

/// The link to one receiver, as the screens see it.
@MainActor
@Observable
final class LinkModel {
    private(set) var phase: LinkPhase = .idle
    /// The receiver the link is for (set by `connect`).
    private(set) var receiver: Receiver?
    private(set) var leds: UInt8 = 0
    private(set) var status: DeviceStatus?
    private(set) var rssi: Int8?
    private(set) var targetOs: TargetOs?
    /// The receiver can wake the target from sleep.
    private(set) var canWake = false
    private(set) var stats = LinkStats()
    private(set) var log: [LogLine] = []
    /// The test screen is holding the A key down on the target.
    private(set) var holdingKey = false
    /// Mouse buttons the trackpad holds (1 left, 2 right, 4 middle).
    private(set) var pointerHeld: UInt8 = 0
    /// Drag lock holds the left button with no finger down.
    private(set) var dragLocked = false
    /// About the last thing sent: it was not sent, or may not have arrived.
    private(set) var notice: String?
    /// Modifier keys armed in the key bar (Keyboard page usages): held
    /// down on the target until the next key.
    private(set) var heldModifiers: Set<UInt8> = []

    @ObservationIgnored private let controller = LinkController()
    @ObservationIgnored private var key: Data?
    @ObservationIgnored private var resumeWhenActive = false
    @ObservationIgnored private var nextLine = 0
    @ObservationIgnored private var background: UIBackgroundTaskIdentifier = .invalid

    private static let keyA = Key.keyboard(usage: 0x04)
    private static let capsLock = Key.keyboard(usage: 0x39)

    init() {
        controller.setHandler { [weak self] update in self?.apply(update) }
    }

    var isActive: Bool { phase == .active }
    /// The OS to act on: what the receiver detected, else unknown.
    var os: TargetOs { effectiveOs(overrideOs: nil, detected: targetOs) }
    /// Why nothing can be sent to the target now (it is asleep and can't be
    /// woken, or there is no running computer). The buttons that send are
    /// off while this says why.
    var sendBlocked: String? {
        isActive ? SendCopy.blocked(status, canWake: canWake) : nil
    }
    /// Connected, connecting, or trying to.
    var isRunning: Bool {
        switch phase {
        case .idle, .stopped: false
        default: true
        }
    }

    // MARK: - Connection

    func connect(_ receiver: Receiver, key: Data) {
        self.receiver = receiver
        self.key = key
        reset()
        note("Connecting to \(receiver.name)")
        #if DEBUG
        if let demo = Self.demo {
            applyDemo(demo)
            return
        }
        #endif
        controller.start(devId: receiver.devId, psk: key)
    }

    func disconnect() {
        resumeWhenActive = false
        holdingKey = false
        controller.stop()
    }

    func appBecameInactive() {
        guard isActive else { return }
        holdingKey = false
        heldModifiers = []
        controller.releaseEverything()
        note("Released everything: the app is no longer in front")
    }

    // MARK: - Control screen

    /// The control screen came up or went away: the receiver's light is
    /// blue while this phone controls the target.
    func setControlling(_ on: Bool) {
        if !on {
            releaseModifiers()
        }
        controller.setControlling(on)
    }

    func setPointerSpeed(_ factor: Double) {
        controller.setPointerSpeed(Float(factor))
    }

    /// One finger on the trackpad changed (`x`, `y` in points).
    func touch(id: UInt64, phase: TouchPhase, x: Float, y: Float) {
        controller.touch(id: id, phase: phase, x: x, y: y)
    }

    /// Let go of the button drag lock is holding.
    func releasePointer() {
        controller.releasePointer()
    }

    func send(_ key: SoftKey) {
        notice = nil
        controller.sendKeys(key.keys, name: key.label)
    }

    func dismissNotice() {
        notice = nil
    }

    // MARK: - Keyboard

    /// Arm a modifier (it goes down on the target and stays down for the
    /// next key or click), or take it back.
    func toggleModifier(_ usage: UInt8) {
        guard isActive else { return }
        let down = !heldModifiers.contains(usage)
        if down {
            heldModifiers.insert(usage)
        } else {
            heldModifiers.remove(usage)
        }
        controller.setKey(usage, down: down)
    }

    /// Press a key of the key bar. Armed modifiers apply to it and are let
    /// go of after it.
    func tapKey(_ usage: UInt8) {
        guard isActive else { return }
        notice = nil
        controller.tapKey(usage, release: Array(heldModifiers))
        heldModifiers = []
    }

    /// The phone's keyboard produced `text`: one character per key as a
    /// rule, more for a paste, dictation or a completed word.
    func typed(_ text: String, layout: KeyboardLayout) {
        guard isActive else { return }
        notice = nil
        if let stroke = keyStroke(character: text, layout: layout) {
            let extra = Array(stroke.modifiers).filter { !heldModifiers.contains($0) }
            controller.tapKey(stroke.usage, with: extra, release: Array(heldModifiers))
            heldModifiers = []
            return
        }
        // Say which characters the target's keyboard doesn't have, rather
        // than typing the rest without them.
        let check = checkText(text: text, layout: layout, options: TypeOptions(speed: .normal, skipBlankLines: false, lineWaitMs: 0))
        guard check.unsupported.isEmpty else {
            notice = "Nothing was sent. \(check.unsupportedText) can't be typed with the \(Receiver.title(layout)) layout."
            return
        }
        releaseModifiers()
        controller.typeText(text, layout: layout)
    }

    private func releaseModifiers() {
        for m in heldModifiers {
            controller.setKey(m, down: false)
        }
        heldModifiers = []
    }

    #if DEBUG
    /// Debug builds only: a canned link, to look at the screens where
    /// there is no Bluetooth (the simulator) or no receiver. Set at launch:
    /// `HIDCAST_DEMO` = `active`, `mac`, `asleep`, `held`, `notice` or `searching`.
    static let demo = ProcessInfo.processInfo.environment["HIDCAST_DEMO"]

    private func applyDemo(_ what: String) {
        phase = what == "searching" ? .searching : .active
        guard phase == .active else { return }
        targetOs = what == "mac" ? .macOs : .windows
        leds = 0b011
        status = DeviceStatus(usbConfigured: true, bootProtocol: false, usbSuspended: what == "asleep")
        rssi = -52
        if what == "held" {
            pointerHeld = 1
            dragLocked = true
        }
        if what == "notice" {
            notice = SendCopy.notSent("Ctrl+Alt+Del", SendCopy.didNotWake)
        }
    }
    #endif

    func appEnteredBackground() {
        guard isRunning else { return }
        resumeWhenActive = true
        holdingKey = false
        // A moment to send ReleaseAll and close before iOS suspends the app.
        // If it doesn't make it, the receiver releases by itself 150 ms after
        // our last frame.
        background = UIApplication.shared.beginBackgroundTask { [weak self] in self?.endBackgroundTask() }
        controller.stop()
    }

    func appBecameActive() {
        endBackgroundTask()
        guard resumeWhenActive, let receiver, let key else { return }
        resumeWhenActive = false
        connect(receiver, key: key)
    }

    private func endBackgroundTask() {
        guard background != .invalid else { return }
        UIApplication.shared.endBackgroundTask(background)
        background = .invalid
    }

    // MARK: - Tests

    func identify() {
        controller.perform { $0.identify() }
        note("Identify: the receiver's light should blink")
    }

    func tapCapsLock() {
        controller.job("Caps Lock") { try $0.sendChord(keys: [Self.capsLock]) }
    }

    func typeHello() {
        controller.job("Type \"hello\"") { try $0.typeText(text: "hello", layout: .enUs, keyDelayMs: nil) }
    }

    /// Hold the A key down on the target, to check that it is released when
    /// the app is killed or the link drops.
    func setHoldingKey(_ on: Bool) {
        holdingKey = on
        controller.perform { on ? $0.keyDown(key: Self.keyA) : $0.keyUp(key: Self.keyA) }
        note(on ? "Holding A on the target" : "Let go of A")
    }

    func releaseAll() {
        holdingKey = false
        heldModifiers = []
        controller.perform { d in
            d.cancelAll()
            d.releaseAll()
        }
        note("Released everything")
    }

    func stressPointer() {
        controller.stressPointer(seconds: 5)
    }

    // MARK: - Updates from the link

    private func apply(_ update: LinkUpdate) {
        switch update {
        case let .phase(p):
            phase = p
            if p != .active {
                holdingKey = false
                notice = nil
                // The receiver let go of everything when the session ended.
                heldModifiers = []
            }
            if p == .idle {
                endBackgroundTask()
            }
        case let .leds(bits): leds = bits
        case let .status(s): status = s
        case let .rssi(r): rssi = r
        case let .targetOs(os): targetOs = os
        case let .canWake(on): canWake = on
        case let .pointer(held, locked):
            pointerHeld = held
            dragLocked = locked
        case let .notice(text):
            notice = text
            note(text)
        case let .stats(s): stats = s
        case let .log(text): note(text)
        }
    }

    private func reset() {
        leds = 0
        status = nil
        rssi = nil
        targetOs = nil
        canWake = false
        stats = LinkStats()
        holdingKey = false
        pointerHeld = 0
        dragLocked = false
        notice = nil
        heldModifiers = []
    }

    private func note(_ text: String) {
        log.append(LogLine(id: nextLine, time: Date(), text: text))
        nextLine += 1
        if log.count > 200 {
            log.removeFirst(log.count - 200)
        }
    }
}
