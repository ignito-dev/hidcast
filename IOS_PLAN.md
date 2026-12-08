# HIDCast iOS App: Plan (v1)

Universal SwiftUI app (iOS/iPadOS 17+) for iPhone and iPad. The phone is just another BLE central
holding a receiver's PSK. The dongle and protocol don't change. Android isn't planned yet, but the
shared Rust core is shaped so a Kotlin app can reuse it.

**Decisions:** shared Rust core through UniFFI, BLE in Swift (CoreBluetooth, not btleplug), and
pairing by a QR code that carries **only the key** (dev_id, PSK, name). The QR code is a copy of
the receiver's current key: it works until the receiver gets a new key, not just once (§2). Settings and macros are set up on the phone.

**Built so far:** `hidcast-core` and `hidcast-ffi` (the driver, the pairing codec, advert
matching), the Swift package `ios/HIDCastCore` around the generated bindings, and
`scripts/build-ios-core.sh`, and the M1 test app in `ios/` (add a receiver by ID and key,
connect, run link tests; see `ios/README.md`). For M2, the trackpad gesture mapper
(`hidcast_core::trackpad`, exported as `HidcastTrackpad`) is built and tested against the
driver, and the Control screen has the status card, the trackpad, the keyboard with its key
bar, the soft keys and the lock lights (`ios/HIDCast/ControlView.swift`, `KeyboardView.swift`).
M2 has driven a Mac from an iPhone 17 Pro through the MDK dongle (6 December 2026: trackpad,
keyboard, key bar, soft keys, lock lights, the dongle's blue light); a Windows target is still to
be checked. For M3, the desktop makes invites (**Pair a phone…** and `hidcast receivers share`,
§2) and the phone's Add a receiver scans one and saves the key
(`ios/HIDCast/AddReceiverView.swift`). After
that: the rest of the screens (§3).

## 1. Architecture

**A sync, sans-IO Rust core. Swift owns CoreBluetooth and the timers. No tokio on mobile.**

### Crates

| Crate | Role for mobile |
|---|---|
| `hidcast-capture` | Holds the typing layouts (`capture::layout`; `hidcast-link` re-exports them for the desktop). No feature flag needed: on iOS the OS backends are compiled out and the stub `Unsupported` backend is used. Mobile reuses `HidKey`, `layout`, `hotkey` and the router. |
| `hidcast-macros` | `tokio`, `tokio-util`, `directories` and the `hidcast-link` runner sit behind a default `desktop` feature. Mobile uses `Step`, parse, softkeys, validate and describe. |
| **`hidcast-core`** (std) | `Driver` (the sans-IO session driver and job runner), the pairing codec, advert matching, GATT UUIDs, `target` (effective OS, OS-aware command chords), `typing` (planning "type text") and `trackpad` (touch gestures → mouse input); the desktop app uses `target` and `typing` from here too. Depends on proto, capture and macros without `desktop`. |
| **`hidcast-ffi`** | Thin UniFFI 0.33 proc-macro wrappers (staticlib for iOS, cdylib for `uniffi-bindgen --library`), so UniFFI stays out of `core`. An Android app could later build the same crate with Kotlin bindings. |

### `Driver` (one per receiver, kept across reconnects)

```
new(cfg) · on_connected(now) · on_connect_failed(now, msg) · on_disconnected(now)
on_notify(frame, now) · tick(now)              // ~10 ms timer from Swift
next_frame(now) -> Option<frame>               // call while canSendWriteWithoutResponse
poll_event() -> Option<Event>                  // Active, CloseConnection,
                                               // Disconnected{reason, reconnect_in_ms, rescan},
                                               // Leds, Status, LinkQuality, TargetOs, CanWake,
                                               // JobProgress, JobDone
is_active · is_busy · can_wake
key_down/key_up(HidKey) · mouse_move · mouse_button · scroll
release_all · identify · shutdown · start
set_controlling(bool)                          // the receiver's light: blue while controlling
wake                                           // wake a sleeping target, if the receiver can
send_chord(keys) · type_text(text, layout, delay) · run_macro(macro, layout, gap) -> JobId
cancel(JobId) · cancel_all
```

The driver owns the reconnect policy (backoff, "3 rejects before giving up", when to scan
again), so Swift only does what the events say. The FFI adds batch calls (`frames_due`,
`events`) to cut FFI crossings. The module docs of `crates/hidcast-core/src/driver.rs` are the
reference; in short:

- **How it works:** it wraps proto's `HostEndpoint`, tracks what the user holds (keyboard, mouse
  buttons, consumer, system) and turns input into frames when `next_frame` is called and the
  frame budget allows.
- **Sending:** every key and button press and release is kept, in the order it was made across
  keyboard, media keys and mouse buttons. A touch UI reports a tap as down and up in one
  callback, before any frame can go out; it still reaches the target as a press and a release.
  Only a full queue (64 transitions) falls back to the final state of each interface, which
  loses taps but never leaves a key held. Mouse motion and scrolling add up until there is room.
  With nothing else to send, a heartbeat goes out after 50 ms. Input made while not connected is
  not replayed: a new session asserts only what is held at that moment.
- **Jobs** (chords, typing, macros) expand into timed reports plus `Sync`, and each step waits
  up to 1 s for its `SyncAck`, as on the desktop. While a job runs it owns the keyboard, consumer
  and system reports. What the user holds meanwhile is tracked and sent when the last job
  finishes, fails or is cancelled; a key pressed and released entirely during a job is never
  sent. The mouse stays live.
- **Newer firmware only:** `Controlling` goes only to a receiver that announced it (firmware
  0.2.8 and later) and `Wake` only to one that said `CanWake(true)` (0.2.9 and later): older
  firmware ends the session on a message it can't decode. What a receiver said is forgotten
  with its session.
- **Other rules it handles:** the handshake deadline (3 s from `on_connected`; the receiver's
  own limit is 2 s) and the "3 Rejects before final" rule.
- **Write pacing:** iOS gives no completion for write-without-response, so the driver caps output
  with a token bucket: 2 frames back to back, refilled by one every 8 ms (about 2 frames per iOS
  connection interval; both configurable), gated by `canSendWriteWithoutResponse`. This stops a
  backlog building in CoreBluetooth's queue.
- **Free function:** `advert_matches(manufacturer_data, psk) -> bool` wraps `adv::matches` for
  one key. `manufacturer_data` is `kCBAdvDataManufacturerData` as CoreBluetooth gives it,
  company ID included; Swift calls it for each stored receiver.

**Shutdown and start.** `shutdown()` stays in effect until `start()`: after it the driver
answers any `on_connected` with `CloseConnection`, sends nothing and schedules no reconnect, so
a CoreBluetooth callback that arrives late cannot reopen the session. Swift calls `start()` when
the user (or the return to the foreground) asks for the session again, and then scans or
connects as on first launch, unless `is_active()` is still true; a new driver needs no
`start()`. With nothing connected, the `CloseConnection` that `shutdown()` emits means: stop the
scan, `cancelPeripheralConnection` on a pending connect, and cancel the reconnect timer;
`Disconnected{Closed}` is reported once per shutdown.

**Failed connects.** A failed connect (`on_connect_failed`) comes back with `rescan = true`: the
receiver takes a new random address at every start and every 15 minutes while it advertises
unconnected, so a `CBPeripheral` that does not connect is dropped and the next attempt scans.
Only a link lost after an active session retries the cached peripheral once without a scan.
CoreBluetooth never times out a pending connect, so Swift runs its own timer (about 6 s for a
cached peripheral, as the desktop does), calls `cancelPeripheralConnection` and then
`on_connect_failed`.

The app is still simpler than this allows: it makes a new driver for every connection (so it
never needs `start()`), never keeps a peripheral, and scans before every attempt, with its own
limits of 10 s for the search and 8 s for the setup.

**Soft keys and a sleeping target** follow the desktop: the key is refused with a one-line
notice when the target can't take it (asleep and the receiver can't wake it, or no running
computer), a target the receiver can wake is woken first and the key follows once it reports
awake (up to 6 s), and the buttons are off while nothing can be sent. That logic is in
`LinkController.sendKeys`, the sentences in `SendCopy`.

### Threading

- One `CBCentralManager` on a serial `DispatchQueue`. A 10 ms `DispatchSourceTimer` on the same
  queue calls `tick` and drains `next_frame`.
- UI events hop onto that queue. The UniFFI object holds a `Mutex`.
- Swift schedules the reconnect the driver asks for (backoff 250 ms to 5 s, computed in Rust).

### Build

- `scripts/build-ios-core.sh` (runs on a Mac):
  1. `cargo build` of `hidcast-ffi` for `aarch64-apple-ios` and `aarch64-apple-ios-sim`
     (release, or `PROFILE=dev`).
  2. `uniffi-bindgen generate --library` to produce the Swift bindings.
  3. `xcodebuild -create-xcframework`, then put the result in the local Swift package
     `ios/HIDCastCore/` (binaryTarget plus generated Swift).
- The Xcode project is generated by XcodeGen from `ios/project.yml`, so it can be reviewed and
  edited on Linux.
- To build the app: `scripts/build-ios-core.sh`, then `cd ios && xcodegen` and open
  `HIDCast.xcodeproj` (or `xcodebuild -scheme HIDCast`). Your signing team goes in
  `ios/Config/Local.xcconfig` (`DEVELOPMENT_TEAM = …`, not committed). `xcodebuild test` runs
  the unit tests and one UI walkthrough in the simulator, which has no Bluetooth: the link
  itself needs a real device.
- CI's `ios-core` job (macOS) runs the script and compiles the Swift package for the iOS
  simulator; it does not build the app. On Linux, `cargo check --target aarch64-apple-ios -p
  hidcast-ffi` type-checks the core by hand: every dependency is pure Rust, so no SDK is needed.

## 2. Pairing (QR) and security

**What pairing is.** An invite is a QR code that holds a copy of the receiver's current key,
the long-lived one in its key page, in the clear. Whoever scans or photographs it has that key,
until the receiver is given a new one (desktop **Replace key…**). Nothing is redeemed, counted
or expired, on the phone, the desktop or the receiver. The UI says so wherever it shows an
invite, and takes it off the screen again.

**No typed code (the owner's decision, 6 December 2026).** The first design sealed the key under
an 8-character code shown after the QR code, so that one photo or screenshot of the QR code was
useless. It was built (`HIDCAST1:`), tried, and dropped the same day as one step too many; it was
never released. What that gives up: a QR code caught by a camera, a screen share or a screenshot
is now enough to control the target. What limits it: the QR code shows only when asked for, the
dialog closes itself after 5 minutes, the terminal clears it, and **Replace key…** ends every
copy.

**Payload.** The format is defined in `crates/hidcast-core/src/pairing.rs` and pinned byte for
byte by `VECTOR` there, which was checked against an independent implementation. This is a
summary of it, not a second definition. `HIDCAST2:` is followed by Crockford base32 (uppercase,
so the QR uses alphanumeric mode) of:

```
body  = dev_id (8 bytes, little endian) ‖ psk(32) ‖ name_len(1) ‖ name (UTF-8, ≤ 32 bytes)
check = SHA-256("hidcast pair v2" ‖ body)[..4]
```

At most 133 characters, a version 6 QR code. The check tells a damaged or cut-off text from a
good one; it is not a secret. Scanning happens only inside the app: there's no URL scheme, so
the system Camera and other scanners never handle it. A text that starts `HIDCAST<n>:` with
another number is reported as another version of HIDCast.

**Desktop (built).** The codec is `hidcast-core::pairing`, so the desktop and the phone share
one implementation and one test vector.

- Settings → Receiver has **"Pair a phone…"** (`gui/pairing.rs`), which works without the dongle
  plugged in, and so does the view of a receiver plugged into the computer. While the dialog is
  open the desktop drops its own Bluetooth link to that receiver (one connection at a time), so
  the phone connects right after the scan. A receiver on the computer's USB reports its link
  (`GET_LINK`, firmware 0.2.11), and the dialog then says "Paired with your phone" in place of the
  QR code, in a dialog of the same size. It shows the QR code with "This QR code is the key: anyone who scans or
  photographs it can control <receiver>, until its receiver is given a new key." It closes
  itself after 5 minutes. Closing the dialog only takes the invite off the screen: a copy that
  was photographed or saved stays valid.
- `hidcast receivers share <name>` prints a half-block QR code, black on white whatever the
  terminal's colours, waits for Enter, and clears the screen and its scrollback. It refuses to
  run outside a terminal.
- The QR grid comes from the `qrcode` crate (`qr.rs`).

**Phone:**

- VisionKit's `DataScannerViewController` scans the QR code, Rust reads it, and the user
  confirms the name.
- The PSK goes in the Keychain: service `hidcast.psk`, account = dev_id hex,
  `kSecAttrAccessibleWhenUnlockedThisDeviceOnly`, not synchronizable, so it never reaches iCloud.
- Settings that aren't secret (layout, target-OS override, typing speed, phone
  macros) are stored as JSON in Application Support.
- If the dev_id is already known with another key, the screen says so and the button reads
  "Replace key"; the receiver's settings on the phone stay.
- A QR code that isn't an invite is named as such and scanning goes on. Without a camera, or
  without permission to use it, the screen says why; typing the ID and key by hand stays
  available either way.

**Revocation:**

- "Forget receiver" on the phone deletes its Keychain item.
- For a lost phone, or an invite that may have been copied, use desktop **Replace key…** (needs
  USB), then share the new key with the other controllers. This affects every controller holding
  the key, and the UI says so. It is the only revocation there is.
- Per-controller keys are out of scope for v1.

## 3. Screens

**Status banner:** always visible and colour-coded, following PLAN.md §5c:

- *Searching*
- *Connected*
- **Controlling <target>** (a lit blue light and a blue cast on the status card, blue being the
  colour of the receiver's light while it is controlled; the trackpad's edge is blue too)
- *Released (reason)*: link lost, app left the foreground, or typing stopped

Held mouse buttons, sticky modifiers and running jobs show as chips, each with an ✕ to clear it.

**Look** (the owner's direction, 6 December 2026: more like Apple's own apps, the blue less
glaring, a trackpad with texture). The blue is a tint and a light, not a filled slab; it is
lighter on a dark screen. The trackpad is a field of fine dots that light up blue under each
finger. Keys are keycaps (rounded, with a lower edge, a tick when pressed), a held modifier is
the one filled blue thing. Key rows fade out where they scroll on. The system's own controls,
lists and sheets are used everywhere else. When the phone's keyboard comes or goes, the screen
moves with it as one piece: the soft keys fade and slide with the keyboard's own motion, and
the trackpad's dots stay where they are while it changes height.

1. **Receivers:** there is no list screen (the owner's decision, 6 December 2026). The app opens
   on the control screen of the receiver used last, or the only one, and connects. The title of
   that screen is a menu: the saved receivers, the one in use ticked, and **Add a receiver…**.
   **Forget this receiver…** is under More. With no receiver yet, the first screen says how to
   add one. Not built: found/not found and signal strength per receiver in that menu. If a
   receiver isn't found: "Is another computer connected to it? The receiver accepts one
   controller at a time."
2. **Control** (the first screen):
   - **Trackpad:** 1 finger moves; tap = left click; 2-finger tap = right click; 2-finger drag =
     scroll; double-tap-hold = drag. A drag-lock toggle shows as a chip. Pointer speed is a
     setting (More → Pointer speed, one for all receivers). A touch that starts on the trackpad
     stays the trackpad's: no swipe from the screen's edge takes it over.
   - **Keyboard:** a hidden text input with autocorrect, smart quotes and smart dashes off. Text is
     typed through the target layout, chosen per receiver (More → Target's keyboard layout): one
     character is one key press (`key_stroke`), anything longer (a paste, dictation, a swiped word)
     is a typing job, and a character the layout doesn't have is refused in words. A key bar holds
     Esc, Tab, the modifiers named as on the target's keyboard, arrows, navigation keys and
     F1–F12. A modifier is held down on the target from its tap until the next key, so it also
     applies to a click; tapping it again lets go.
   - **Soft keys:** from `softkeys::soft_keys(os)`, so Ctrl+Alt+Del, Win+L and the rest.
   - **Macros:** the built-in set plus phone macros. Each shows what it will send and asks for
     confirmation the first time it runs on a target.
   - **Type clipboard:** preview, check for unsupported characters, time estimate, confirm, then
     progress with Cancel.
   - Lock LEDs and a target-OS badge (detected or overridden).
3. **iPad hardware mode:** a **"Control with this keyboard"** button.
   - `GCKeyboard` key events (`GCKeyCode` values are already HID usages) feed the capture router.
     `GCMouse` deltas arrive with `prefersPointerLocked`.
   - Exit with a double-tap of Right ⌥, both Shift keys held (the desktop hotkey logic,
     reused), or a touch on the big **Stop** button.
   - Chords iPadOS keeps for itself (⌘Tab, Globe, ⌘Space) are covered by the soft keys.
4. **Receiver settings:** name, layout, target OS, typing speed, phone macros (a TOML
   editor validated by the core), Forget.

**Lifecycle:**

- App becomes inactive: `release_all`, cancel jobs, leave hardware mode.
- App goes to the background: `shutdown()`, which cancels jobs, sends `ReleaseAll` and then asks
  for the connection to be closed. Back in the foreground: `start()`, then scan and connect.
- If iOS suspends the app before that, the dongle's 150 ms failsafe releases everything.
- No background BLE and no state restoration.

## 4. Milestones

| | Scope | Exit criteria |
|---|---|---|
| **M0** ✅ | Feature-gating, `hidcast-core`, `hidcast-ffi`, pairing codec | Desktop is unchanged and tests pass. A loopback test runs the `Driver` against proto's `DeviceEndpoint` (handshake, heartbeat, pacing, chord + SyncAck, type_text, macros, timeouts, rejects, reconnect). A pairing vector checked against an independent Python implementation. `cargo check`/clippy for iOS pass on Linux; the CI `ios-core` job builds the XCFramework and compiles the Swift package on macOS. |
| **M1** ✅ | Test app: scan, match, connect, handshake | The iPhone connects using a key entered by hand. The LED blinks on Identify. LEDs and target OS show. Killing the app releases keys within 150 ms. MTU, connection interval and frames per interval are measured. |
| **M2** | Touch remote | Trackpad, keyboard, soft keys and lock LEDs drive a Windows and a macOS target. Backgrounding releases everything. |
| **M3** | QR pairing, desktop and phone | GUI and CLI share works. A wrong code is rejected. The key is only in the Keychain (checked after an iCloud backup restored to a new device). |
| **M4** | iPad hardware keyboard and pointer lock | Full typing including modifiers and F-keys, relative mouse movement, and all three exit paths work. |
| **M5** | Macros, type clipboard, polish, TestFlight | A 2 kB paste is typed correctly at the default speed. Cancel works mid-macro. A TestFlight build is installed. |

**M1 checks** (6 December 2026: iPhone 17 Pro, the MDK dongle with release firmware 0.2.6
plugged into a Mac, core 0.2.14):

- Connects with a key handed over from the Mac at launch (`ios/README.md`). Bluetooth connect
  842 ms, key check 60 ms, 244 bytes per write.
- The pointer test sends 100 frames/s: one for each 10 ms tick, so nothing queues up behind the
  radio.
- The target shows as macOS; USB state and signal strength show.
- Identify, typing, holding a key and "Release everything" work.
- Caps Lock reaches the Mac and the app's Caps light follows it (the 150 ms hold from 0.2.2,
  then numbered 2.2.1: macOS ignores a Caps Lock tap shorter than about 80 ms). macOS keeps Caps Lock for each
  keyboard separately, so it covers what the receiver types and nothing else: the Mac's own
  keyboard stays in lower case and its Caps Lock light stays off.
- A held key stops at once when the app is killed and when it goes to the background, and the
  app reconnects by itself on return. "At once" is by eye: the 150 ms was not timed.

Not read in that run: the idle frame rate. On the nice!nano clone with firmware 0.2.2 (a board
no longer supported) it was 20 frames/s, the 50 ms heartbeat, and Bluetooth connect took about
1.1 s.

**Connection interval** (the same day, development firmware 0.2.7 with `usb-log`): the phone
connects at 30 ms with a 0.72 s supervision timeout. The receiver then asks for 7.5–15 ms, and
within a second the phone moves to 15 ms with a 2 s timeout and no latency; the ATT MTU is 247.
At 15 ms the pointer test's 100 frames/s is 1.5 frames per interval, and the 50 ms heartbeat
is one frame in about three intervals. This Mac, as the controller, gives the same figures.

iOS doesn't show the interval, so it is read on the receiver: build the firmware with `usb-log`
(`./firmware/build.sh mdkdongle usb-log`) and read the `ble: conn params` lines on its serial
port.

## 5. Risks and open questions

- **Connection interval:** measured in M1 on one phone (§4): the iPhone 17 Pro takes the
  receiver's request for 7.5–15 ms and runs at 15 ms with a 2 s supervision timeout. The request
  is outside Apple's Accessory Design Guidelines (min ≥ 15 ms, min + 15 ≤ max), so another
  device or iOS version may refuse it and stay at 30 ms. There, 50 ms heartbeats against the
  150 ms failsafe leave about 2 lost intervals of margin.
- **MTU:** a frame is at most 70 bytes (`MAX_FRAME_LEN`), which needs an ATT MTU of 73. iOS
  usually negotiates 185, but check `maximumWriteValueLength(.withoutResponse)` against
  `min_write_length()` on connect and fail loudly if it's too small.
- **Write backlog:** confirm the frames-per-interval cap keeps mouse latency below about 50 ms.
- **Pointer lock:** granted only in full-screen scenes, not Slide Over, and possibly limited in
  Stage Manager. The UI must explain when it's refused.
- **App Store review:** the app needs our own hardware. Provide a demo video and review notes, and
  possibly a loaner dongle.
- **App Store setup:** export compliance (`ITSAppUsesNonExemptEncryption`; standard algorithms
  probably qualify for the exemption), plus `NSBluetoothAlwaysUsageDescription` and
  `NSCameraUsageDescription`.
- **One central at a time:** while a laptop is connected, the phone can't connect. v1 has no
  takeover; the UI only explains it.
- **Pasteboard:** reading the clipboard shows iOS's paste prompt, so read it only when the user taps.
- **Company ID:** `COMPANY_ID = 0xFFFF` must be replaced before a public release.
- **Invites are not single-use.** Nothing limits how often or for how long a QR and its code
  open (§2), and nothing can: the invite carries the receiver's own key and the receiver takes no
  part in pairing. An invite that works once, or expires, needs a different design, such as a key
  per controller that the receiver can be told to drop. None of that is designed or built. Until
  then, a leaked invite is handled like a leaked key: replace the key.

## 6. Other ideas (optional, not v1)

- App Intents and Shortcuts: "Run macro X on <receiver>", "Type clipboard".
- Live Text camera: scan printed text (serials, configs) and type it into an industrial PC that has
  no network.
- Dictation: speak, and the text is typed on the target.
- Haptics for clicks, Caps Lock changes and the capture/release state.
- Home-screen and Lock Screen widgets with favourite macros.
- Apple Watch remote: soft keys and macros through the phone.
- Android app reusing `hidcast-ffi` with Kotlin bindings, plus pointer capture on tablets.
