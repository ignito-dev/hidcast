import CoreBluetooth
import Foundation
import HIDCastCore

/// Where the link to a receiver stands, for the status banner.
enum LinkPhase: Equatable {
    case idle
    /// Bluetooth is off, not allowed for this app, or not there.
    case bluetoothUnavailable(String)
    case searching
    case connecting
    /// Connected; proving to each other that both hold the key.
    case securing
    case active
    /// The connection ended; trying again shortly.
    case waiting(reason: String)
    /// The connection ended and won't be retried (wrong key, for example).
    case stopped(reason: String)
}

struct LinkStats: Equatable {
    /// Largest write the connection takes (`ATT MTU - 3`).
    var writeLength: Int?
    /// Found by the scan → Bluetooth connected and subscribed.
    var connectMs: UInt64?
    /// Subscribed → key checked on both sides.
    var handshakeMs: UInt64?
    var sentPerSecond = 0
    var receivedPerSecond = 0
}

enum LinkUpdate {
    case phase(LinkPhase)
    case leds(UInt8)
    case status(DeviceStatus)
    case rssi(Int8)
    case targetOs(TargetOs)
    /// The receiver can wake the target from sleep (firmware 0.2.9 and later).
    case canWake(Bool)
    /// Mouse buttons the trackpad holds (1 left, 2 right, 4 middle), and
    /// whether drag lock holds the left one with no finger down.
    case pointer(held: UInt8, dragLocked: Bool)
    /// Something the user has to know about what they just sent.
    case notice(String)
    case stats(LinkStats)
    case log(String)
}

/// What to tell the user when keys could not be sent or may not have
/// arrived. The same sentences as the desktop app's.
enum SendCopy {
    static let asleep = "The target computer is asleep."
    static let notConnected = "The receiver is not plugged into a running computer."
    static let didNotWake = "The target computer did not wake up."
    static let waking = "The target computer was asleep and is waking up."

    /// Why keys sent now would not reach the target, going by what the
    /// receiver last said about its USB side.
    static func unreachable(_ status: DeviceStatus?) -> String? {
        guard let status else { return nil }
        if !status.usbConfigured { return notConnected }
        if status.usbSuspended { return asleep }
        return nil
    }

    /// Why nothing can be sent now, and nothing sent would change that: as
    /// above, except a sleeping target that the receiver can wake.
    static func blocked(_ status: DeviceStatus?, canWake: Bool) -> String? {
        if let status, status.usbConfigured, status.usbSuspended, canWake { return nil }
        return unreachable(status)
    }

    static func notSent(_ name: String, _ why: String) -> String { "\(name) was not sent. \(why)" }
    static func justWoke(_ name: String) -> String { "The target computer just woke up. Send \(name) again." }
    static func unconfirmed(_ name: String, _ status: DeviceStatus?) -> String {
        if let why = unreachable(status) { return "\(name) did not go through. \(why)" }
        return "\(name) may not have arrived. Check before sending it again."
    }
}

/// Owns CoreBluetooth and the timer; `HidcastDriver` (Rust) owns everything
/// else: the handshake, encryption, pacing, heartbeats, and when to retry.
/// This class only does what the driver's events say.
///
/// Everything runs on one serial queue, so frames and events stay in order.
/// Updates for the UI are delivered on the main queue.
final class LinkController: NSObject, @unchecked Sendable {
    private let queue = DispatchQueue(label: "dev.ignito.hidcast.link", qos: .userInteractive)
    private var onUpdate: (@MainActor (LinkUpdate) -> Void)?

    private var central: CBCentralManager?
    private var driver: HidcastDriver?
    private var psk = Data()
    /// The user wants a connection (cleared by `stop` and by a final failure).
    private var wanted = false

    private var peripheral: CBPeripheral?
    private var tx: CBCharacteristic?
    /// Subscribed to the receiver's notifications: the driver has been told
    /// it is connected.
    private var linkUp = false
    /// Why setup was abandoned, for the driver, when we cancel a connection.
    private var setupFailure: String?

    private var timer: DispatchSourceTimer?
    private var retry: DispatchWorkItem?
    private var deadline: DispatchWorkItem?

    private var foundAt: UInt64 = 0
    private var subscribedAt: UInt64 = 0
    private var stats = LinkStats()
    private var sent = 0
    private var received = 0
    private var ticks = 0
    private var jobStarted: [UInt64: (name: String, at: UInt64)] = [:]

    /// The trackpad's gestures, feeding the current driver.
    private var trackpad: HidcastTrackpad?
    /// The control screen is up: the receiver's light shows it. Outlives a
    /// driver (one is made per connection).
    private var controlling = false
    /// The user's pointer speed, as a factor on the default.
    private var pointerSpeed: Float = 1
    private var targetOs: TargetOs = .unknown
    /// What the receiver said in this session.
    private var status: DeviceStatus?
    private var canWake = false
    private var pointerShown: (held: UInt8, locked: Bool) = (0, false)
    /// Keys that wait for a sleeping target to wake up: given up at
    /// `until`, sent at `sendAt` once the target reported awake.
    private var waking: (keys: [Key], name: String, until: UInt64, sendAt: UInt64?)?
    /// Jobs whose failure the user is told about, by name; `woken`: the
    /// target was woken for it first.
    private var keysSent: [UInt64: (name: String, woken: Bool)] = [:]
    /// How long a sleeping target gets to wake up, and how long after it
    /// reports awake before the keys follow (as on the desktop).
    private static let wakeWaitMs: UInt64 = 6000
    private static let wakeSettleMs: UInt64 = 400
    private var stress: (start: UInt64, until: UInt64, sentAtStart: Int, step: Int)?
    private var totalSent = 0

    private static let service = CBUUID(string: serviceUuid())
    private static let txUUID = CBUUID(string: txCharacteristicUuid())
    private static let rxUUID = CBUUID(string: rxCharacteristicUuid())
    private static let searchSeconds = 10.0
    private static let setupSeconds = 8.0

    @MainActor
    func setHandler(_ handler: @escaping @MainActor (LinkUpdate) -> Void) {
        queue.sync { onUpdate = handler }
    }

    // MARK: - Commands (any thread)

    /// Connect to the receiver with this ID and key, and keep it connected.
    func start(devId: UInt64, psk: Data) {
        queue.async {
            self.dropEverything()
            do {
                self.driver = try HidcastDriver(devId: devId, psk: psk)
            } catch {
                self.send(.phase(.stopped(reason: "This receiver's key isn't usable: \(error.localizedDescription)")))
                return
            }
            self.psk = psk
            self.wanted = true
            self.driver?.setControlling(on: self.controlling)
            if let driver = self.driver {
                self.targetOs = .unknown
                self.trackpad = HidcastTrackpad(driver: driver, settings: self.trackpadSettings())
            }
            if let central = self.central {
                self.attempt(central)
            } else {
                // The first use asks for Bluetooth permission; the state
                // callback then starts the search.
                self.central = CBCentralManager(delegate: self, queue: self.queue)
            }
        }
    }

    /// Release everything on the target, then disconnect. No retry.
    func stop() {
        queue.async {
            self.wanted = false
            self.retry?.cancel()
            self.deadline?.cancel()
            self.central?.stopScan()
            guard let driver = self.driver, let p = self.peripheral else {
                self.dropEverything()
                self.send(.phase(.idle))
                return
            }
            if self.linkUp {
                // ReleaseAll goes out first; the driver then asks to close.
                driver.shutdown()
                self.pump()
                // Don't wait for ever if the write never drains.
                self.arm(seconds: 0.5) { self.central?.cancelPeripheralConnection(p) }
            } else {
                self.setupFailure = "cancelled"
                self.central?.cancelPeripheralConnection(p)
                self.dropEverything()
                self.send(.phase(.idle))
            }
        }
    }

    /// Run `body` with the driver on the link queue, then send what it queued.
    func perform(_ body: @escaping (HidcastDriver) -> Void) {
        queue.async {
            guard let driver = self.driver else { return }
            body(driver)
            self.pump()
        }
    }

    /// The control screen came up or went away. The receiver's light is
    /// blue while it is up.
    /// The user's pointer speed: 1 is the default, 2 moves twice as far.
    func setPointerSpeed(_ factor: Float) {
        queue.async {
            self.pointerSpeed = factor
            self.trackpad?.setSettings(settings: self.trackpadSettings())
        }
    }

    private func trackpadSettings() -> TrackpadSettings {
        var s = trackpadDefaults(os: targetOs)
        s.pointerSpeed *= pointerSpeed
        return s
    }

    func setControlling(_ on: Bool) {
        queue.async {
            self.controlling = on
            self.driver?.setControlling(on: on)
            if !on {
                self.trackpad?.reset()
                self.waking = nil
                self.reportPointer()
            }
            self.pump()
        }
    }

    /// One finger on the trackpad changed (`x`, `y` in points).
    func touch(id: UInt64, phase: TouchPhase, x: Float, y: Float) {
        let now = HidcastClock.nowMs()
        queue.async {
            // Without a session nothing is kept for later: a touch made
            // while searching must not click when the link comes up.
            guard let driver = self.driver, driver.isActive(), let pad = self.trackpad else { return }
            pad.touch(id: id, phase: phase, x: x, y: y, nowMs: now)
            self.pump()
            self.reportPointer()
        }
    }

    /// Let go of the buttons the trackpad holds (drag lock).
    func releasePointer() {
        queue.async {
            self.trackpad?.release()
            self.pump()
            self.reportPointer()
        }
    }

    /// Let go of everything on the target and forget the fingers: the app
    /// is no longer in front.
    func releaseEverything() {
        queue.async {
            self.waking = nil
            self.trackpad?.reset()
            self.driver?.cancelAll()
            self.driver?.releaseAll()
            self.pump()
            self.reportPointer()
        }
    }

    /// Send a key combination (`name`: what its button says). A sleeping
    /// target is woken first when the receiver can do that; when it can't,
    /// or there is no running computer, nothing is sent and a notice says why.
    func sendKeys(_ keys: [Key], name: String) {
        queue.async {
            guard let driver = self.driver, driver.isActive() else { return }
            if let why = SendCopy.blocked(self.status, canWake: self.canWake) {
                self.send(.notice(SendCopy.notSent(name, why)))
                return
            }
            if let s = self.status, s.usbSuspended {
                driver.wake()
                self.waking = (keys, name, HidcastClock.nowMs() + Self.wakeWaitMs, nil)
                self.pump()
                return
            }
            self.startKeys(keys, name: name, woken: false)
        }
    }

    private func startKeys(_ keys: [Key], name: String, woken: Bool) {
        guard let driver, driver.isActive() else { return }
        do {
            let id = try driver.sendChord(keys: keys)
            keysSent[id] = (name, woken)
        } catch {
            send(.notice("\(name) was not sent. \(error.localizedDescription)"))
        }
        pump()
    }

    /// A key pressed and let go at once: a key of the key bar, or a
    /// character typed on the phone's keyboard. `with`: modifiers held for
    /// this press only (Shift for a capital). `release`: modifiers the user
    /// armed before it, let go of after it.
    func tapKey(_ usage: UInt8, with extra: [UInt8] = [], release: [UInt8] = []) {
        queue.async {
            guard let driver = self.driver, driver.isActive() else { return }
            for m in extra { driver.keyDown(key: .keyboard(usage: m)) }
            driver.keyDown(key: .keyboard(usage: usage))
            driver.keyUp(key: .keyboard(usage: usage))
            for m in extra + release { driver.keyUp(key: .keyboard(usage: m)) }
            self.pump()
        }
    }

    /// Hold a key down on the target, or let go of it (a modifier armed in
    /// the key bar).
    func setKey(_ usage: UInt8, down: Bool) {
        queue.async {
            guard let driver = self.driver, driver.isActive() else { return }
            if down {
                driver.keyDown(key: .keyboard(usage: usage))
            } else {
                driver.keyUp(key: .keyboard(usage: usage))
            }
            self.pump()
        }
    }

    /// Type text that is more than one key press (a paste, dictation, a
    /// word the keyboard completed). Not typed into a target that is asleep:
    /// one the receiver can wake is only woken.
    func typeText(_ text: String, layout: KeyboardLayout) {
        queue.async {
            guard let driver = self.driver, driver.isActive() else { return }
            if let why = SendCopy.blocked(self.status, canWake: self.canWake) {
                self.send(.notice("Nothing was sent. \(why)"))
                return
            }
            if let s = self.status, s.usbSuspended {
                driver.wake()
                self.pump()
                self.send(.notice("Nothing was sent. \(SendCopy.waking)"))
                return
            }
            do {
                let id = try driver.typeText(text: text, layout: layout, keyDelayMs: nil)
                self.keysSent[id] = ("What you typed", false)
            } catch {
                self.send(.notice("Nothing was sent. \(error.localizedDescription)"))
            }
            self.pump()
        }
    }

    /// Keys waiting for the target to wake up: send them once it has,
    /// give up when it takes too long.
    private func checkWaking(_ now: UInt64) {
        guard let w = waking else { return }
        if let at = w.sendAt {
            if now >= at {
                waking = nil
                startKeys(w.keys, name: w.name, woken: true)
            }
        } else if now >= w.until {
            waking = nil
            send(.notice(SendCopy.notSent(w.name, SendCopy.didNotWake)))
        }
    }

    private func reportPointer() {
        let now = (trackpad?.heldButtons() ?? 0, trackpad?.dragLocked() ?? false)
        if now != pointerShown {
            pointerShown = now
            send(.pointer(held: now.0, dragLocked: now.1))
        }
    }

    /// Start a chord / typing job and time it (logged when it finishes).
    func job(_ name: String, _ body: @escaping (HidcastDriver) throws -> UInt64) {
        queue.async {
            guard let driver = self.driver else { return }
            do {
                let id = try body(driver)
                self.jobStarted[id] = (name, HidcastClock.nowMs())
            } catch {
                self.send(.log("\(name): \(error.localizedDescription)"))
            }
            self.pump()
        }
    }

    /// Move the pointer in a small circle for `seconds` as fast as the link
    /// allows, to measure how many frames per second get through.
    func stressPointer(seconds: Double) {
        queue.async {
            guard self.linkUp else { return }
            let now = HidcastClock.nowMs()
            self.stress = (now, now + UInt64(seconds * 1000), self.totalSent, 0)
            self.send(.log("Pointer test: \(Int(seconds)) s…"))
        }
    }

    // MARK: - Connecting

    private func attempt(_ central: CBCentralManager) {
        guard wanted else { return }
        guard central.state == .poweredOn else {
            send(.phase(.bluetoothUnavailable(Self.describe(central.state))))
            return
        }
        // Always scan, never reconnect to a remembered peripheral: the
        // receiver changes its Bluetooth address when it restarts and every
        // 15 minutes, and its advertisement is how we know it holds our key.
        peripheral = nil
        send(.phase(.searching))
        central.scanForPeripherals(
            withServices: [Self.service],
            options: [CBCentralManagerScanOptionAllowDuplicatesKey: true]
        )
        arm(seconds: Self.searchSeconds) {
            central.stopScan()
            self.driver?.onConnectFailed(nowMs: HidcastClock.nowMs(), message: "the receiver wasn't found")
            self.pump()
        }
    }

    /// Give up on a connection that is being set up.
    private func abandonSetup(_ reason: String) {
        guard let p = peripheral else { return }
        setupFailure = reason
        central?.cancelPeripheralConnection(p)
    }

    /// The connection (or the attempt) is over: tell the driver.
    private func linkEnded(_ error: Error?) {
        deadline?.cancel()
        stopTimer()
        let wasUp = linkUp
        linkUp = false
        tx = nil
        peripheral = nil
        stress = nil
        sessionOver()
        let now = HidcastClock.nowMs()
        if wasUp {
            driver?.onDisconnected(nowMs: now)
        } else {
            let why = setupFailure ?? error?.localizedDescription ?? "the connection dropped while it was being set up"
            driver?.onConnectFailed(nowMs: now, message: why)
        }
        setupFailure = nil
        pump()
    }

    /// What belonged to the session that just ended.
    private func sessionOver() {
        waking = nil
        keysSent.removeAll()
        status = nil
        canWake = false
        trackpad?.reset()
        reportPointer()
    }

    private func dropEverything() {
        sessionOver()
        trackpad = nil
        retry?.cancel()
        deadline?.cancel()
        stopTimer()
        central?.stopScan()
        if let p = peripheral {
            central?.cancelPeripheralConnection(p)
        }
        peripheral = nil
        tx = nil
        linkUp = false
        setupFailure = nil
        stress = nil
        jobStarted.removeAll()
        driver = nil
        stats = LinkStats()
    }

    // MARK: - Driver pump

    /// Send every frame that is due, then act on the driver's events.
    private func pump() {
        guard let driver else { return }
        let now = HidcastClock.nowMs()
        if linkUp, let p = peripheral, let tx {
            // iOS reports no completion for these writes: only send while
            // it says it has room, so nothing queues up behind the radio.
            while p.canSendWriteWithoutResponse, let frame = driver.nextFrame(nowMs: now) {
                p.writeValue(frame, for: tx, type: .withoutResponse)
                sent += 1
                totalSent += 1
            }
        }
        while let event = driver.pollEvent() {
            handle(event, driver)
        }
    }

    private func handle(_ event: DriverEvent, _ driver: HidcastDriver) {
        switch event {
        case .active:
            stats.handshakeMs = HidcastClock.nowMs() - subscribedAt
            send(.stats(stats))
            send(.phase(.active))
            send(.log("Connected: key checked in \(stats.handshakeMs ?? 0) ms"))
        case .closeConnection:
            if let p = peripheral {
                central?.cancelPeripheralConnection(p)
            } else {
                driver.onDisconnected(nowMs: HidcastClock.nowMs())
            }
        case let .disconnected(_, message, reconnectInMs, _):
            send(.log("Disconnected: \(message)"))
            guard wanted else {
                dropEverything()
                send(.phase(.idle))
                return
            }
            guard let ms = reconnectInMs else {
                wanted = false
                send(.phase(.stopped(reason: message)))
                return
            }
            send(.phase(.waiting(reason: message)))
            let work = DispatchWorkItem { [weak self] in
                guard let self, let central = self.central else { return }
                self.attempt(central)
            }
            retry = work
            queue.asyncAfter(deadline: .now() + .milliseconds(Int(ms)), execute: work)
        case let .leds(bits):
            send(.leds(bits))
        case let .status(status):
            self.status = status
            if var w = waking, w.sendAt == nil, status.usbConfigured, !status.usbSuspended {
                w.sendAt = HidcastClock.nowMs() + Self.wakeSettleMs
                waking = w
            }
            send(.status(status))
        case let .linkQuality(rssi):
            send(.rssi(rssi))
        case let .targetOs(os):
            // The target's defaults (a Mac reverses the wheel itself) at
            // the user's pointer speed.
            targetOs = os
            trackpad?.setSettings(settings: trackpadSettings())
            send(.targetOs(os))
        case let .canWake(on):
            canWake = on
            send(.canWake(on))
        case .jobProgress:
            break
        case let .jobDone(job, outcome):
            if let sent = keysSent.removeValue(forKey: job), case .failed = outcome, driver.isActive() {
                // Still connected, so the receiver did not confirm the keys.
                send(.notice(sent.woken ? SendCopy.justWoke(sent.name) : SendCopy.unconfirmed(sent.name, status)))
            }
            guard let started = jobStarted.removeValue(forKey: job) else { return }
            let ms = HidcastClock.nowMs() - started.at
            switch outcome {
            case .done: send(.log("\(started.name): done in \(ms) ms"))
            case .cancelled: send(.log("\(started.name): cancelled"))
            case let .failed(message): send(.log("\(started.name): \(message)"))
            }
        }
    }

    // MARK: - Timers

    private func startTimer() {
        let t = DispatchSource.makeTimerSource(queue: queue)
        t.schedule(deadline: .now(), repeating: .milliseconds(10), leeway: .milliseconds(1))
        t.setEventHandler { [weak self] in self?.tick() }
        t.resume()
        timer = t
        sent = 0
        received = 0
        ticks = 0
    }

    private func stopTimer() {
        timer?.cancel()
        timer = nil
    }

    private func tick() {
        guard let driver else { return }
        let now = HidcastClock.nowMs()
        if var s = stress {
            if now < s.until {
                // A 16-step circle, so the pointer ends where it started.
                let a = Double(s.step % 16) / 16 * 2 * Double.pi
                driver.mouseMove(dx: Int32((cos(a) * 6).rounded()), dy: Int32((sin(a) * 6).rounded()))
                s.step += 1
                stress = s
            } else {
                let frames = totalSent - s.sentAtStart
                let seconds = Double(now - s.start) / 1000
                send(.log(String(format: "Pointer test: %d frames, %.0f per second", frames, Double(frames) / max(seconds, 0.001))))
                stress = nil
            }
        }
        // Fires a tap's click once the wait for a second tap is over.
        trackpad?.tick(nowMs: now)
        checkWaking(now)
        driver.tick(nowMs: now)
        pump()
        reportPointer()
        ticks += 1
        if ticks >= 100 {
            stats.sentPerSecond = sent
            stats.receivedPerSecond = received
            send(.stats(stats))
            sent = 0
            received = 0
            ticks = 0
        }
    }

    private func arm(seconds: Double, _ body: @escaping () -> Void) {
        deadline?.cancel()
        let work = DispatchWorkItem(block: body)
        deadline = work
        queue.asyncAfter(deadline: .now() + seconds, execute: work)
    }

    // MARK: - Reporting

    private func send(_ update: LinkUpdate) {
        guard let onUpdate else { return }
        DispatchQueue.main.async {
            MainActor.assumeIsolated { onUpdate(update) }
        }
    }

    private static func describe(_ state: CBManagerState) -> String {
        switch state {
        case .poweredOff: "Bluetooth is off. Turn it on in Settings or Control Centre."
        case .unauthorized: "HIDCast isn't allowed to use Bluetooth. Allow it in Settings → Privacy & Security → Bluetooth."
        case .unsupported: "This device has no Bluetooth LE (the simulator has none either)."
        case .resetting: "Bluetooth is restarting…"
        default: "Waiting for Bluetooth…"
        }
    }
}

// MARK: - CoreBluetooth

extension LinkController: CBCentralManagerDelegate, CBPeripheralDelegate {
    func centralManagerDidUpdateState(_ central: CBCentralManager) {
        if central.state == .poweredOn {
            if wanted, peripheral == nil {
                retry?.cancel()
                attempt(central)
            }
        } else {
            // Bluetooth went away: any connection is gone without a callback.
            central.stopScan()
            if peripheral != nil {
                linkEnded(nil)
            }
            if wanted {
                retry?.cancel()
                deadline?.cancel()
                send(.phase(.bluetoothUnavailable(Self.describe(central.state))))
            }
        }
    }

    func centralManager(
        _ central: CBCentralManager,
        didDiscover peripheral: CBPeripheral,
        advertisementData: [String: Any],
        rssi RSSI: NSNumber
    ) {
        // The receiver proves it holds our key in its manufacturer data;
        // any other HIDCast receiver nearby is ignored.
        guard self.peripheral == nil, wanted,
              let data = advertisementData[CBAdvertisementDataManufacturerDataKey] as? Data,
              advertMatches(manufacturerData: data, psk: psk)
        else { return }
        central.stopScan()
        self.peripheral = peripheral
        peripheral.delegate = self
        foundAt = HidcastClock.nowMs()
        send(.phase(.connecting))
        send(.log("Found the receiver (\(RSSI) dBm)"))
        central.connect(peripheral)
        arm(seconds: Self.setupSeconds) { self.abandonSetupOrFail("connecting took too long") }
    }

    /// A pending connection gives no callback when cancelled, so finish it here.
    private func abandonSetupOrFail(_ reason: String) {
        guard let p = peripheral, !linkUp else { return }
        setupFailure = reason
        central?.cancelPeripheralConnection(p)
        if p.state != .connected {
            linkEnded(nil)
        }
    }

    func centralManager(_ central: CBCentralManager, didConnect peripheral: CBPeripheral) {
        guard peripheral === self.peripheral else { return }
        peripheral.discoverServices([Self.service])
    }

    func centralManager(_ central: CBCentralManager, didFailToConnect peripheral: CBPeripheral, error: Error?) {
        guard peripheral === self.peripheral else { return }
        linkEnded(error)
    }

    func centralManager(_ central: CBCentralManager, didDisconnectPeripheral peripheral: CBPeripheral, error: Error?) {
        guard peripheral === self.peripheral else { return }
        linkEnded(error)
    }

    func peripheral(_ peripheral: CBPeripheral, didDiscoverServices error: Error?) {
        guard peripheral === self.peripheral else { return }
        guard let service = peripheral.services?.first(where: { $0.uuid == Self.service }) else {
            abandonSetup("the receiver doesn't offer the HIDCast service")
            return
        }
        peripheral.discoverCharacteristics([Self.txUUID, Self.rxUUID], for: service)
    }

    func peripheral(_ peripheral: CBPeripheral, didDiscoverCharacteristicsFor service: CBService, error: Error?) {
        guard peripheral === self.peripheral else { return }
        let all = service.characteristics ?? []
        guard let tx = all.first(where: { $0.uuid == Self.txUUID }),
              let rx = all.first(where: { $0.uuid == Self.rxUUID })
        else {
            abandonSetup("the receiver's HIDCast service is incomplete")
            return
        }
        let length = peripheral.maximumWriteValueLength(for: .withoutResponse)
        stats.writeLength = length
        guard length >= Int(minWriteLength()) else {
            abandonSetup("this connection carries \(length) bytes per write; HIDCast needs \(minWriteLength())")
            return
        }
        self.tx = tx
        peripheral.setNotifyValue(true, for: rx)
    }

    func peripheral(_ peripheral: CBPeripheral, didUpdateNotificationStateFor characteristic: CBCharacteristic, error: Error?) {
        guard peripheral === self.peripheral, characteristic.uuid == Self.rxUUID, !linkUp else { return }
        guard characteristic.isNotifying else {
            abandonSetup(error?.localizedDescription ?? "the receiver refused notifications")
            return
        }
        deadline?.cancel()
        linkUp = true
        subscribedAt = HidcastClock.nowMs()
        stats.connectMs = subscribedAt - foundAt
        stats.handshakeMs = nil
        send(.stats(stats))
        send(.phase(.securing))
        driver?.onConnected(nowMs: subscribedAt)
        startTimer()
        pump()
    }

    func peripheral(_ peripheral: CBPeripheral, didUpdateValueFor characteristic: CBCharacteristic, error: Error?) {
        guard peripheral === self.peripheral, linkUp, characteristic.uuid == Self.rxUUID,
              let frame = characteristic.value
        else { return }
        received += 1
        driver?.onNotify(frame: frame, nowMs: HidcastClock.nowMs())
        pump()
    }

    func peripheralIsReady(toSendWriteWithoutResponse peripheral: CBPeripheral) {
        guard peripheral === self.peripheral else { return }
        pump()
    }
}
