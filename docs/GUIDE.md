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

Working on real hardware: macOS host → nice!nano‑style dongle → Windows PC.
- Windows and Linux hosts compile but are untested.
- The Nordic PCA10059 dongle flash path is untested.

## Supported dongles

| Board | Bootloader | Status |
|---|---|---|
| nice!nano / "SuperMini nRF52840" clones | Adafruit UF2 (shows up as a `NICENANO` drive) | ✅ tested |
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
cargo run -p hidcast-app -- connect                # same, terminal only
```

> After each flash macOS shows **"Disk Not Ejected Properly: NICENANO"**. That's expected: the
> bootloader restarts the moment the last block arrives, so the drive vanishes without an eject.

> **Don't run `connect` with the dongle plugged into the same computer.** The app would capture
> what the dongle types and send it straight back.

## Taking and giving back control

| Action | Keys |
|---|---|
| Control the target / give control back | **double‑tap Right Alt** (Right ⌥ Option on Mac) |
| Command layer (while controlling) | double‑tap Right Alt, then: **Del**/**Backspace** = Ctrl+Alt+Del · **L** = lock (Win+L) · **1–9** = macro · **Esc** = return control |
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

## Dongle LED

| Pattern | Meaning |
|---|---|
| slow blink | no key: not paired (flash it with `hidcast flash`) |
| short blip every 2 s | waiting for the app (advertising) |
| on, off‑blink every 2 s | connected, encrypted session active |
| double blink | Bluetooth unavailable (USB only) |
| fast | identify |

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
  replayed packets are rejected.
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

## Layout

| Path | What |
|---|---|
| `crates/hidcast-proto` | `no_std` protocol shared with the firmware: frames, crypto, session, HID types, board profiles |
| `crates/hidcast-flash` | UF2 / Nordic DFU flashing, device detection, USB management client |
| `crates/hidcast-capture` | per‑OS keyboard and mouse capture, hotkey and command‑layer router |
| `crates/hidcast-link` | Bluetooth LE central, session, coalescing, typing layouts |
| `crates/hidcast-macros` | macros and soft keys |
| `crates/hidcast-app` | the `hidcast` binary: window, CLI, key store |
| `firmware/` | Embassy firmware for the dongle (USB HID plus a BLE peripheral) |
| `packaging/` | macOS `.app` bundle, Linux udev rule and desktop file |

## Licence

MIT OR Apache‑2.0. The firmware links Nordic's SoftDevice Controller and MPSL libraries, which
are under Nordic's licence (see `firmware/LICENSE-NORDIC`).
