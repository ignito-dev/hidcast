# HIDCast guide

Details for building, the command-line tool, and troubleshooting. Start with the [README](../README.md).

**A KVM without the V.** Control another computer (typically an industrial PC) with this
computer's keyboard and mouse, through one nRF52840 USB dongle and your computer's built‑in
Bluetooth.

```
 this computer (HIDCast app) ── Bluetooth LE, encrypted ──▶ dongle ── USB keyboard + mouse ──▶ target PC
```

The target needs no software and no drivers. The dongle is a standard boot‑protocol keyboard and
mouse, so it works in BIOS/UEFI setup too.

See [PLAN.md](../PLAN.md) for the design, the security model and the roadmap.

## Status

Working on real hardware: macOS host → nice!nano‑style dongle → Windows PC, Windows host
(2.3.0 CI build) → MDK dongle → Mac, and an iPhone (test app, see [IOS_PLAN.md](../IOS_PLAN.md))
→ dongle → Mac.
- Linux hosts compile but are untested.
- The Nordic PCA10059 dongle flash path is untested.

### Known issues

- **A Mac target is detected as "iPadOS/iOS".** The receiver's USB fingerprinting misreads macOS
  (seen on macOS 27 with both tested dongles). Control still works; until it's fixed, set
  "Target computer" to macOS by hand if shortcuts come out wrong.
- **The iPhone test app's remaining checks are outstanding** (Caps Lock from the phone, pointer
  frames per second, kill-the-app release); see [IOS_PLAN.md](../IOS_PLAN.md).

## Supported dongles

| Board | Bootloader | Status |
|---|---|---|
| nice!nano / "SuperMini nRF52840" clones (tested: [Annadue nRF52840 board](https://www.amazon.co.uk/dp/B0DGWWZGPD)) | Adafruit UF2 (shows up as a `NICENANO` drive) | ✅ macOS and iOS; ❌ a Windows laptop can't find the tested board: its radio is off frequency (see below) |
| [GeeekPi / makerdiary nRF52840 MDK USB Dongle](https://www.amazon.co.uk/dp/B07TSJHTSY) | makerdiary UF2 0.7.1 (shows up as a `UF2BOOT` drive; hold the button while plugging in) | ✅ macOS and Windows: set up from the Windows app and controlled a Mac (`mdkdongle`) |
| Nordic nRF52840 Dongle (PCA10059) | Nordic Open USB bootloader | written, untested |

## Quick start (from source)

```sh
# 0. Prerequisites: Rust stable, plus
rustup target add thumbv7em-none-eabihf && rustup component add llvm-tools
#    (Linux: libdbus-1-dev pkg-config libasound2-dev, and for the window (GPUI):
#     libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libx11-xcb-dev libxcb1-dev
#     libfontconfig-dev libfreetype-dev, plus a Vulkan driver (libvulkan1 + mesa-vulkan-drivers).
#     Firmware builds need libclang.)

# 1. Build the firmware
./firmware/build.sh nicenano            # dev build (test helpers on; never deploy, see Security)

# 2. Plug a dongle into THIS computer. If it doesn't show up as a drive,
#    short its RST pad to GND twice quickly.
cargo run -p hidcast-app -- devices
cargo run -p hidcast-app -- flash --name line3     # generates + stores a key, flashes, verifies
cargo run -p hidcast-app -- receivers set-layout line3 en-GB   # target keyboard layout

# 3. Move the dongle to the target PC, then on this computer:
cargo run -p hidcast-app -- scan
cargo run -p hidcast-app -- send --identify       # dongle LED blinks fast
cargo run -p hidcast-app                           # the app window
cargo run -p hidcast-app -- connect                # same, terminal only (no macro keys)
```

> After each flash macOS shows **"Disk Not Ejected Properly: NICENANO"**. That's expected: the
> bootloader restarts the moment the last block arrives, so the drive vanishes without an eject.

> **Don't run `connect` with the dongle plugged into the same computer.** The app would capture
> what the dongle types and send it straight back.

## Taking and giving back control

| Action | Keys |
|---|---|
| Control the target / give control back | **double‑tap Right Alt** (Right ⌥ Option on Mac) |
| Command layer (while controlling) | double‑tap Right Alt, then: **Del**/**Backspace** = Ctrl+Alt+Del · **L** = lock (Win+L) · **1–9** = macro (in the window; `hidcast connect` has no macro keys, use `hidcast send --macro`) · **Esc** = return control |
| **Emergency release** | hold **both Shift keys for 3 seconds** |

Control also returns to this computer automatically if the Bluetooth link drops or the app stops
responding. Changing the hotkey: `--hotkey "Ctrl+Alt+Space"` or `--hotkey "double-tap RCtrl"`.

## Soft keys, macros, typing

```sh
hidcast macros soft-keys                 # built-in keys the host OS won't let you press (Ctrl+Alt+Del, Win+L, …)
hidcast send --soft "Ctrl+Alt+Del"
hidcast macros init                      # writes a commented macros.toml
hidcast macros list
hidcast send --macro 1
hidcast send --text "hello\n"            # uses the receiver's layout (en-US, en-GB, en-GB-mac)
```

## In the window

- **Settings** (the gear): the take-control hotkey (pick a preset, or record your own
  combination), sounds, open HIDCast at login, and for the selected receiver its keyboard
  layout, target computer (automatic, Windows, Mac or Linux) and the ⌘/Ctrl swap. Also where
  keys are kept and a button that opens the log folder. **Forget…** deletes the selected
  receiver's key from this computer, also when the receiver isn't plugged in here.
- **Macros:** "Send keys" lists the soft keys you use most and the recent ones, plus your
  macros. The macro editor adds, edits and reorders steps, sets the command key (1–9), the
  systems a macro runs on and "Ask before running", and has a test run. Macros are saved in
  `macros.toml` in the config folder, so the CLI sees them too.
- **Type text:** type the clipboard, a text file (pick one or drop it on the window) or a few
  lines you enter. A preview shows the first lines, highlights characters the receiver's layout
  can't type, and estimates the time. Options per receiver: speed, Enter or skip blank lines,
  and a wait after each line. A progress bar with **Stop** shows while it types; Stop ends it at
  once and releases the key it was on, while keys you are holding yourself stay held. If the
  target computer is asleep, or the receiver isn't plugged into a running computer, HIDCast says
  so and sends nothing.
- **Replace key** gives a receiver plugged into this computer a new key. If it already runs the
  firmware bundled with the app, only the 4 KiB key page is written (16 UF2 blocks); otherwise
  (or over Nordic DFU) the whole image is. `hidcast flash` does the same; `--full` forces the
  whole image.

Only one HIDCast window runs at a time; opening it again brings the window forward.

### Logs

The window logs to a file, kept at three files of 2 MB each:

| OS | Folder |
|---|---|
| macOS | `~/Library/Logs/HIDCast` |
| Windows | `%LOCALAPPDATA%\HIDCast\logs` |
| Linux | `~/.local/state/hidcast` |

`-v` logs more detail (`-vv` for everything). The command-line tool logs to the terminal
(`RUST_LOG` works too).

## Dongle LED

| Pattern | Meaning |
|---|---|
| slow blink | no key: not paired (flash it with `hidcast flash`) |
| short blip every 2 s | waiting for the app (advertising) |
| on, off‑blink every 2 s | connected, encrypted session active |
| double blink | Bluetooth unavailable (USB only) |
| fast | identify |

### If a computer can't find the dongle

Some cheap boards have a 32 MHz crystal that is too far off, so the radio transmits slightly off
frequency. Tolerant radios (Apple's) still hear it; stricter ones (Intel's, in many Windows
laptops) don't see it at all. To check a board, flash a dev build and run:

```
hidcast clock-check            # 30 s; --seconds 120 for more precision
```

It reports the 32 MHz crystal's error and the radio offset it causes (Bluetooth allows
±150 kHz), the 32.768 kHz timing clock's error against what the firmware declares, and the two
compared on the board itself. The computer's own clock is the reference, so allow about ±20 ppm.
Firmware can't correct the 32 MHz crystal on the nRF52840: use a different board.

The 32.768 kHz crystal is checked at every boot instead: if it runs more than ±100 ppm from the
32 MHz crystal, the firmware uses the calibrated RC oscillator. `hidcast info` shows the choice and
the measured error.

## Permissions

- **macOS:** System Settings → Privacy & Security → **Input Monitoring** and **Accessibility** for
  HIDCast (or the terminal you run it from), and Bluetooth when asked. Use a stably signed build
  (`packaging/macos/build-app.sh`), or the grants are lost on every rebuild.
- **Linux:** add yourself to the `input` group and install `packaging/linux/70-hidcast.rules`.
- **Windows:** none. Input to elevated (admin) windows can't be captured unless HIDCast itself
  runs elevated.

## Security, in short

- When the app flashes a dongle it also writes a random 256‑bit key, which it keeps in
  `keys.json` in its config folder, readable only by you, like SSH keys. So there are no
  Keychain password prompts. Anything running as your user could read it. To keep keys in the
  OS keychain instead, choose "System keychain" under Settings → Where keys are kept (it moves the
  existing keys), or put `key_store = "keychain"` in `settings.toml` in the same folder.
  Every keystroke is encrypted and authenticated with keys derived from it, and
  replayed packets are rejected. A key file elsewhere (`--keystore-file PATH`) is also readable
  only by you; its folder keeps the permissions it has, unless HIDCast has to create it.
- The dongle has no command to change its key; that takes a reflash, which needs physical access.
- **Physical access = key access.** In its bootloader (double‑tap RST), the dongle's flash, key
  included, is readable over USB by whatever it is plugged into. If a dongle is lost, `hidcast
  receivers forget` it.
- **Deploy release firmware** (`FLAVOR=release ./firmware/build.sh nicenano`, then `hidcast flash
  --firmware firmware/dist/release/hidcast-nicenano.bin`).
  - Release firmware refuses bootloader requests over USB, so the target PC can't use them.
    `hidcast flash --update` reaches the bootloader over an authenticated Bluetooth session
    instead, when the dongle is plugged into this computer.
  - Dev builds accept the USB request and have test helpers. `hidcast info` shows the flavor, and
    `hidcast flash` warns about dev images.
- `hidcast flash --dry-run` output that includes a key is created readable by you only (0600);
  delete it after use.
- No forward secrecy: anyone who obtains the key could decrypt recorded traffic.

Details are in PLAN.md §4.

### The app window

Built with [GPUI](https://github.com/zed-industries/zed) through Longbridge's
[GPUI Kit](https://github.com/longbridge/gpui-kit) (`gpui-kit` = `gpui-component` plus the matching
`gpui-pre` snapshot of GPUI; pinned exactly in `crates/hidcast-app/Cargo.toml`, because the stack
moves weekly).

- `cargo run -p hidcast-app -- --gui-smoke-test=captured` shows a canned state for 2 s (no
  Bluetooth, no capture). States: `released`, `captured`, `command`, `auto`, `searching`,
  `permissions`, `empty`, `macro`.
- `cargo run -p hidcast-app --features gui-shots -- --gui-shots DIR` renders every state, light and
  dark (plus the overlay and the dialogs), to PNGs offscreen with GPUI's headless renderer. No window
  appears. macOS and Linux only (GPUI has no headless renderer on Windows).
- A dongle plugged into this computer gets a panel in the window: set up a new one (name + target
  keyboard layout), or update / identify / rename / re-key / forget one. Take control is disabled
  while the selected receiver itself is plugged in here (it would loop). The firmware it writes is
  the one bundled at build time (`embed-firmware`, on by default: `firmware/dist/hidcast-<board>.bin`
  plus its `.flavor` / `.version`, or `$HIDCAST_FIRMWARE_DIR`), so rebuild the app after
  `firmware/build.sh`.
- Cross-checking Windows from macOS: `cargo check --target x86_64-pc-windows-msvc` runs
  `embed-resource` (GPUI's manifest and the app icon), which needs `llvm-rc` on `PATH`
  (`brew install llvm`, then add `$(brew --prefix llvm)/bin`). A Linux cross-check from macOS
  needs the packages above for the target (pkg-config), so it is done in CI instead.

## Release builds

`.github/workflows/release.yml` builds everything on a `v*` tag and makes a **draft** GitHub
Release with SHA-256 sums. Run it by hand (Actions → Release → Run workflow) to build without
releasing.

**Version numbers.** Bump them before tagging, and with every change that warrants it:

- **App:** `[workspace.package] version` in `Cargo.toml`. **Firmware:** `version` in
  `firmware/Cargo.toml`.
- Scheme: **2.1.0, 2.2.0, 2.3.0, …** for features and user-visible changes, 2.1.1 for a pure
  fix, and a new major only for a big step.
- **Every firmware change needs a new firmware version.** The app treats a receiver running the
  same version and flavor as up to date, so replacing a key then writes only the key.

- Release firmware for every board (Linux), embedded into every app build.
- Windows: the portable `HIDCast-<ver>-windows-x64.exe` and an Inno Setup installer
  (`packaging/windows/hidcast.iss`).
- macOS: separate `HIDCast-<ver>-macos-arm64.dmg` and `…-macos-x86_64.dmg` (a universal app
  would be twice the size), built by `packaging/macos/build-app.sh`.
- Linux: `HIDCast-<ver>-linux-x64.tar.gz` with the binary, udev rule, desktop file and icon.

Locally: `packaging/macos/build-app.sh` (add `TARGET=x86_64-apple-darwin` for Intel), or
`HIDCAST_FIRMWARE_DIR=firmware/dist/release cargo build --release -p hidcast-app` after
`FLAVOR=release ./firmware/build.sh <board>`. The release profile uses LTO and `opt-level = "s"`,
so it takes a few minutes.

**Secrets** (all optional; without them the macOS app is signed ad-hoc and the release notes say
so):

| Secret | What |
|---|---|
| `MACOS_CERT_P12` | Developer ID Application certificate and key, `.p12`, base64 |
| `MACOS_CERT_PASSWORD` | its password |
| `NOTARY_KEY_P8`, `NOTARY_KEY_ID`, `NOTARY_ISSUER_ID` | App Store Connect API key for notarization |
| `APPLE_ID`, `APPLE_APP_PASSWORD`, `APPLE_TEAM_ID` | or an Apple ID with an app-specific password |
| `TAP_TOKEN` | a token that can push to `ignito-dev/homebrew-tap` |

**Homebrew:** after publishing a release, run the workflow by hand with `tap_version` set (e.g.
`0.1.0`). It fills the cask template (`packaging/homebrew/hidcast.rb`) with the dmg checksums and
opens a pull request against `ignito-dev/homebrew-tap`.

## Layout

| Path | What |
|---|---|
| `crates/hidcast-proto` | `no_std` protocol shared with the firmware: frames, crypto, session, HID types, board profiles |
| `crates/hidcast-flash` | UF2 / Nordic DFU flashing, device detection, USB management client |
| `crates/hidcast-capture` | per‑OS keyboard and mouse capture, hotkey and command‑layer router |
| `crates/hidcast-link` | Bluetooth LE central, session, coalescing, typing layouts |
| `crates/hidcast-macros` | macros and soft keys |
| `crates/hidcast-app` | the `hidcast` binary: window, CLI, key store |
| `crates/hidcast-core` | sans‑IO session driver and QR pairing for the phone apps |
| `crates/hidcast-ffi` | UniFFI bindings of `hidcast-core` (Swift now, Kotlin later) |
| `ios/` | iOS app (SwiftUI, XcodeGen project), see [ios/README.md](../ios/README.md) |
| `firmware/` | Embassy firmware for the dongle (USB HID plus a BLE peripheral) |
| `packaging/` | macOS `.app` bundle, Windows installer, Linux udev rule and desktop file, Homebrew cask |

## Licence

MIT OR Apache‑2.0. The firmware links Nordic's SoftDevice Controller and MPSL libraries, which
are under Nordic's licence (see `firmware/LICENSE-NORDIC`).
