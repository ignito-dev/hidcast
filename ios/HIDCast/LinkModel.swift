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
        controller.perform { d in
            d.cancelAll()
            d.releaseAll()
        }
        note("Released everything: the app is no longer in front")
    }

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
            }
            if p == .idle {
                endBackgroundTask()
            }
        case let .leds(bits): leds = bits
        case let .status(s): status = s
        case let .rssi(r): rssi = r
        case let .targetOs(os): targetOs = os
        case let .canWake(on): canWake = on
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
    }

    private func note(_ text: String) {
        log.append(LogLine(id: nextLine, time: Date(), text: text))
        nextLine += 1
        if log.count > 200 {
            log.removeFirst(log.count - 200)
        }
    }
}
