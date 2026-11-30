# HIDCast — Plan

**A KVM without the video.** A Rust desktop app (Windows / macOS / Linux) programs a stock
**nRF52840 Dongle (PCA10059)** to act as a USB keyboard and mouse. The dongle then plugs into a
target PC (typically an industrial PC). The app connects to it over the host's **built‑in
Bluetooth LE** and forwards the host's keyboard and mouse to it. A hotkey hands control back to
the host.

```
 Host PC (runs hidcast app)                         Target PC (industrial)
 ┌────────────────────────────┐   BLE (encrypted)   ┌──────────────────────────┐
 │ capture+grab KB/mouse      │ ─────────────────▶ │ nRF52840 dongle           │
 │ hotkey → release           │   custom GATT svc   │  USB HID kbd + mouse     │
 │ btleplug central           │ ◀───────────────── │  (boot protocol, no      │
 └────────────────────────────┘   acks / LED state  │   drivers needed)        │
                                                    └──────────────────────────┘
 Program mode: the same dongle plugged into the host → app flashes and provisions it over USB.
```

---

## 1. Key decisions

| Topic | Decision | Why |
|---|---|---|
| Hardware | **One dongle only**, using the host's built‑in Bluetooth LE | User requirement; no transmitter dongle |
| Firmware stack | **Embassy** (`embassy-nrf` 0.11, `embassy-usb` 0.6) + **TrouBLE** (`trouble-host` 0.8) on **`nrf-sdc`/`nrf-mpsl` 0.4** | Pure‑Rust async; Nordic's link‑layer controller is linked statically, so the firmware is **one image at 0x1000** with no separate SoftDevice to flash. RMK (a production keyboard firmware) uses the same stack. |
| Flashing | **Pluggable `Flasher` per bootloader.** **Primary: Adafruit UF2 bootloader**, as found on the test board (a nice!nano‑style board, UF2 bootloader 0.6.0, S140 6.1.1). The app finds the mounted drive by its `INFO_UF2.TXT` and copies a generated `.uf2` to it. **Secondary: Nordic Open USB bootloader** (PCA10059, Secure DFU over CDC‑ACM, `1915:521F`), using a port of `nrfdfu-rs`. | No debug probe needed. The bootloader is never overwritten, so a dongle can **always be recovered**: double‑tap the RST pad to GND (UF2), or the side RESET button (PCA10059). |
| Board profiles | A small table keyed by UF2 `Board-ID` or USB VID:PID. Each entry holds: bootloader kind, app start address, key‑page address, LED pin(s), and how to enter the bootloader. | Clones vary; more boards are coming |
| Firmware distribution | Firmware is embedded in the host app (`include_bytes!`, built in CI), one build per board profile | One executable does everything |
| USB on the target | **Separate HID interfaces**: boot keyboard, boot mouse, report‑mode consumer/absolute mouse, plus a vendor (0xFF) interface for management | Boot protocol works in BIOS/UEFI on industrial PCs. Boot drivers can't handle report IDs, so each device gets its own interface. |
| BLE service | Custom 128‑bit GATT service, **not** HID‑over‑GATT | Otherwise the host OS would claim the dongle as its own keyboard |
| Security | Application‑layer **pre‑shared key (PSK)** set during provisioning over USB, then a per‑session HKDF key exchange and **ChaCha20‑Poly1305** with replay counters. No OS‑level BLE pairing. | Cross‑platform BLE pairing through btleplug is unreliable. This design treats the radio link as hostile. |
| Host capture | A small per‑OS `CaptureBackend` trait, modelled on `lan-mouse`'s `input-capture` | No existing crate grabs input, reports relative mouse movement and provides raw scancodes on all three OSes |
| Key mapping | `keycode` 1.0 (Chromium table) to convert OS key codes into USB HID usage codes | Covers the Windows, macOS and Linux (evdev) code sets, plus the media‑key page |
| BLE central | `btleplug` ≥ 0.13.5 | Most mature cross‑platform option. Reconnection logic is ours to write. |

**Dropped:** a second dongle as transmitter (Nordic ESB radio). It would give ~2–4 ms latency versus
~10–50 ms over BLE, but the Rust ESB crates are immature and it needs extra hardware. The protocol
crate keeps the transport abstract, so ESB can be added later if BLE latency is a problem.

---

## 2. User flow and app modes

At startup, and whenever a USB device is plugged in, the app scans USB (`nusb`):

| What's on the host's USB | Mode | Action |
|---|---|---|
| A UF2 drive with `INFO_UF2.TXT` (e.g. `NICENANO`, USB `239A:00B3`), or `1915:521F` | **Program** | Match a board profile from `Board-ID` → "Flash HIDCast receiver?" → write the firmware **with the key built into the image** (below) → wait for it to re‑enumerate as HIDCast |
| A UF2 board running *other* firmware (e.g. ZMK) | **Program** (guided) | Ask the user to double‑tap RST to GND so the board drops into its bootloader |
| HIDCast VID:PID (an already programmed dongle) | **Manage** | Show its version and ID. Offer: update firmware, re‑key, rename, identify, factory reset. |
| No dongle | **Control** | BLE scan → list known receivers → connect and do the handshake. The hotkey toggles **grab** (input goes to the target) or **release** (input stays on the host). |

**Provisioning is part of flashing.** No runtime provisioning command, no button needed.
1. The host generates a 256‑bit PSK and a 64‑bit `dev_id` using the OS random number generator.
2. The host builds the image: the firmware plus **one extra flash page** (the *key page*) holding
   `{magic, version, dev_id, PSK, CRC}`.
   - UF2: the key page is just extra blocks in the `.uf2` file.
   - Nordic DFU: append it to the application binary.
3. The host stores the PSK and `dev_id` in the OS keychain (`keyring`) and the friendly name in its
   config file.
4. A running dongle has **no USB command that writes the key**. The only way to change the key is
   to reflash from the bootloader, which needs physical access. That way, malware on the target PC
   can't swap the key.
5. The firmware enables APPROTECT on first boot. This blocks casual readout over the SWD pads, but
   isn't strong against a determined attacker (see risks).

**Re‑key or factory reset:** reflash with a new key page, or with a blank one, which leaves the
dongle unpaired (LED off).

**Firmware updates** keep the existing key: the app writes only the firmware blocks and leaves the
key page alone. To get into the bootloader:
- **UF2:** the firmware sets `GPREGRET = 0x57` (Adafruit's "UF2 mode" magic value) and resets
  the dongle, which then mounts as a drive.
  - **Release firmware:** only on the sealed `HostMsg::EnterBootloader`, inside an authenticated
    BLE session. The USB vendor request is refused (stalled): the bootloader exposes the key page
    to whatever the dongle is plugged into, normally the target PC. (An earlier "30 s after
    plug‑in" window was dropped: the target PC controls power, so it could reopen it.)
  - **Dev firmware** (`bootloader-anytime`) also accepts the USB vendor request.
  - `hidcast flash --update` / `hidcast bootloader` try USB first and fall back to BLE. They only
    do this for a dongle on the host's own USB (dev_id read via `GET_INFO`), so the bootloader
    mounts on the host, not on a target PC.
  - Fallback: double‑tap RST to GND.
- **PCA10059:** `GPREGRET = 0xB1`, or drive P0.19 low (it's wired to RESET). The fallback is the
  RESET button.

---

## 3. Repository layout

```
hidcast/
├─ Cargo.toml                 # host workspace: proto, host crates
├─ crates/
│  ├─ hidcast-proto/          # no_std + alloc‑free; shared by firmware and host
│  │   ├─ msg.rs              # wire messages (postcard/serde): Hello, Confirm, Report, Heartbeat, Ack
│  │   ├─ crypto.rs           # HKDF key schedule, AEAD framing, replay window
│  │   ├─ hid.rs              # KeyboardState (mods+6KRO / NKRO bitmap), MouseDelta, Consumer
│  │   ├─ macro.rs            # macro steps → timed keyboard snapshots; char→HID layout tables
│   └─ usb_mgmt.rs         # vendor control requests: GetInfo, Provision, EnterDfu, Identify
│  ├─ hidcast-flash/          # Flasher trait: UF2 (drive copy) + Nordic Secure DFU; board profiles; key page
│  ├─ hidcast-capture/        # CaptureBackend trait + win / mac / linux_evdev backends
│  ├─ hidcast-link/           # btleplug central, reconnect, coalescing, session crypto
│  └─ hidcast-app/            # binary: mode state machine, hotkey, tray/UI, config, keyring
└─ firmware/                  # separate workspace, target thumbv7em-none-eabihf
   ├─ memory.x                # FLASH 0x1000..0xE0000 (minus PSK page), RAM 0x20000008 len 0x3FFF8
   └─ src/ main.rs, usb.rs, ble.rs, session.rs, storage.rs, led.rs
```

**Memory map: UF2 / nice!nano profile (the test board).** Checked against the board's
`CURRENT.UF2` dump: the SoftDevice is present and the application area is empty.

| Region | Range | Notes |
|---|---|---|
| MBR | 0x0 – 0x1000 | |
| S140 6.1.1 SoftDevice | 0x1000 – 0x26000 | **Left in place, never used.** We use `nrf-sdc` instead. The MBR and SoftDevice reset path forwards to the app. |
| Application | 0x26000 – 0xAC000 | memory.x `FLASH ORIGIN = 0x26000` |
| **Key page** | 0xAC000 – 0xAD000 | Last page the bootloader accepts over UF2 (`USER_FLASH_END = 0xAD000`). Written only by the provisioning step of a flash. |
| Reserved by the bootloader | 0xAD000 – 0xF4000 | UF2 writes here are refused (reserved for bootloader updates and app data) |
| Bootloader and settings | 0xF4000 – 0x100000 | |

**Memory map: PCA10059 profile.** Application at 0x1000 – 0xDE000, key page at 0xDE000. The
bootloader sits at 0xE0000 and its settings at 0xFE000.

RAM for both profiles: `0x20000008`, length `0x3FFF8`. The SoftDevice is never enabled, so its RAM
reservation doesn't apply.

---

## 4. Wire protocol (BLE GATT)

- **Service:** custom UUID with two characteristics:
  - `TX` (write‑without‑response): host to dongle
  - `RX` (notify): dongle to host
- **Advertising:**
  - Service UUID, plus manufacturer data `{proto_ver, tag}`.
  - `tag = HMAC(PSK, epoch)[..4]`, so only hosts that hold the key can recognise the receiver.
  - No plain‑text name that would identify the plant or machine.
- **Handshake** (on every connection):
  1. `H→D Hello{dev_id, Nh}`
  2. `D→H {Nd}`, generated with the nRF hardware RNG.
  3. Both sides derive `K_h2d, K_d2h = HKDF-SHA256(salt = Nh‖Nd, ikm = PSK, info = "hidcast v1"‖dev_id)`.
  4. Each side sends a `Confirm` message encrypted with its direction key.
- **Frames:** `ctr(u32) ‖ ChaCha20-Poly1305(payload) ‖ tag16`. The nonce is the direction plus the
  counter. Any counter that doesn't go up is rejected.
- **Payloads:**
  - Full **keyboard state** snapshots (modifiers plus keys), so a lost packet is fixed by the next one.
  - **Mouse**: accumulated dx/dy/wheel/pan as i16 plus a button bitmap.
  - Consumer keys.
  - `Heartbeat` every 50 ms when idle.
  - `Identify` (blink the LED).
  - From the dongle: Caps/Num/Scroll lock LED state, so the host UI can show it.
- **Limitation:** no forward secrecy. Anyone who obtains the PSK can decrypt recorded sessions.
  Possible upgrade: Noise `NNpsk0` (`snow` on the host, `clatter` on the device), once the two
  crates are confirmed to work together.

**Failsafes on the dongle (non‑negotiable).** Send an all‑released report to the target on any of:
- BLE disconnect
- no valid frame for **150 ms**
- a burst of authentication failures
- USB suspend
- a handshake that hasn't completed

Releases are ordered with the command stream: each release bumps an epoch, and commands accepted
before it are dropped, so nothing from a dead session reaches USB afterwards.

**Connection hygiene.** Only one central can be connected, so a squatter must not keep the slot:
- A central must reach an active session within 2 s of connecting (or of a re‑Hello).
- At most 3 handshakes per connection.
- Repeated bad frames get the central disconnected. Advertising resumes immediately.
- A 1 s global backoff (`Reject(RateLimited)`) follows real authentication failures only (bad
  Confirm or MAC), not wrong‑dev_id Hellos.
- The host treats `Reject(UnknownDevice | NotProvisioned | Version)` as final only after 3 in a
  row, because Rejects are plaintext and can be forged. After any failed handshake it also
  rescans, prefers the strongest matching peripheral, and tries the one that failed last.

The random static address rotates together with the advertising salt: at boot and every 15 min
while advertising, never during a connection.

The dongle never auto‑repeats keys; the target OS does that. The LED shows:

| LED | Meaning |
|---|---|
| Off | Unprovisioned |
| Slow blue | Advertising |
| Solid green | Session active |
| Red flash | Authentication failure |

---

## 5. Host input capture

| OS | Grab + suppress | Mouse deltas | Notes |
|---|---|---|---|
| Windows | `WH_KEYBOARD_LL` / `WH_MOUSE_LL`; the callback returns 1 to swallow the event | Raw Input (`RIDEV_INPUTSINK`) for unaccelerated deltas, with the LL‑hook delta as fallback | Ctrl+Alt+Del, Win+L, UAC prompts and elevated windows can't be captured. Callbacks must return immediately (the hook is removed after about 1 s). |
| macOS | `CGEventTap` (default/active option); returning NULL swallows the event. Freeze the cursor with `CGAssociateMouseAndMouseCursorPosition(false)`. | `kCGMouseEventDeltaX/Y` | Needs Accessibility and Input Monitoring permissions. Re‑enable the tap if the OS disables it. Detect Secure Event Input and warn. Media keys arrive as `NSSystemDefined` events. A **signed .app** is needed or permissions reset on each build. |
| Linux | `evdev` `EVIOCGRAB` on all keyboards and mice, with hotplug via udev | Native `REL_*` and `REL_WHEEL_HI_RES` | Works on X11, Wayland and the console. Needs the `input` group or a udev rule (document that this is keylogger‑level access). Grab only once no keys are held down. |

**Core logic (OS‑independent):**
- Track pressed keys and buttons.
- Drop OS autorepeat.
- When releasing, send all‑keys‑up to the target and swallow any leftover key‑ups locally.
- Coalesce mouse movement: send only when the write queue can take it (1–2 writes in flight), so a
  backlog never builds.
- Scroll is normalised to detents (Windows 120 units, macOS pixel accumulation, evdev hi‑res/120).

**Hotkey** (no F‑keys: many laptops need Fn for them):
- Default: **double‑tap Right Alt** (Right Option on macOS), two short taps within 300 ms with no
  other key in between. Toggles grab/release.
  - Holding AltGr to type accented characters never triggers it (long press ≠ tap).
- Configurable: any double‑tap key or a chord such as `Ctrl+Alt+Space`.
- The second tap is never forwarded, and an all‑up is sent on trigger so nothing sticks on the
  target.
- Matching uses left/right‑specific key codes and ignores the fake LCtrl that Windows generates for AltGr.

**Safety nets on the host:**
- A watchdog releases the grab if the capture or link thread stalls, or the link is down for more than 2 s.
- The grab is released when the host session locks or goes to sleep.
- On Linux the grab is released automatically when the app exits.

---

## 5b. Soft keys and macros

Some chords never reach the app because the host OS handles them first:
- Ctrl+Alt+Del
- Win+L
- Cmd+Tab and Cmd+Space on macOS
- Ctrl+Alt+F<n> on Linux

The dongle is a real USB keyboard to the target PC, so the **target accepts these chords if we
generate them ourselves**. Two ways to trigger them:

1. **Soft‑key panel** (in the app window or tray, used while released, so the mouse is local).
   Clicking a button sends that chord to the selected target without grabbing.
   - Built‑in buttons: Ctrl+Alt+Del, Win, Win+L, Win+R, Alt+Tab, Alt+F4, Ctrl+Esc, Print Screen,
     Ctrl+Alt+F1…F12, Sys Req, F13–F24, Power/Sleep (System Control page), media keys.
   - Option for **sticky modifiers** (click Win, then type with the grab active).
2. **Command layer while grabbed** (tmux‑style). Trigger the hotkey, then a key:
   - double‑tap RAlt, then `Del` (or `Backspace`) → Ctrl+Alt+Del
   - then `L` → Win+L
   - then `1…9` → macro 1…9
   - then `Esc` → release the grab
   - The prefix and the following key are never forwarded. A prefix with no follow‑up within 1.5 s
     falls back to toggling the grab.

**Macros:**
- User‑defined in the config (TOML). Each is a named sequence of steps:
  - `chord`: e.g. `Ctrl+Alt+Del`
  - `press` / `release`
  - `type "text"`
  - `delay ms`
- Each macro can be bound to a panel button and a command‑layer key, and optionally limited to
  specific targets.
- **Running a macro:**
  - The host expands it into timed keyboard‑state snapshots.
  - Steps are sent as ordinary encrypted frames, and the dongle acknowledges each one so the host
    paces the sequence.
  - The dongle's failsafe still applies: if the link drops mid‑macro, everything is released.
  - Long macros can be **cancelled** with the hotkey.
- **`type "text"` needs the target's keyboard layout.**
  - HID sends key positions, not characters, so each target has a `layout` setting (default
    `en-US`; others such as `en-GB` and `de-DE`) used to convert characters into keystrokes.
  - Characters missing from the layout are refused rather than guessed.
  - Optional: a **"type clipboard"** soft key that pastes the host's clipboard text into the target
    as keystrokes. Useful for industrial PCs with no network.
- **Safety:**
  - Show a confirmation the first time a macro is used on each target.
  - Rate‑limit typing (default 10 ms per key, configurable; slow PLC HMIs drop fast input).
  - The UI lists exactly what each macro will send.

---

## 5c. App UI: no hidden state (user requirement)

**No tray/background app.** A normal window is shown whenever HIDCast runs, and closing it quits the
app and releases everything. The user must never wonder "why isn't my keyboard working?".

- **Status banner** (large, colour‑coded, plain language):
  - grey *Searching*
  - blue *Connected, released*: "your keyboard & mouse control THIS computer"
  - orange/red **CAPTURED**: "going to <target>. To get them back: double‑tap Right Alt/⌥, then Esc"
  - purple *Command layer*: lists the keys
  - yellow *Auto‑released (reason)*: shown for a few seconds
- **Always‑on‑top, click‑through overlay** while captured: "● Controlling <target> · double‑tap
  Right ⌥ to return". The window border also turns orange while captured.
- **Audio cues**: distinct tones on capture and release, because the user is looking at the
  target's screen, not this one.
- **Emergency release independent of the hotkey**: hold **both Shift keys for 3 s**. Shown in
  every state. The watchdog and link‑loss auto‑release remain.
- "Control <target>" button (an alternative to the hotkey), receiver selector, link status, and
  the target's lock LEDs.
- Soft‑key panel, macros, "Type clipboard" (§5b).
- macOS permissions screen with steps and buttons that open the right Settings pages.
- Tech: **GPUI** via Longbridge's `gpui-kit` (gpui-component + Lucide icons), pinned exactly. The overlay is a GPUI `PopUp` window plus native click-through on macOS (`gui/native.rs`). Visual direction: ISA-101-style calm greys, safety amber (#F0A202) only for the captured state, route-diagram hero, keycap shortcuts.

---

## 6. Phases

**Phase 0 — Foundations (single agent, ~1 day)**
- Workspace skeleton, CI (host on 3 OSes, plus a firmware cross‑build).
- `hidcast-proto`: messages, crypto framing, HID state types, with unit tests and test vectors.

**Phase 1 — three tracks in parallel**

| Track | Scope | Done when |
|---|---|---|
| **A. Firmware** | Embassy USB composite (boot kbd, boot mouse, consumer, vendor iface with MS OS 2.0 descriptors so Windows needs no driver). Vendor requests GetInfo / Provision / EnterDfu. Flash storage. LED. A test mode that types a string. | The dongle enumerates on Win/mac/Linux and works in a BIOS screen |
| **B. Flashing + USB management (host)** | `hidcast-flash`: `Flasher` trait. **UF2 first**: find the drive, build the UF2 (base 0x26000, plus the key page), copy it, wait for the dongle to re‑enumerate. Nordic DFU (port of `nrfdfu-rs`) second. Board profiles. `nusb` management client. | `hidcast flash` turns the blank test board into a HIDCast receiver; `hidcast info` reads it |
| **C. Capture** | `CaptureBackend` for Windows, macOS and Linux; mapping to HID usage codes; hotkey and command‑layer state machine | A CLI prints HID reports while grabbed, the hotkey releases, and no keys get stuck |

**Phase 2 — BLE link (two tracks)**
- **D. Firmware BLE:** TrouBLE peripheral, GATT service, session crypto, failsafe timers, and a
  connection‑parameter request for a 7.5–15 ms interval.
- **E. Host link:** btleplug scan and tag matching, handshake, reconnect, coalescing, heartbeat.
- **Milestone:** end‑to‑end typing and mouse movement on the target. Measure latency on each host OS.

**Phase 3 — Product**
- Provisioning UX with the button confirmation, the keyring, and multiple receivers (names, Identify).
- **App window, not a tray app** (§5c): status banner, captured overlay, audio cues, emergency release.
- **Soft‑key panel, command layer, macro engine** (§5b):
  - The command layer belongs in Track C's hotkey state machine; build it early.
  - The panel and the macro editor come in this phase.
  - Layout tables for `type "text"`.
- Firmware update path, factory reset, re‑key.
- Packaging: signed, notarized macOS .app; Windows MSI/exe; Linux AppImage/.deb with a udev rule.

**Phase 4 — Hardening**
- Fuzz the frame parser (`cargo fuzz`).
- Replay and tamper tests.
- Soak test: 8 h of mouse jiggle with link drops.
- Test on real industrial PCs: BIOS, USB 1.1 hubs, KVM switches.

---

## 6a. Target OS detection (step 4, queued)

The receiver fingerprints the target's OS from USB enumeration behaviour:
- descriptor request order and lengths (e.g. Linux asks for strings with wLength 255)
- Windows‑only MS OS 2.0 descriptor requests
- boot‑protocol use means BIOS/UEFI

It reports the result over the sealed session.
- **It's a hint, not truth.** Hubs, KVMs and VMs can confuse it, so the user can override it per
  receiver. It can't detect the keyboard *layout*; that stays manual.
- **Uses:**
  - Show "Windows PC / Mac / Linux PC (detected)" and "in BIOS/UEFI".
  - OS‑aware soft keys. Lock: Win+L / Ctrl+⌘+Q. Task Manager ↔ Force Quit (⌥⌘Esc).
  - OS‑scoped macros.
  - **Optional Cmd↔Ctrl swap** when the controlling OS and the target OS differ (Mac → Windows/Linux:
    ⌘C sends Ctrl+C). It's a pure modifier remap of keyboard snapshots: LGUI↔LCTRL, RGUI↔RCTRL.
    Per‑receiver setting, default **on** for Mac→PC. Never applied to the hotkey or the emergency
    release.

---

## 6b. Future: iOS and Android apps

**The iOS app now has its own detailed plan: [IOS_PLAN.md](IOS_PLAN.md).** The notes below are
the original sketch; where they differ, IOS_PLAN.md wins (e.g. BLE goes through CoreBluetooth in
Swift, not btleplug).

The dongle and protocol don't change. The phone or tablet is just another BLE central holding a
receiver's key.

- **What a mobile app can do:**
  - **Touch remote:** on‑screen trackpad, keyboard, soft keys, macros, "type clipboard". Works on
    any phone.
  - **Hardware keyboard and trackpad on a tablet, while the app is in the foreground:**
    - iPadOS: `GCKeyboard` / `UIPress` key events, and **pointer lock**
      (`prefersPointerLocked`) for relative mouse deltas.
    - Android: hardware key events, and **pointer capture** (`View.requestPointerCapture`).
    - This turns an iPad or Android tablet with a keyboard into a pocket KVM controller for
      industrial PCs.
  - **Not possible:** global capture of other apps' input (neither OS allows it), and flashing a
    dongle from iOS (no USB mass storage or serial access).
  - **Android only:** UF2 or Nordic‑DFU flashing over USB‑OTG is possible later.
- **Shared Rust core:**
  - `hidcast-proto`, the session/link logic and macros are compiled for iOS and Android and
    exposed to Swift/Kotlin with **UniFFI**.
  - BLE goes either through btleplug's iOS/Android backends or through a thin native BLE
    transport implementing the `Transport` trait.
  - UI is native: SwiftUI and Jetpack Compose.
- **Keys on mobile:** the iOS Keychain and Android Keystore. Desktop → mobile key transfer via a
  one‑time QR code, encrypted with a short code shown on the desktop. The same key can live on
  several controllers; the dongle still allows only one connection at a time.
- **Impact on current work:** keep the `Controller` and UiState logic free of desktop‑only
  dependencies (capture backends behind a trait, no eframe), so it can move into a shared
  `hidcast-core` crate.

---

## 7. Risks and open questions (verify early, mostly in Phase 1)

1. **Booting at 0x26000 while S140 sits unused at 0x1000.** RMK and ZMK do this on nice!nano
   boards, but it needs a first test with a "blink plus USB HID" image. **This is the first
   hardware milestone on the board you have.**
2. **GPREGRET entry to the bootloader** (`0x57` for UF2, `0xB1` for PCA10059). Double‑tap RST,
   which needs physical access, always works.
3. **Clone boards vary** in LED pins, whether a 32 kHz crystal is fitted, and bootloader builds.
   Board profiles absorb this. Use the internal RC oscillator (LFRC) as the BLE low‑frequency
   clock if a board has no crystal.
4. **Physical key extraction.** The SWD pads are exposed and APPROTECT on older chip revisions can
   be bypassed. Someone who steals a dongle could recover its key, so revoke that key in the app
   (forget the dongle, then re‑key the others).
   - **The UF2 bootloader serves the key page as well.** While the dongle is in the bootloader,
     whatever it is plugged into can read `CURRENT.UF2`, including the key page at 0xAC000, and
     write new firmware. This is inherent to the stock bootloader, and double‑tap RST gets there
     without any software. **Physical access = key access.**
   - Release firmware therefore never enters the bootloader on a USB request, only on the sealed
     BLE `EnterBootloader`. The host sends that only when the dongle is on its own USB port.
   - Dev builds (`FLAVOR=dev`) accept the USB request and must never be left on a target PC.
     `hidcast info` shows the flavor, and `hidcast flash` warns loudly about dev images.
   - `--dry-run` `.uf2` files that contain a key are written with mode 0600; delete them after
     use.
3. **Windows connection interval.** Windows 10 may give 30–50 ms and ignore the dongle's request.
   Measure with nRF Sniffer. If it's too slow, revisit ESB with a second dongle.
4. **Windows Raw Input while the LL hook is swallowing events.** Prototype first in Track C.
5. **SET_PROTOCOL (boot ↔ report) handling in `embassy-usb` HID.** May need a small patch or a custom class.
6. **Nordic SDC licence.** It only allows use on Nordic chips, which is fine, but include the licence text.
7. **USB VID:PID.** Use the pid.codes test PID `1209:0001` during development and apply for a real
   PID (open source) or buy one before release.
8. **No debug probe.** Firmware logs go over the vendor interface or a debug CDC‑ACM port. Every
   flash cycle is press‑button‑then‑DFU, roughly 5 s, which is acceptable. An SWD probe (solder
   pads on the back of the dongle) is optional but speeds up firmware debugging.

## 8. What's needed from you
- **Have:** one nice!nano‑style UF2 board (blank; `Board-ID: nRF52840-nicenano`). It's enough for
  Phases 0–2. Later: a second board for multi‑receiver testing, a genuine PCA10059 for the Nordic
  DFU path, and other clones.
- Optional: a fine wire or tweezers to short RST to GND (bootloader recovery).
- Test machines: one host per OS you care about, plus a representative industrial PC.
- An Apple Developer ID if macOS distribution matters (signing affects permission persistence).
