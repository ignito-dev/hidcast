# HIDCast: design and roadmap

**A KVM without the video.** A Rust desktop app (Windows / macOS / Linux) sets up an nRF52840
USB board as a *receiver*: a dongle that acts as a USB keyboard and mouse. The receiver plugs into
a target PC (typically an industrial PC). The app connects to it over the host's **built-in
Bluetooth LE** and forwards the host's keyboard and mouse to it. A hotkey hands control back to
the host.

```
 Host PC (runs the hidcast app)                     Target PC (industrial)
 ┌────────────────────────────┐   BLE (encrypted)   ┌──────────────────────────┐
 │ capture + grab KB/mouse    │ ─────────────────▶ │ nRF52840 receiver         │
 │ hotkey → release           │   custom GATT svc   │  USB HID kbd + mouse     │
 │ BLE central                │ ◀───────────────── │  (boot protocol, no      │
 └────────────────────────────┘   acks, LEDs, status│   drivers needed)        │
                                                    └──────────────────────────┘
 Setup: the same dongle plugged into the host → the app writes firmware and a key over USB.
```

This file describes the hardware and software contracts as they are, and lists unfinished work
in §6 and §7. How to build and use HIDCast is in [docs/GUIDE.md](docs/GUIDE.md); the phone app
has its own plan, [IOS_PLAN.md](IOS_PLAN.md).

---

## 1. Hardware and key decisions

**Boards.** A board has a profile in `crates/hidcast-proto/src/board.rs` (bootloader, flash
layout, LED pins, reset control) and a `firmware/boards/<name>/memory.x`. `board::SUPPORTED` lists
the boards the app bundles firmware for and sets up, and `firmware/build.sh all` builds: two.
The nice!nano stays in the tree and builds by name, and CI builds it.

| Board | Profile | Bootloader | Status |
|---|---|---|---|
| makerdiary nRF52840 MDK USB Dongle | `mdkdongle` | makerdiary UF2 0.7.1 "nosd" | **Supported.** Set up from macOS and Windows hosts. RGB status LED, reset button. |
| nice!nano v2 and clones | `nicenano` | Adafruit UF2 (seen: 0.6.0, with S140 6.1.1 in flash) | Not supported. Works with macOS and iOS hosts, but a Windows laptop (Intel Bluetooth) can't find the tested clone: its 32 MHz crystal runs about 100 ppm fast, which puts the radio about 250 kHz off frequency (§7). |
| Nordic nRF52840 Dongle (PCA10059) and clones; tested: Holyiot-24031 | `pca10059` | Nordic Open USB bootloader (Secure DFU over CDC ACM) | **Supported.** Set up from a macOS host; Windows and Linux hosts not tried, nor a PCA10059 itself. RGB status LED, reset button (one press is update mode). Arrives with Nordic's connectivity firmware on an S132 SoftDevice, both overwritten. |

| Topic | Decision | Why |
|---|---|---|
| Hardware | **One dongle only**, using the host's built-in Bluetooth LE | No transmitter dongle to carry |
| Firmware stack | **Embassy** (`embassy-nrf` 0.11, `embassy-usb` 0.6) + **TrouBLE** (`trouble-host` 0.8) on **`nrf-sdc`/`nrf-mpsl` 0.4** | Pure-Rust async. Nordic's link-layer controller is linked statically, so the firmware is one application image per board, with no SoftDevice to flash. Where the image starts depends on the board (§3). |
| Flashing | **A `Flasher` per bootloader.** UF2: the app finds the mounted drive by its `INFO_UF2.TXT` and copies a generated `.uf2` to it. Nordic Open USB bootloader: Secure DFU over the serial port (a port of `nrfdfu-rs`). | No debug probe needed. The bootloader is never overwritten, so a dongle can always be recovered: double-tap RST to GND (UF2), or the RESET button (PCA10059). |
| Board profiles | One table shared by the firmware and the flasher: bootloader kind, the UF2 `Board-ID`s that identify the board, application start and end, key page address, LED pin. `firmware/build.rs` checks each `memory.x` against it. | Clones vary, and the linker layout must not drift from what the flasher assumes |
| Firmware distribution | The app bundles the firmware for every supported board (`include_bytes!`, `crates/hidcast-app/build.rs`). Packaged builds fail unless they bundle release firmware of the current version for each of them (§2). | One executable does everything |
| USB on the target | **Separate HID interfaces**: boot keyboard, boot mouse, consumer + system control, plus a vendor (0xFF) interface for management | Boot protocol works in BIOS/UEFI. Boot drivers can't handle report IDs, so each device gets its own interface. |
| BLE service | Custom 128-bit GATT service, **not** HID-over-GATT | Otherwise the host OS would claim the dongle as its own keyboard |
| Security | Application-layer **pre-shared key (PSK)** written with the firmware, then a per-session HKDF key exchange and **ChaCha20-Poly1305** with replay counters. No OS-level BLE pairing. | Cross-platform BLE pairing through btleplug is unreliable. This design treats the radio link as hostile. |
| Host capture | A small per-OS `CaptureBackend` trait | No existing crate grabs input, reports relative mouse movement and provides raw scancodes on all three OSes |
| Key mapping | `keycode` 1.0 (Chromium table) to convert OS key codes into USB HID usage codes | Covers the Windows, macOS and Linux (evdev) code sets, plus the media-key page |
| BLE central | `btleplug` 0.13.5 on the desktop; CoreBluetooth on iOS, driven by the sans-IO core (§6b) | Reconnection logic is ours either way |

**Not built:** a second dongle as transmitter (Nordic ESB radio). It would cut latency, but needs
extra hardware and immature crates. The session code is transport-agnostic, so another transport
can be added if BLE latency turns out to be a problem.

---

## 2. Setup, keys and firmware updates

The app looks at what is plugged into the host's own USB (`hidcast-flash`: `detect`), in the
window's receiver panel and in `hidcast devices` / `hidcast flash`:

| What is on the host's USB | What the app offers |
|---|---|
| A board in its bootloader that a profile recognises: a UF2 drive whose `INFO_UF2.TXT` names a known `Board-ID`, or the Nordic DFU serial port `1915:521F` | **Set up**: name and target keyboard layout, then firmware plus a new key are written and the app waits for the receiver to start |
| A bootloader it can't identify | Nothing in the window; `hidcast flash --board NAME` for someone who is sure |
| A running receiver whose key is in this computer's key store | Update firmware, identify, rename, replace key, forget |
| A running receiver with a key this computer doesn't have, or with none | Set up (again), which gives it a new key |
| Nothing | **Control**: scan → connect → handshake. The hotkey toggles between *captured* (input goes to the target) and *released* (input stays on the host). |

**The key is written with the firmware.** There is no runtime provisioning command.

1. The host generates a 256-bit PSK and a 64-bit `dev_id` with the OS random number generator.
2. Both go into the *key page*: one 4 KiB flash page outside the application image, holding
   `{magic "HCK1", version, flags, dev_id, PSK, CRC-32}` (`hidcast_proto::keypage`). In a UF2
   file the key page is extra blocks; for Nordic DFU it is appended to the application binary.
3. The host keeps the PSK in `keys.json` in its config folder, readable by the user only, or in
   the OS keychain when the user chooses that (`hidcast-app/src/store.rs`). Name, board, layout
   and the other per-receiver settings are in `receivers.toml`.
   A **key backup** carries them to another computer: every saved receiver, key and settings,
   as JSON in one file sealed with a password (`hidcast_core::backup`: Argon2id with the cost
   in the header, ChaCha20-Poly1305; `hidcast-app/src/backup.rs` for the contents). Loading one
   only adds receivers the computer doesn't have; it never changes a saved one. Nothing limits
   how long a backup stays good: its keys are the receivers' own.
   A key can also come **from the receiver itself**: with a UF2 board in its bootloader on the
   host's own USB, the host reads the key page out of the bootloader's `CURRENT.UF2`
   (`hidcast_flash::flash::read_key_page`) and saves it, then writes the firmware without a key
   page so the receiver restarts as it was ("Use it on this computer too", `hidcast receivers
   adopt`). The app reads only the key's ID when a board shows up in its bootloader, to tell
   a new board, one of this host's receivers and one from another host apart; the key itself is
   read when the user asks to keep it. This is the same access point 5 describes, used on
   purpose; the running firmware still has no command that gives the key out.
4. The running firmware only reads the key page. No USB or Bluetooth command writes it; a new key
   takes a write from the bootloader. That way malware on the target PC can't swap the key.
5. **Readout protection of the debug port is not enabled.** The firmware does not set APPROTECT
   and nothing writes UICR, so the SWD pads are in whatever state the board shipped in. Together
   with the bootloader (below), that means: whoever holds a dongle can read its key.

The new key is saved on the host before anything is written, and the key it replaces is kept at
least until the receiver has been seen running with the new one. Setup writes exactly one device
and refuses to start when another plugged-in board could be mistaken for it; the rules are in
the guide ("Setting up with other dongles plugged in") and in
`hidcast-app/src/controller/local.rs` (`conflict`, `new_bootloader`, `look`).

**Replacing a key** writes only the key page when the receiver already runs the bundled firmware
(same version and flavor) and its bootloader is UF2; otherwise the whole image. A receiver with
a blank or invalid key page shows a slow blink, advertises with an all-zero tag and rejects
handshakes (`NotProvisioned`).

**Firmware updates keep the key.** Over UF2 the app sends only the firmware blocks, and the
bootloader erases only the pages it writes. Nordic DFU replaces the whole application including
the key page, so there the app sends the known key again (it needs the key in its store).

**Getting into the bootloader:**

- For a UF2 bootloader the firmware writes the bootloader's magic value to `GPREGRET` (`0x57`)
  and resets.
- The Nordic Open bootloader ignores `GPREGRET`: it stays in update mode after a pin reset and
  after nothing else. The PCA10059 and its clones wire P0.19 to the reset pin for this, and the
  firmware pulls it low, as Nordic's own firmware does.
- **Release firmware** does that only on the sealed `HostMsg::EnterBootloader`, inside an
  authenticated BLE session. The USB vendor request is refused (stalled), because the bootloader
  exposes the key page to whatever the dongle is plugged into, normally the target PC.
- **Dev firmware** (`bootloader-anytime`) also accepts the USB vendor request, and enters the
  bootloader after any panic (`panic-bootloader`).
- `hidcast flash --update` and `hidcast bootloader` try USB first and fall back to Bluetooth.
  They only do this for a dongle on the host's own USB (its `dev_id` is read with `GET_INFO`),
  so the bootloader mounts on the host, not on a target PC.
- Always available: two pin resets (two presses of the reset button, or two shorts of RST to
  GND). Within 0.5 s the bootloader's own double reset catches them. Firmware 0.2.5 adds an
  **update window**: after a pin reset the firmware marks a word of RAM that it keeps out of its
  linker region (a pin reset clears GPREGRET but not RAM), shows the window on the LED for 3 s
  and then clears the mark; a pin reset that finds the mark goes to the bootloader. Only a pin
  reset counts, so a crash or a watchdog reset inside the window does not. Nothing on USB or
  Bluetooth can cause one.
- With the Nordic Open bootloader (`pca10059`) the update window never opens: that bootloader
  takes every pin reset for itself and stays in update mode, so one press is enough, and the
  firmware starts again only after a write, a power cycle or a DFU abort. It had not timed out
  after three minutes on the board tested.
- On the MDK dongle the button is P0.18, the chip's reset pin. As shipped it is a plain input,
  and the bootloader starts when it is held while plugging in. embassy-nrf makes it the reset
  pin on the firmware's first boot (it writes UICR `PSELRESET`, which only a full UICR erase
  undoes), so afterwards the button is a reset button and the hold no longer works.

**Firmware flavors.** `firmware/build.sh` makes a *dev* build unless `FLAVOR=release` is set.
Dev firmware has the USB bootloader request, the panic behaviour above and test requests
(`TEST_TYPE`, `GET_OS_FINGERPRINT`); it is for a dongle on the developer's desk and must never be
left on a target PC. Every image carries a flavor marker, `GET_INFO` reports the flavor, and
`hidcast flash` warns before writing a dev image. The app's build script warns when a release
build bundles dev firmware, and with `HIDCAST_REQUIRE_RELEASE_FIRMWARE=1` (set by packaging and
the release workflow) it fails unless every board in `board::SUPPORTED` is bundled as release firmware
of the version in `firmware/Cargo.toml`.

---

## 3. Repository and flash layout

```
hidcast/
├─ Cargo.toml                 host workspace (firmware/ is a workspace of its own)
├─ crates/
│  ├─ hidcast-proto/          no_std, shared by the firmware and every host
│  │   ├─ msg.rs              wire messages (postcard)
│  │   ├─ frame.rs crypto.rs session.rs   framing, key schedule and AEAD, handshake
│  │   ├─ adv.rs              GATT UUIDs and the advertising tag
│  │   ├─ hid.rs              keyboard / mouse reports, transition queue, mouse accumulator
│  │   ├─ keypage.rs board.rs key page format, board profiles
│  │   ├─ usb.rs              USB IDs, vendor requests, DeviceInfo
│  │   └─ os_detect.rs        target-OS fingerprint and classifier
│  ├─ hidcast-flash/          detect, image, uf2, flash (Flasher: UF2 + Nordic DFU), dfu, mgmt
│  ├─ hidcast-capture/        CaptureBackend per OS, keymap, hotkey, router, typing layouts
│  ├─ hidcast-link/           desktop link: transport, caching connector, btleplug, link actor
│  ├─ hidcast-macros/         macros.toml, soft keys, macro runner
│  ├─ hidcast-core/           sans-IO session driver and pairing codec, for phones
│  ├─ hidcast-ffi/            UniFFI bindings of hidcast-core
│  └─ hidcast-app/            the `hidcast` binary: window (GPUI), CLI, controller, key store
├─ firmware/                  target thumbv7em-none-eabihf
│  ├─ boards/<board>/memory.x one per board profile
│  ├─ build.rs build.sh       layout check; dev / release images into dist/
│  └─ src/                    main, ble, cmd, delivery, report, keypage, led, clock, board,
│                             rng, panic, test_mode, clockcheck,
│                             usb/{mod, hid, vendor, os, descriptors}
├─ ios/                       iOS test app (XcodeGen), and HIDCastCore: the Swift package
│                             around the generated bindings
├─ packaging/  scripts/       app bundles and installers; development helpers
└─ docs/GUIDE.md
```

**Flash layout.** Addresses belong to the board: `hidcast_proto::board` and
`firmware/boards/<board>/memory.x` are the definition, and the firmware build fails when the two
disagree. As they stand:

| | `nicenano` | `mdkdongle` | `pca10059` |
|---|---|---|---|
| Below the application | MBR; S140 6.1.1 SoftDevice at 0x1000 – 0x26000, left in place and never enabled | MBR | MBR (a SoftDevice the board shipped with is overwritten) |
| Application | 0x26000 – 0xAC000 | 0x1000 – 0xAC000 | 0x1000 – 0x40000 |
| Key page (4 KiB) | 0xAC000 | 0xAC000 | 0x40000 |
| Bootloader | UF2, from 0xF4000 | UF2, from 0xF4000 | Nordic, from 0xE0000 (settings at 0xFE000) |

- **UF2 write limit.** The Adafruit bootloader accepts UF2 blocks only up to `USER_FLASH_END`:
  0xAD000 in version 0.6.0 (the space above is reserved for bootloader updates and app data),
  0xEA000 in 0.7.x. A block outside that range is rejected and not counted, so the transfer never
  completes. The key page of both UF2 boards therefore sits in the last page every version
  accepts, 0xAC000, which also bounds the application.
- **UF2 erases only what it writes**, which is what lets a firmware update leave the key page
  alone and a key replacement leave the firmware alone.
- **Nordic DFU takes one image**, from the application's start up to and including the key page,
  and the bootloader erases and writes every page of it (about 0.2 s a page on the board tested).
  So the `pca10059` key page sits low, straight after the room kept for the application: at
  0x40000 a set-up or an update takes about 15 s. It can move when the firmware outgrows that
  room, because every write over DFU sends the key again anyway. The bootloader also refuses an
  image that reaches into the three pages below itself (0xDD000 – 0xE0000, kept for application
  data): "insufficient resources".
- **A board that shipped with a SoftDevice** (the Holyiot-24031: S132 5.0.0 and Nordic's
  connectivity firmware) loses it at the first set-up: the init packet asks for no SoftDevice
  (`sd_req` 0x00), and the bootloader then writes the application from 0x1000.
- On the nice!nano the factory SoftDevice stays in flash and is never used; the firmware points
  the vector table at its own image.
- RAM in all three `memory.x` files starts at `0x20000008`: the MBR keeps an interrupt-forwarding
  address in the first word.

---

## 4. Wire protocol, live path and security

### Service and advertising

- **Service:** one custom 128-bit service (`hidcast_proto::adv`) with two characteristics:
  `TX` (write without response), host to receiver, and `RX` (notify), receiver to host. One frame
  per write or notification. A frame is at most 70 bytes, so the link needs an ATT MTU of 73.
- **Advertising:** the advertisement carries the service UUID. The scan response carries the
  generic name "HIDCast" and manufacturer data `[proto, salt(4), tag(4)]` with
  `tag = HMAC-SHA256(PSK, "hidcast adv" ‖ salt)[..4]`, so only a host that holds the key can
  tell which receiver it is. A receiver without a key sends zeros for salt and tag.
- The salt and the random static address change together: at every start and every 15 minutes
  while advertising, never during a connection. Nothing in the advertisement is stable, and to
  a host each address is a different peripheral.
- One central at a time.

### Handshake and frames

On every connection (`hidcast_proto::session`, `crypto`, `frame`):

1. `H→D Hello{proto, dev_id, Nh}`, with a 32-byte nonce.
2. `D→H Challenge{proto, Nd}`, its nonce from the nRF hardware RNG, or `Reject(reason)`.
3. Both sides derive
   `K_h2d ‖ K_d2h = HKDF-SHA256(salt = Nh‖Nd, ikm = PSK, info = "hidcast v1 session" ‖ dev_id)`.
4. Each side's first sealed message is `Confirm`. The session is active once both arrived.

A `Hello` in any state starts over.

```
plaintext: [0x01] [postcard(Hello | Challenge | Reject)]
sealed:    [0x02] [ctr: u32 LE] [ChaCha20-Poly1305(postcard(HostMsg | DeviceMsg))] [tag: 16]
```

The nonce is the direction plus the counter, and the header and the direction are authenticated
with the message. A receiver of frames rejects any counter that is not greater than the last one
it accepted (gaps are fine), so nothing can be replayed within a session, and fresh nonces make
every session's keys new.

### Messages

- **Host to receiver:** `Keyboard` (a full snapshot: modifiers plus up to six keys), `Mouse`
  (buttons as state; dx/dy as i16, wheel and pan as i8, all relative), `Consumer` and `System`
  (the usage held, 0 for none), `ReleaseAll`, `Heartbeat` (at least every 50 ms while nothing
  else is sent), `Sync(n)`, `Identify`, `EnterBootloader`.
- **Receiver to host:** `Leds` (Caps/Num/Scroll lock as the target sets them), `SyncAck(n)`,
  `Status` (USB configured, boot protocol, suspended), `LinkQuality` (RSSI of the host's
  packets), `TargetOs` (§6a), `EnteringBootloader`.

Reports are full state, so a lost transition can never leave a key held. The hosts still keep
every key and button transition in order while it waits for room on the link, so that a quick
tap arrives as a press and a release; only mouse motion is added up. The receiver never
auto-repeats keys; the target OS does that.

### The live path on the receiver

There is one path from the radio to USB (`firmware/src/ble.rs`, `cmd.rs`, `delivery.rs`,
`usb/hid.rs`):

```
BLE session ──▶ command dispatcher ──▶ outbox: one queue per HID interface ──▶ USB HID writers
(ble.rs)        (cmd.rs)               with delivery tracking (delivery.rs)     (usb/hid.rs)
```

1. **BLE session.** A frame that authenticates in an active session feeds the link watchdog.
   Its HID message, or its `Sync`, is submitted to the dispatcher tagged with the *release
   epoch* current at that moment.
2. **Command dispatcher.** Every failsafe release (below) bumps the epoch, and the dispatcher
   drops commands whose tag is stale. A command accepted before such a release can therefore
   never be applied after it, however the tasks are scheduled.
3. **Outbox.** Keyboard, mouse and consumer/system control each have their own queue, endpoint
   and writer task, so a target that never reads one interface (a BIOS that ignores the mouse)
   can't block the others. The outbox counts, per interface, what was queued and what is done
   with.
4. **USB HID writers** hand reports to their endpoints, in boot or report protocol as the target
   selected, and tell the outbox what became of each one.

**`Sync` and `SyncAck`.** `Sync(n)` asks whether the reports sent before it have reached the
target. It travels the same path, which puts it in order with them, and is answered with
`SyncAck(n)` once they have. Hosts use it to pace chords, typing and macros. The exact contract
is the doc on `HostMsg::Sync`; in short, for firmware 0.2.4 and later:

- A keyboard report counts once the target has collected it. The USB driver only shows that
  indirectly: an endpoint takes the next packet after the target collected the previous one. So
  a report with a key down counts when the endpoint has taken it, and the all-released report,
  after which nothing may follow, counts when the endpoint takes one more packet (the writer
  offers the all-released report a second time when a `Sync` is waiting for it). A job that ends
  with a release can't be acknowledged with a key stuck down.
- A mouse or consumer/system report counts when its endpoint has taken it. An interface that
  has had a report waiting for 100 ms without progress counts as not read by the target and is
  left out, so it can't hold up typing.
- **There is no negative answer.** If a report before the `Sync` was thrown away (the target is
  suspended or has not configured the receiver, a release dropped it, its queue overflowed),
  the `Sync` is never acknowledged. Hosts wait one second, then fail the step and release
  everything; the receiver stops waiting after about a second too.
- Firmware before 0.2.4 answered within 100 ms whether or not the reports had gone out.

**Releases and failsafes.** The receiver sends the all-released report on every interface, and
drops what was still queued or held by a writer, on any of:

- **Link loss:** a disconnect, a session error or an abandoned handshake. This also forgets the
  session's unanswered `Sync`s.
- **Link watchdog:** no valid frame for **150 ms** in an active session.
- **USB suspend, bus reset, deconfiguration, or power removed.** While the target is suspended
  or has not configured the receiver, reports from the host are dropped on arrival rather than
  kept: kept, they would all be typed in at once when the target wakes or finishes enumerating.
  A key or mouse button going down, or `HostMsg::Wake`, wakes a sleeping target that allows it
  (USB remote wake-up, firmware 0.2.9 and later); what was sent to do so is dropped like the rest.
- `EnterBootloader`, before the reset.
- **Host `ReleaseAll`.** Unlike the failsafes above it is part of the command stream: it takes
  effect in order with the reports around it, and reports sent after it stand.

The one thing a release can't take back is a report an endpoint already holds; it goes out with
the all-released report right behind it. Independently, a hardware watchdog resets the chip if
the firmware's main loop stops for 2 s.

### Connection hygiene

Only one central can be connected, so a squatter must not keep the slot (`firmware/src/ble.rs`):

- A central must reach an active session within 2 s of connecting (or of a new `Hello`).
- At most 3 handshakes per connection.
- After 4 bad frames the central is disconnected. Advertising resumes immediately.
- A 1 s global backoff (`Reject(RateLimited)`) follows real authentication failures only (a bad
  `Confirm` or MAC), not `Hello`s for another `dev_id`, so an attacker can't lock the owner out.
- The receiver asks for a 7.5–15 ms connection interval; the central decides.

Hosts (`hidcast-link`, and `hidcast-core` for phones) give a handshake 3 s, back off from 250 ms
to 5 s between attempts, and treat `Reject(UnknownDevice | NotProvisioned | Version)` as final
only after 3 in a row, because rejects are plaintext and can be forged. Because the receiver's
address changes, a remembered peripheral is only a shortcut for the reconnect after a short
dropout: any attempt that doesn't lead to a session is followed by a scan. Of several
peripherals that match, the desktop tries the strongest first and the one that failed last
after the others.

### Status LED

From `firmware/src/led.rs`. A board with an RGB LED (`rgb_led` in its profile: the MDK dongle and the PCA10059)
breathes in a colour per state, driven by PWM0 at 4 kHz and updated every 20 ms:

| Light | Meaning |
|---|---|
| Yellow, slow breathing | No valid key page |
| Blue, slow breathing | Advertising |
| Cyan, quick breathing | A central is connected without a session |
| Green, slow breathing | Session active |
| Red, slow breathing | Bluetooth not running |
| Magenta, quick breathing | The update window (3 s after a pin reset) |
| White, fast blink | Identify (2 s) |
| Red, fast blink | A failed authentication (0.3 s) |

Every colour is much dimmer while USB is suspended or not configured. A board with a single LED
(`led` in its profile and no `rgb_led`: the nice!nano) is driven the same way, by one PWM
channel, and dims the same way. It breathes where that tells the states apart and blinks where
the RGB boards rely on colour (firmware 0.2.12; before that it blinked on and off, undimmed):

| Light | Meaning |
|---|---|
| Slow blink (0.5 s on, 0.5 s off) | No valid key page |
| Slow breathing | Advertising |
| Quick breathing | A central is connected without a session |
| Steady, a short flicker per key | Session active |
| Double blink every second | Bluetooth not running |
| Fast blink | Identify (2 s); a 0.3 s burst is a failed authentication; 3 s is the update window |

### Compatibility rules

Receivers stay in use with whatever firmware they were set up with, and are updated only when
someone plugs them into a host again. So:

- **Wire enums only grow at the end.** New `HostMsg`, `DeviceMsg` and `TargetOs` variants are
  appended, which keeps the encoding of the existing ones; a peer drops a frame it can't decode.
- **`GET_INFO` only grows at the end.** `DeviceInfo` gained `flavor`, then `target_os`, then
  `lf_clock`, then `lf_crystal_ppm`. Older hosts ignore the trailing bytes. The app has to read receivers of every
  age, to show what they run and to decide whether and how to update them, so
  `DeviceInfo::decode` keeps a decoder for each older layout and reports the missing fields as
  unknown. Those decoders stay for as long as such receivers may be out there.
- **New USB requests get new numbers.** `GET_LINK` (0x04, firmware 0.2.11) reports the Bluetooth
  link. Older firmware stalls a request it doesn't know, and the app takes that as "can't say".
- `PROTO_VERSION` (1) is in `Hello`, `Challenge` and the advertisement; a mismatch is rejected.
- The pairing invite format has its own version byte and fixed test vector (§6b).

### Security summary

- Every frame is encrypted and authenticated with per-session keys; replays are rejected; the
  advertisement reveals nothing stable.
- **No forward secrecy.** Anyone who obtains the PSK can decrypt recorded sessions.
- **Physical access = key access.** In its bootloader, a dongle serves its flash, key page
  included, to whatever it is plugged into (`CURRENT.UF2`), and two presses of the reset
  button get there without any software. The debug port is not protected either (§2). A lost dongle's key is
  dead: forget it on every host.
- Release firmware keeps the target PC's software out of the bootloader; dev firmware doesn't
  (§2).
- A key is shared between controllers by copying it (§6b); the receiver can't tell them apart
  or drop one of them.
- `--dry-run` output that contains a key is written readable by the user only.

---

## 5. Host input capture

| OS | Grab and suppress | Mouse deltas | Notes |
|---|---|---|---|
| Windows | `WH_KEYBOARD_LL` / `WH_MOUSE_LL` on a dedicated thread; returning 1 swallows the event | Raw Input (`RIDEV_INPUTSINK` on a message-only window), else differences of the hook's points | Ctrl+Alt+Del, Win+L, UAC prompts and elevated windows are never seen. Callbacks only call the sink: Windows silently removes slow hooks. |
| macOS | `CGEventTap` (session level, active) on its own run-loop thread; returning NULL swallows the event. The cursor is frozen with `CGAssociateMouseAndMouseCursorPosition(false)`. | From the tap's events | Needs Accessibility and Input Monitoring. The tap is re-enabled when the OS disables it for being slow. Secure Event Input is detected. Media keys arrive as `NSSystemDefined` events. Needs a stably signed .app, or the grants reset with every build. |
| Linux | `evdev` on every keyboard and mouse, `EVIOCGRAB` while captured; `/dev/input` is rescanned every 2 s for hotplug | Native `REL_*`, including `REL_WHEEL_HI_RES` | Works on X11, Wayland and the console. Needs the `input` group or the udev rule, which is keylogger-level access. The grab starts only once no key is held, and the kernel drops it when the app exits. |

**Routing** (`hidcast-capture/src/router.rs`, the same on every OS):

- It tracks pressed keys and buttons, drops OS auto-repeat, and decides per event whether the
  host or the target gets it.
- On release it sends all-keys-up to the target, and swallows the key-ups that still arrive
  locally.
- Mouse motion is added up and sent when the link has room, so a backlog never builds. Scroll is
  normalised to 1/120 detent units on every OS.

**Hotkey** (no F-keys: many laptops need Fn for them):

- Default: **double-tap Right Alt** (Right Option on macOS). The second press must start within
  300 ms of the first, each press must be shorter than 250 ms, and no other key or button may be
  pressed in between. Holding AltGr to type never triggers it.
- Configurable: a double tap of another key, or a chord such as `Ctrl+Alt+Space`.
- While captured, the hotkey opens the command layer (§5b). Once it has triggered, neither it
  nor the command key after it is forwarded.

**Safety nets on the host:**

- **Both Shift keys** held for half a second return control, whatever the hotkey is (a switch
  in Settings, on by default; a 3 s "emergency release" until app 2.22).
- Control returns when the link is down for more than 2 s, when the backend loses its hook or
  tap, and when the window closes.
- On Linux, control returns, and can't be taken, while this computer's session is locked,
  switched away from or about to sleep (`hidcast-app/src/controller/session.rs`, fed by logind
  and the desktop's screen saver service). macOS and Windows have no such watcher yet.
- On Linux the grab is all or nothing: if a keyboard or mouse can't be taken over, control stays
  local and the window says so. A take-control request made with a key held waits for the key
  to be let go, shows that it is waiting, and gives up after 5 s.
- On Linux the kernel releases the grab if the app dies.

---

## 5b. Soft keys and macros

Some chords never reach the app because the host OS handles them first: Ctrl+Alt+Del, Win+L,
Cmd+Tab and Cmd+Space on macOS, Ctrl+Alt+F<n> on Linux. The receiver is a real USB keyboard to
the target, so the target accepts these chords when HIDCast generates them. Two ways to do that:

1. **Send keys** in the window, used while released (the mouse is local then): a click sends the
   chord to the selected target. The built-in set depends on the target's OS
   (`hidcast-macros/src/softkeys.rs`).
2. **The command layer while captured.** The hotkey, then a key:
   - `Del` or `Backspace` → Ctrl+Alt+Del (Force Quit on a Mac target)
   - `L` → lock the target
   - `1`…`9` → the macro in that slot (in the window; `hidcast connect` has no macro keys)
   - `Esc` → return control
   - The hotkey and the key after it are never forwarded. With no key within 1.5 s, control
     returns.

**Macros** are in `macros.toml` in the config folder. Each has a name, optionally a slot (1–9),
the receivers and target OSes it applies to and `confirm`, and a list of steps: `chord`,
`press` / `release`, `type` and `delay_ms`.

- **Running one.** The host turns the steps into keyboard reports. They go out as ordinary
  sealed frames, each step followed by a `Sync`, so the receiver's acknowledgement paces the
  sequence (§4). A macro, a chord or typed text owns the keyboard, consumer and system reports
  while it runs; what the user holds meanwhile is restored when it ends. A step that isn't
  acknowledged stops the job, releases its keys and reports why.
- The hotkey cancels a running macro. If the link drops, the receiver's failsafe releases
  everything.
- **Typing needs the target's keyboard layout.** HID sends key positions, not characters, so
  each receiver has a layout setting (`en-US` by default, `en-GB`, `en-GB-mac`) used to turn
  characters into keystrokes. Text with a character the layout can't type is refused as a whole
  rather than guessed at.
- **Type text** in the window types the clipboard, a file or entered text into the target, for
  machines with no network.
- **Safety.** A macro asks for confirmation before its first run on a target, and every time
  with `confirm = true`. Typing waits 10 ms after each press and release by default (slow HMIs
  drop fast input). The window shows exactly what a macro will send.

---

## 5c. App UI: no hidden state

**No tray or background app.** A normal window is shown whenever HIDCast runs, and closing it
quits the app and releases everything. The user must never wonder "why isn't my keyboard
working?".

- **Status banner** (large, plain language), always one of:
  - no receiver, searching or connecting
  - connected and released: the normal state, in calm greys with a green dot for the link
  - **captured**, in amber, with how to get back
  - command layer, in amber, with its keys
  - control returned on its own, with the reason, for a few seconds, in red
- **An always-on-top overlay** while captured: a small amber pill at the top of the main
  display that says what is being controlled and how to return. It is never focused, and
  click-through where the OS allows.
- **Audio cues:** a rising tone on capture, a falling one on release and a distinct warning when
  control returns on its own, because the user is looking at the target's screen.
- A **Take control** button as an alternative to the hotkey, the receiver selector, link
  quality, the target's lock LEDs and its detected OS.
- Send keys, macros and Type text (§5b); the panel for a receiver plugged into this computer
  (§2); settings.
- macOS: a permissions screen with the steps and buttons that open the right Settings pages.
- One window at a time: starting HIDCast again brings the running window forward.
- Tech: **GPUI** through Longbridge's `gpui-kit`, pinned exactly. Colour is kept for states
  that need attention: amber only for captured and the command layer, red only briefly.

---

## 6. Roadmap

What is not finished. Open questions that need a measurement or a decision are in §7.

**Hardware testing**

- The Nordic DFU flasher from a Windows and a Linux host (tested from macOS on a
  Holyiot-24031), and a PCA10059 itself.
- A dongle with Nordic's connectivity firmware (USB `1915:C00A`, as the Holyiot-24031 arrives)
  can be sent to its bootloader over USB (the DFU trigger interface: class request 0 to the
  interface of class 0xFF/1/1), so the app could set one up without a press of its button. And
  it could send a DFU abort to a dongle left in update mode, to start its firmware again.
- A Linux host.
- Firmware 0.2.4's delivery tracking (§4) on real targets: BIOS setup screens, targets that
  sleep and wake, USB 1.1 hubs and KVM switches.
- Target-OS detection on a Mac with firmware 0.2.6 (§6a): the fix follows from the classifier
  and its tests, and has not been run against a Mac. No iPhone or iPad has been a target.
- Controlling from a Windows host through the MDK dongle, and the iPhone test app's remaining
  checks (IOS_PLAN.md).

**Security**

- Enable readout protection of the debug port (APPROTECT) when a receiver is set up. Nothing
  does today (§2). On the chip revisions where it can be bypassed it only stops casual readout.
- An allocated USB product ID in place of the test ID `1209:0001`, and a Bluetooth company ID in
  place of `0xFFFF`, before a public release.
- Forward secrecy, for example Noise `NNpsk0`.
- Keys per controller, so that one phone or laptop can be dropped without replacing the key for
  all of them (§6b).

**Product**

- The phone app (§6b).
- More typing layouts than `en-US`, `en-GB` and `en-GB-mac`.
- Target-OS detection uses three signals; more are recorded in the fingerprint and wait for
  collected data (§6a). Telling an iPhone or iPad from a Mac is one use for them: it needs a
  fingerprint from each (`hidcast os-fingerprint`, dev firmware).
- Linux packages beyond the tarball.

**Hardening**

- Fuzzing of the frame and message parsers.
- A soak test: hours of mouse movement with link drops.
- Latency measurements on each host OS.

---

## 6a. Target OS detection

The receiver fingerprints the target's OS from the way it enumerates the USB device
(`hidcast_proto::os_detect` has the classifier, `firmware/src/usb/os.rs` feeds it every SETUP
packet). Strongest signal first:

- a HID `SET_PROTOCOL(Boot)` means BIOS/UEFI;
- a request for the MS OS 2.0 descriptor set (or the MS OS 1.0 string) means Windows;
- otherwise the lengths the target asks for when it reads string descriptors, a heuristic ported
  from QMK, tell Windows, Linux and macOS apart.

An iPhone or iPad is reported as a Mac. QMK tells the two apart by a 255-byte string read that
a Mac sends and iOS doesn't, and macOS 27 doesn't send it either: up to firmware 0.2.5 a Mac was
reported as iOS. Since 0.2.6 that pattern means macOS and nothing is detected as iOS. Both get
the same keys, so the difference is the name shown and macros limited to `ios`.

The guess has to hold for 250 ms before it is reported: over the sealed session as
`DeviceMsg::TargetOs`, and in `GET_INFO`.

- **It's a hint, not truth.** Hubs, KVMs, VMs and USB-redirecting remote desktops can change
  what the receiver sees, so the user can override it per receiver. It can't detect the keyboard
  *layout*; that stays a setting.
- **What uses it** (`hidcast-app/src/controller/target.rs`, `hidcast-macros/src/softkeys.rs`):
  - The window shows the target's OS.
  - Soft keys and the command layer follow it: lock is Win+L or Ctrl+⌘+Q, `Del` is Ctrl+Alt+Del
    or Force Quit (⌥⌘Esc). An unknown target gets the Windows set.
  - Macros can be limited to target OSes.
  - Typed keys are not remapped: ⌘ on a Mac is the Windows key on a PC. (A ⌘/Ctrl swap,
    automatic for a Mac controlling a PC, existed until app 2.19; removed in 2.20 as confusing.)

---

## 6b. Phones and tablets

The receiver and the protocol don't change: a phone or tablet is another BLE central that holds
a receiver's key. **[IOS_PLAN.md](IOS_PLAN.md)** is the plan for the iOS app, including what a
phone can and can't do, the screens, the milestones and what has been checked on an iPhone.

What exists:

- **`hidcast-core`**: the session driver without I/O or an async runtime (the platform owns
  Bluetooth and a timer), with the same rules as the desktop link, plus advert matching and the
  pairing codec.
- **`hidcast-ffi`**: its UniFFI bindings. `scripts/build-ios-core.sh` builds them into the
  Swift package `ios/HIDCastCore`.
- **`ios/`**: the app (SwiftUI, project generated by XcodeGen from `ios/project.yml`). A
  receiver is added by scanning the desktop's QR code, the app connects over CoreBluetooth with
  the driver above, and controls the target with a trackpad and keyboard. What is built and
  what is not is in IOS_PLAN.md.

**Sharing a key.** The same key can live on several controllers; the receiver still accepts one
connection at a time. A key travels as an *invite*: a QR code that holds the key, in the clear
(a typed code next to it was built and dropped, IOS_PLAN.md §2). The format is defined in
`crates/hidcast-core/src/pairing.rs` and pinned by a fixed test vector there. An invite is a
copy of the receiver's current key, not a ticket: a saved QR code gives the key again until the
receiver is given a new one, and nothing is redeemed or expires.

The desktop makes invites (Settings → Receiver → **Pair a phone…** and `hidcast receivers
share`) and the phone app scans them. Not built: an Android app (which could reuse `hidcast-ffi`
with Kotlin bindings).

---

## 7. Risks and open questions

1. **Clone boards vary** in LED pins, whether a 32 kHz crystal is fitted, and bootloader builds.
   Board profiles absorb the first and last. For the 32.768 kHz clock, the firmware probes the crystal
   at boot, times it against the 32 MHz crystal, and falls back to the calibrated RC oscillator
   when it is missing or more than ±100 ppm out; `hidcast info` shows the choice and the
   measured error. The 32 MHz crystal sets the radio frequency and firmware cannot correct it:
   the tested nice!nano clone is far enough out that an Intel radio on Windows never hears it
   (`hidcast clock-check` measures a board, GUIDE "If a computer can't find the dongle").
2. **Physical key extraction** is by design not prevented (§4). The practical answer to a lost
   or borrowed dongle is to replace or forget its key.
3. **Windows connection interval.** Windows may give 30–50 ms and ignore the receiver's request.
   Unmeasured. If it is too slow, the fallback is a second dongle with another radio protocol
   (§1).
4. **Unread interfaces.** The 100 ms rule that keeps an unread mouse or consumer interface from
   holding up typing (§4) is a guess at how targets behave, checked in host tests only.
5. **Nordic SoftDevice Controller licence.** It allows use on Nordic chips only, which is the
   case here; the licence text ships as `firmware/LICENSE-NORDIC`, with a GPLv3 section 7
   linking exception in `firmware/LICENSE-EXCEPTION`.
6. **No debug probe in the workflow.** Firmware logs go over an optional CDC-ACM port
   (`usb-log`), and a crash is visible afterwards in `hidcast info` (reset cause, panic marker).
   Dev builds restart into the bootloader after a panic, so a crashing image can be replaced
   without shorting RST.
