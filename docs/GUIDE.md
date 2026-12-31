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

## Status

- **macOS and Windows hosts:** both supported dongles (MDK USB Dongle over UF2 and Holyiot-24031 /
  PCA10059 over Nordic DFU) are tested on real hardware for set-up, updates, and live control.
- **iOS companion app ([ios/README.md](../ios/README.md)):** tested on real hardware (iPhone →
  dongle → Mac).
- **Linux host (experimental):** compiles and passes automated tests, but has not yet been tested
  on real hardware.
- **Unsupported `nice!nano` clones:** the tested Annadue clone works from macOS and iOS, but fails
  on Windows (Intel Bluetooth) due to an off-frequency 32 MHz crystal (see below).

### Known issues

- **An iPhone or iPad target is shown as a Mac.** A Mac and an iPad read the receiver's USB
  descriptors the same way, so the receiver can't tell them apart and reports both as a Mac
  (firmware 0.2.6 or later; older firmware reports a Mac as "iPadOS/iOS", so update it). The
  keys and shortcuts are the same for both; a macro limited to `ios` isn't offered.
- **Caps Lock on a Mac target covers only what HIDCast types.** macOS keeps Caps Lock for each
  keyboard separately, and the receiver is a keyboard of its own. Caps Lock sent through
  HIDCast shows the Mac's Caps Lock indicator and capitalises what HIDCast types. Typing on the
  Mac's own keyboard stays in lower case, and its Caps Lock light stays off.

## Supported dongles

Two boards are supported: the app bundles firmware for them and sets up only them.

| Board | Bootloader | Status |
|---|---|---|
| [GeeekPi / makerdiary nRF52840 MDK USB Dongle](https://www.amazon.co.uk/dp/B07TSJHTSY) (`mdkdongle`) | makerdiary UF2 0.7.1 (shows up as a `UF2BOOT` drive) | ✅ supported: tested on macOS and Windows (Linux experimental) |
| nice!nano / "SuperMini nRF52840" clones (tested: [Annadue nRF52840 board](https://www.amazon.co.uk/dp/B0DGWWZGPD)) | Adafruit UF2 (`NICENANO` drive) | not supported: works from macOS and iOS, but a Windows laptop can't find the tested board, whose radio is off frequency (see below) |
| [Holyiot-24031](https://www.aliexpress.com/item/1005011752723619.html) and other clones of the Nordic nRF52840 Dongle, PCA10059 (`pca10059`) | Nordic Open USB bootloader (a serial port, `1915:521F`) | ✅ supported: tested on macOS and Windows (Linux experimental) |

The firmware for the unsupported board still builds (`./firmware/build.sh nicenano`), and
`hidcast flash --board nicenano --firmware <image>` still writes it, for development. The window
says "Board not supported" for it.

## Quick start (from source)

On Windows, [WINDOWS.md](WINDOWS.md) has the same steps for PowerShell, from `git pull` to the
running app.

```sh
# 0. Prerequisites: Rust stable, plus
rustup target add thumbv7em-none-eabihf && rustup component add llvm-tools
#    (Linux: libdbus-1-dev pkg-config libasound2-dev, and for the window (GPUI):
#     libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libx11-xcb-dev libxcb1-dev
#     libfontconfig-dev libfreetype-dev, plus a Vulkan driver (libvulkan1 + mesa-vulkan-drivers).
#     Firmware builds need libclang.)

# 1. Build the release firmware for every supported board, and tell the app build where it is
FLAVOR=release ./firmware/build.sh all
export HIDCAST_FIRMWARE_DIR=firmware/dist/release

# 2. Plug a dongle into THIS computer. A new one: hold its button while plugging it in
#    (MDK dongle), or press its button once (Holyiot-24031).
#    One that already runs HIDCast: press its button twice (see "Dongle light and button").
cargo run -p hidcast-app -- devices
cargo run -p hidcast-app -- flash --name line3     # generates + stores a key, flashes, verifies
cargo run -p hidcast-app -- receivers set-layout line3 en-GB   # target keyboard layout

# 3. Move the dongle to the target PC, then on this computer:
cargo run -p hidcast-app -- scan
cargo run -p hidcast-app -- send --identify       # dongle LED blinks fast
cargo run -p hidcast-app                           # the app window
cargo run -p hidcast-app -- connect                # same, terminal only (no macro keys)
```

> After each flash macOS shows **"Disk Not Ejected Properly: UF2BOOT"**. That's expected: the
> bootloader restarts the moment the last block arrives, so the drive vanishes without an eject.

> **Don't run `connect` with the dongle plugged into the same computer.** The app would capture
> what the dongle types and send it straight back.

> If `firmware/dist` still holds a development build from earlier, `hidcast flash` writes that
> file instead of the bundled release image, and prints a warning box. Delete the old files, or
> pass `--firmware firmware/dist/release/hidcast-<board>.bin`.

The app bundles the firmware it finds when it is built (`firmware/dist`, or the folder
`HIDCAST_FIRMWARE_DIR` names; a relative path counts from the repository root) and writes that to
the dongles it sets up. The build warns when a board's firmware is missing or is not the version
in `firmware/Cargo.toml`, and when a `--release` build bundles development firmware.

### Working on the firmware

`./firmware/build.sh mdkdongle` (no `FLAVOR`) makes a development build in `firmware/dist`. With
`HIDCAST_FIRMWARE_DIR` unset, `cargo run -p hidcast-app` bundles it. `hidcast flash` takes
`firmware/dist/hidcast-<board>.bin` (in the current folder, or in the source tree it was built
from) ahead of the bundled image whenever that file exists, and prints which file it uses and
its flavor; `--firmware PATH` names another. A development build restarts into its
bootloader on a USB request and after a crash, and types a test string on request. That saves
shorting the reset pads at the bench, and it is why such a build must never be left plugged into
another computer: see [Security](#security-in-short).

## Taking and giving back control

| Action | Keys |
|---|---|
| Control the target / give control back | **double‑tap Right Alt** (Right ⌥ Option on Mac) |
| Command layer (while controlling) | double‑tap Right Alt, then: **Del**/**Backspace** = Ctrl+Alt+Del · **L** = lock (Win+L) · **1–9** = macro (in the window; `hidcast connect` has no macro keys, use `hidcast send --macro`) · **Esc** = return control |
| Give control back, whatever the hotkey is | hold **both Shift keys** together for half a second (can be switched off in Settings) |

Control also returns to this computer automatically if the Bluetooth link drops or the app stops
responding. Changing the hotkey: `--hotkey "Ctrl+Alt+Space"` or `--hotkey "double-tap RCtrl"`.

**Linux: screen lock, switching users, sleep.** Control also returns to this computer when its
screen locks or its screen saver starts, when you switch to another user or virtual terminal,
and before it goes to sleep. While that lasts, the hotkey and **Take control** do nothing.
Afterwards the window says why control came back. Take control again yourself: HIDCast never
does it for you.

While you control another computer, this one sees no keyboard or mouse activity, so its idle
timer keeps running and its screen locks after the usual time. If that interrupts your work,
lengthen the lock or blank-screen delay in this computer's settings.

HIDCast learns about the lock from logind (GNOME and KDE report it there) and from the desktop's
screen saver service (`org.freedesktop.ScreenSaver`, `org.gnome.ScreenSaver`). A lock screen
that tells neither (i3lock, a bare swaylock, xscreensaver) can't be seen: return control before
you leave, or what you type at the lock screen goes to the other computer. Text or a macro
started from the window keeps going when the screen locks; sleep stops it.

**Linux: keys held while taking control.** If a key or mouse button is down when you take
control, HIDCast waits until everything is let go. The window says "Let go of all keys and mouse
buttons to control …" and your input stays on this computer until then. After 5 seconds it gives
up and says so. **Cancel**, or the hotkey again, takes the request back.

If the keyboard and mouse can't be taken over, control stays on this computer and the window
says so. Key remappers that hold the physical keyboard themselves (keyd, kmonad) are fine:
HIDCast takes over the keyboard they create.

## Soft keys, macros, typing

```sh
hidcast macros soft-keys                 # built-in keys the host OS won't let you press (Ctrl+Alt+Del, Win+L, …)
hidcast send --soft "Ctrl+Alt+Del"
hidcast macros init                      # writes a commented macros.toml
hidcast macros list
hidcast send --macro 1
hidcast send --text "hello\n"            # uses the receiver's layout (en-US, en-GB, en-GB-mac)
```

Soft keys, macros and typed text go out in steps, and each step waits for the receiver to
confirm that the target computer has taken the keys. If it doesn't (the target is asleep, or the
receiver isn't plugged into a running computer), sending stops with a message and the keys it
sent are released, in the window and in `hidcast send` alike. That takes receiver firmware
0.2.4 or later. Older firmware confirms a step whether or not the keys went out, so a paste to a
sleeping computer looks successful: update such a receiver (**Update firmware** in the window,
or `hidcast flash --update`).

**A sleeping target.** With receiver firmware 0.2.9 or later, a key wakes a sleeping target
computer the way its own USB keyboard would, if that computer allows USB devices to wake it
(most do for a keyboard). While you are in control, the first key or mouse button you press
wakes it and is not typed; moving the mouse does not. A soft key in the window wakes it first
and is sent once it is awake. Typed text and macros only wake it and send nothing: run them
again when the computer is ready for them. When the receiver can't wake the target (older
firmware, or the target does not allow it), the window says **The target computer is asleep**
and the buttons that send are switched off until it is awake again.

## In the window

- **The receiver menu** (the name at the top left): with one receiver saved, HIDCast connects
  to it when it opens. With several, it searches, and connects by itself when exactly one of
  them is in range; otherwise choose one from the menu, which lists the ones in range first.
  **Search again** repeats the search.
- **Help** (the question mark, or F1): the basics in one sheet. Setting up a receiver, taking
  and returning control with the hotkey in use, the tools and the command keys, and what the
  receiver's light says.
- **Settings** (the gear): the take-control hotkey (pick a preset, or record your own
  combination), sounds, open HIDCast at login, and for the selected receiver its keyboard
  layout and target computer (automatic, Windows, Mac or Linux). Also a button that opens the
  log folder.
- **Keys go to the other computer as you press them.** On a Mac controlling a PC, ⌘ is the
  Windows key and Ctrl is Ctrl: copy is Ctrl+C there, as on that PC's own keyboard.
- **Settings → Receivers and keys** has everything about keys in one place: where they are
  kept, a password-protected backup of them (see [Security](#security-in-short)), and
  **Saved on this computer → Manage…**, which lists every receiver saved here with a
  **Forget…** button each. Forget deletes that receiver's key from this computer, also when
  the receiver isn't selected or plugged in here: the way to clear out the ones you no longer
  have.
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
  so and sends nothing ("A sleeping target" above).
- **Replace key** gives a receiver plugged into this computer a new key. If it already runs the
  firmware bundled with the app, only the 4 KiB key page is written (16 UF2 blocks); otherwise
  (or over Nordic DFU) the whole image is. `hidcast flash` does the same; `--full` forces the
  whole image.
- **A receiver from another computer** (one whose key this computer doesn't have) can be used
  from this one too, without changing its key. Plug it in here and press its button twice
  quickly: in update mode the window reads which key it holds and offers two things.
  **Keep its key and use it on this computer** copies the key to this computer, updates the
  receiver's firmware and leaves its key alone, so the computers that already use it keep
  working. **Set up again with a new key…** gives it a new key instead, and every other
  computer loses it. On the
  command line: `hidcast receivers adopt`, then `hidcast flash --update`. A receiver of this
  computer that is in update mode is recognised the same way and gets **Update firmware**.
  This works with UF2 boards (the MDK dongle), whose update mode shows the key; see
  [Security](#security-in-short) for what that means. A Holyiot-24031's update mode doesn't
  show it, so that one is set up again.

- **A receiver plugged into this computer** that is set up reads **Ready to deploy**, with
  three sections under it. **Receiver**: its name, the target's keyboard layout and system.
  **Firmware**: the version it runs, and **Up to date** or an **Update to x.y.z** button when
  the app has newer firmware for it. **Key**: **Replace key…** and **Forget…**. The lamp in
  the window's top bar blinks its light.

Only one HIDCast window runs at a time; opening it again brings the window forward.

### Setting up with other dongles plugged in

Setting up, replacing a key and updating firmware write one device, and check at every step that
it is the one you chose. The window and `hidcast flash` follow the same rules:

- Other dongles may stay plugged in when they can be told from it: running receivers by their
  USB serial number, boards in update mode (their bootloader) by their board type.
- Nothing starts while another board of the same type, or one that can't be identified, is in
  update mode, or while two running receivers can't be told apart (the same serial number, or
  none). The window shows the reason and disables its buttons; `hidcast flash` stops with it.
  Unplug the other one.
- A running receiver is asked to restart into its bootloader. Only a bootloader that appears
  after that request, says it is the same board and is the only such one is written. If another
  receiver disappears at the same moment, nothing is written.
- After the write, HIDCast waits for that same receiver: the one with its serial number, or the
  one that reports the key just written. A receiver that was already running is never taken for
  it.
- `hidcast flash --serial S` always means the running receiver with that serial number, which
  is then asked to enter its bootloader; a board that already sits in its bootloader is not it.
  Without `--serial`, `hidcast flash` writes the board that is in its bootloader and leaves
  running receivers alone, and only with no such board takes the running receiver.

The new key is saved before anything is written, so a receiver never ends up holding a key that
nobody has. In the window, the key it replaces stays saved until the receiver has been seen
running with the new one. Until then, an old key with the same name is listed as
"<name> (previous key)".

When the outcome is unclear (the write broke off part-way, or the receiver didn't come back in a
way that identifies it), both keys stay saved and the message names them. Find out which one the
receiver has (with it plugged into this computer, `hidcast info` shows the ID of its key and the
name that key is saved under), then delete the leftover: in Settings, **Receivers and keys → Manage…** and use its
**Forget…**, or run `hidcast receivers forget "<name>"`. `hidcast flash` saves the new key under
its own `--name` and leaves an older entry for the same receiver in place; forget that one the
same way.

### Logs

The window logs to a file, kept at three files of 2 MB each:

| OS | Folder |
|---|---|
| macOS | `~/Library/Logs/HIDCast` |
| Windows | `%LOCALAPPDATA%\HIDCast\logs` |
| Linux | `~/.local/state/hidcast` |

`-v` logs more detail (`-vv` for everything). The command-line tool logs to the terminal
(`RUST_LOG` works too).

## Dongle light and button

The light breathes in a colour that says what the dongle is doing (firmware 0.2.8 or later).
The line in the window is drawn in the same colours:

| Light | Meaning |
|---|---|
| red, slow | not set up: no key yet (set it up in the window, or `hidcast flash`) |
| amber, slow | set up, waiting for the app |
| cyan, quick | the app is connecting |
| green, slow | linked to the app |
| blue, slow | the app is controlling the computer the dongle is plugged into |
| a short flicker | a key press or release arrived from the app |
| red, quick | Bluetooth did not start (USB only) |
| pink, quick | the button was pressed: press it again within 3 seconds for update mode |
| white, fast blink | identify (2 s) |
| red, fast blink | a connection was refused (wrong key) |

Firmware 0.2.5 to 0.2.7 used other colours: yellow for no key, blue for waiting, green for
linked whether or not the app was in control.

Every colour is much dimmer while the computer the dongle is plugged into is asleep, off, or
not a computer (a charger).

A board with a single light (the nice!nano and its clones, from firmware 0.2.12) has one colour.
It moves like the others where it can, and differently where they rely on colour:

| Light | Meaning |
|---|---|
| slow blink, on and off | not set up: no key yet |
| slow breathing | set up, waiting for the app |
| quick breathing | the app is connecting |
| steady | linked to the app, in control or not |
| a short flicker | a key press or release arrived from the app |
| two short blinks a second | Bluetooth did not start (USB only) |
| fast blink | identify (2 s), a refused connection (0.3 s), or the 3 seconds for update mode |

It is dimmer too while the computer it is plugged into is asleep. On the SuperMini clones this
is the red light. Their blue light belongs to the battery charger and blinks when no battery is
connected: the firmware can't switch it.

**The button** restarts the dongle. Press it again while the light is pink (3 seconds) and the
dongle starts in update mode instead: it shows up as a `UF2BOOT` drive and the window can write
firmware and a key to it. Normally you don't need the button: the window and `hidcast flash
--update` ask a receiver to enter update mode themselves. The button is for when that isn't
possible, for example for a receiver whose key this computer doesn't have.

- With firmware older than 0.2.5 the two presses must be within half a second.
- A **new** dongle, before HIDCast is on it, reaches update mode by holding the button while
  plugging it in. That stops working once HIDCast runs on it: the first start makes the button
  the chip's reset line, permanently.
- In update mode a dongle shows its whole memory, key included, to the computer it is plugged
  into. So do this on your own computer, not on the one you control.

**On a Holyiot-24031** (and a Nordic PCA10059) the button works differently, because of
Nordic's bootloader:

- **One press** puts it in update mode, new or not: the light breathes red, and the dongle is a
  serial port instead of a `UF2BOOT` drive. There is no pink light and no 3 seconds. That red
  is the bootloader's own, not HIDCast's red for "not set up".
- It stays in update mode until HIDCast writes it, or until it is unplugged and plugged in
  again. So a press on a dongle that is in use takes it out of use until someone replugs it.
- Its update mode can't be asked for the key, so **Keep its key and use it on this computer**
  is not offered for it: a receiver from another computer is set up again with a new key.
- A set-up or an update takes about 15 seconds, and always writes the firmware and the key
  together.
- A new one arrives with Nordic's "nRF52 Connectivity" test firmware, light steady green.
  Setting it up replaces that.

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
- **Windows touchpads:** Windows hands a precision touchpad's two-finger scroll straight to the
  window under the pointer, past the hooks HIDCast captures with. So while you control the
  target, HIDCast reads the touchpad itself (Raw Input) and sends two-finger scrolling on, and it
  turns off Windows' own two-finger scrolling and pinch-zoom until you return control (Windows 11;
  on Windows 10 the local window scrolls too). The change isn't saved to your settings, and if
  HIDCast quits while in control, the next start turns them back on. Three- and four-finger
  gestures still act on this computer. `cargo run -p hidcast-capture --example wheel_probe`
  shows what the hooks and the touchpad report.

## Security, in short

- When the app flashes a dongle it also writes a random 256‑bit key, which it keeps in
  `keys.json` in its config folder, readable only by you, like SSH keys. So there are no
  Keychain password prompts. Anything running as your user could read it. To keep keys in the
  OS keychain instead, choose "System keychain" under Settings → Receivers and keys (it moves the
  existing keys), or put `key_store = "keychain"` in `settings.toml` in the same folder.
  Every keystroke is encrypted and authenticated with keys derived from it, and
  replayed packets are rejected. A key file elsewhere (`--keystore-file PATH`) is also readable
  only by you; its folder keeps the permissions it has, unless HIDCast has to create it.
- The dongle has no command to change its key; that takes a reflash, which needs physical access.
- **Physical access = key access.** In its bootloader (two presses of its button), the dongle's flash, key
  included, is readable over USB by whatever it is plugged into. If a dongle is lost, `hidcast
  receivers forget` it. HIDCast uses the same fact openly: "Keep its key and use it on this
  computer" reads
  the key of a receiver in update mode and saves it. It adds nothing an attacker didn't have:
  it needs the dongle in hand and its button pressed, and a running release receiver still
  gives its key to nobody.
- **Deploy release firmware.** The released apps bundle it, and so does the quick start above
  (`FLAVOR=release ./firmware/build.sh all`). `hidcast flash --firmware
  firmware/dist/release/hidcast-<board>.bin` writes a release image whatever else is built.
  - Over USB, release firmware tells the computer it is plugged into what it is (version,
    board, key ID) and, from 0.2.11, what its Bluetooth link is doing, which its light shows
    anyway. It blinks its light when asked. Nothing else.
  - Release firmware refuses bootloader requests over USB, so the target PC can't use them.
    `hidcast flash --update` reaches the bootloader over an authenticated Bluetooth session
    instead, when the dongle is plugged into this computer.
  - Development firmware (`firmware/build.sh` without `FLAVOR=release`) is for a dongle on your
    own desk. It enters its bootloader on a plain USB request and after any crash, and has test
    helpers, so software on the computer it is plugged into can restart it and read its key.
    `hidcast info` shows the flavor, `hidcast flash` and the window warn before they install a
    dev image, the window does not suggest one over release firmware, and a `--release` build of
    the app warns when it bundles one.
- `hidcast flash --dry-run` output that includes a key is created readable by you only (0600);
  delete it after use.
- **A key backup is as good as the keys in it.** Settings → **Receivers and keys → Save a
  backup…** (or `hidcast receivers export FILE`) writes every saved receiver, key and settings,
  to one file sealed with a password of at least 8 characters (Argon2id, ChaCha20-Poly1305).
  **Load a backup…** (`hidcast receivers import FILE`) on another computer adds the receivers
  it doesn't have yet and leaves the ones saved there as they are. Whoever has the file can try
  passwords for as long as they like, and the keys stay valid until each receiver is given a
  new one (**Replace key…**), so pick a long password and keep the file somewhere safe. A
  forgotten password can't be recovered.
- **Pairing a phone hands it the receiver's key.** **Pair a phone…**, in the view of a receiver
  plugged into this computer and in Settings → **Receiver** (or `hidcast receivers share NAME`,
  in a terminal), shows a QR code for HIDCast on the phone to scan. The QR code is the key, in
  the clear: anyone who scans or photographs it, or sees it in a screen share, can control that
  computer until the receiver is given a new key (**Replace key…**). So show it only where
  nobody else can see the screen. It needs no dongle on USB.
  Closing the dialog, which it also does by itself after 5 minutes, only takes the QR code off
  the screen; a copy of it stays valid.
  - A receiver takes one Bluetooth connection at a time. While the dialog is open the app
    drops its own connection to that receiver, so the phone can connect as soon as it has
    scanned, and connects again when the dialog closes (once the phone has let go). The
    dialog doesn't mention it.
  - With the receiver plugged into this computer (firmware 0.2.11 or later), the dialog says
    **Paired with your phone** when a controller that holds the key connects, and takes the
    QR code off the screen. It then says what comes next: move the receiver to the computer
    to control, or leave it plugged in and close HIDCast (there is a button) to control this
    computer from the phone. The receiver tells the app over USB; a receiver plugged in
    elsewhere can't, so the dialog then just shows the QR code.
- No forward secrecy: anyone who obtains the key could decrypt recorded traffic.

### The app window

Built with [GPUI](https://github.com/zed-industries/zed) through Longbridge's
[GPUI Kit](https://github.com/longbridge/gpui-kit) (`gpui-kit` = `gpui-component` plus the matching
`gpui-pre` snapshot of GPUI; pinned exactly in `crates/hidcast-app/Cargo.toml`, because the stack
moves weekly).

- `cargo run -p hidcast-app -- --gui-smoke-test=captured` shows a canned state for 2 s (no
  Bluetooth, no capture). States: `released`, `captured`, `command`, `auto`, `searching`,
  `permissions`, `empty`, `macro`, `pending`, `locked`, `auto-locked`, `auto-pending`,
  `usb-dev-firmware`.
- `cargo test -p hidcast-app watch_this_session -- --ignored --nocapture` prints the lock,
  session and sleep events HIDCast sees on this Linux desktop for a minute.
- `cargo run -p hidcast-app --features gui-shots -- --gui-shots DIR` renders every state, light and
  dark (plus the overlay and the dialogs), to PNGs offscreen with GPUI's headless renderer. No window
  appears. macOS and Linux only (GPUI has no headless renderer on Windows).
  The README screenshots (`docs/images`) come from the macOS renders, made on a Mac:
  `released.png` is `released-windows-light.png`, `controlling.png` is `captured-light.png`.
  (CI's `screenshots` job makes the same renders when CI is run by hand.)
- A dongle plugged into this computer gets a panel in the window: set up a new one (name + target
  keyboard layout), or update / identify / rename / re-key / forget one, or pair a phone with it. Take control is disabled
  while the selected receiver itself is plugged in here (it would loop). The firmware it writes is
  the one bundled at build time (`embed-firmware`, on by default: `firmware/dist/hidcast-<board>.bin`
  plus its `.flavor` / `.version`, or `$HIDCAST_FIRMWARE_DIR`), so rebuild the app after
  `firmware/build.sh`.
- Cross-checking Windows from macOS: `cargo check --target x86_64-pc-windows-msvc` runs
  `embed-resource` (GPUI's manifest and the app icon), which needs `llvm-rc` on `PATH`
  (`brew install llvm`, then add `$(brew --prefix llvm)/bin`). A Linux cross-check from macOS
  needs the packages above for the target (pkg-config), so Linux is checked on a Linux computer
  or in CI.

## How changes get in

Every change goes through a branch and a pull request; `main` only changes by merging one.

```sh
git config core.hooksPath .githooks     # once per clone: refuses commits on main and pushes to it
git switch main && git pull --ff-only
git switch -c short-name-for-the-change
# ...edit...
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
# ...commit...
git push -u origin HEAD
gh pr create --fill
gh pr merge --rebase                    # once CI is green; GitHub deletes the branch
git switch main && git pull --ff-only
```

CI (`.github/workflows/ci.yml`, on GitHub-hosted runners) runs on every pull request and on `main`
across Linux, macOS, Windows, the phone's core, and firmware for every board. Still test locally
before opening a pull request; what else to run for firmware, the phone's core and the window is in
[CLAUDE.md](../CLAUDE.md) ("Test locally").

Merging is not releasing: a release is a `v<version>` tag on `main` (below). The rules agents
follow for this are in [CLAUDE.md](../CLAUDE.md). Agents on the owner's machine don't run the Cargo
commands there: they send them to a build server with `forge-bs run` (same section of CLAUDE.md).

## Release builds

`.github/workflows/release.yml` builds everything on a `v*` tag and creates a **draft** GitHub
Release with SHA-256 sums once its `checks` job (`.github/workflows/ci.yml`: tests and Clippy on
Windows, Linux and macOS, the phone's core, and firmware for every board) is green. Run it by hand
(Actions → Release → Run workflow) to build without releasing.

**Version numbers.** Bump them before tagging, and with every change that warrants it:

- **Apps:** `[workspace.package] version` in `Cargo.toml`, and the same number as
  `MARKETING_VERSION` in `ios/project.yml` for the phone app (a test fails when they differ).
  **Firmware:** `version` in `firmware/Cargo.toml`.
- Scheme, while HIDCast is pre-release: the apps are on **0.3.N**, the firmware, which counts on
  its own, on **0.2.N**. The third number goes up by one for every feature, user-visible change
  or fix (0.3.1, 0.3.2, …); the second number and 1.0.0 only for a big step.
  Until 6 December 2026 the same builds were numbered 2.N.0 (firmware 2.7.0 is 0.2.7), and a
  receiver that still runs one reports that number.
- **Every firmware change needs a new firmware version.** The app treats a receiver running the
  same version and flavor as up to date, so replacing a key then writes only the key.

- Release firmware for every supported board (Linux, `FLAVOR=release ./firmware/build.sh all`),
  bundled into every app build. The workflow sets `HIDCAST_REQUIRE_RELEASE_FIRMWARE=1`, which
  fails an app build unless it bundles release firmware of the current version for every
  supported board.
- Windows: the portable `HIDCast-<ver>-windows-x64.exe` and an Inno Setup installer
  (`packaging/windows/hidcast.iss`).
- macOS: separate `HIDCast-<ver>-macos-arm64.dmg` and `…-macos-x86_64.dmg` (a universal app
  would be twice the size), built by `packaging/macos/build-app.sh`.
- Linux: `HIDCast-<ver>-linux-x64.tar.gz` with the binary, udev rule, desktop file and icon.

Locally: `packaging/macos/build-app.sh` (add `TARGET=x86_64-apple-darwin` for Intel), which
builds the firmware and applies the same check, or by hand from the repository root:

```sh
FLAVOR=release ./firmware/build.sh all
HIDCAST_FIRMWARE_DIR=firmware/dist/release HIDCAST_REQUIRE_RELEASE_FIRMWARE=1 \
  cargo build --release --locked -p hidcast-app
```

The release profile uses LTO and `opt-level = "s"`, so it takes a few minutes.

**Secrets** (all optional; without them the macOS app is signed ad-hoc and the release notes say
so):

| Secret | What |
|---|---|
| `MACOS_CERT_P12` | Developer ID Application certificate and key, `.p12`, base64 |
| `MACOS_CERT_PASSWORD` | its password |
| `NOTARY_KEY_P8`, `NOTARY_KEY_ID`, `NOTARY_ISSUER_ID` | App Store Connect API key for notarization |
| `APPLE_ID`, `APPLE_APP_PASSWORD`, `APPLE_TEAM_ID` | or an Apple ID with an app-specific password |
| `TAP_TOKEN` | Fine-grained token with `ignito-dev` as the resource owner, scoped to `homebrew-tap` with read and write access to Contents and Pull requests. Store it in the `hidcast` repository's Actions secrets. |

**Homebrew.** After publishing a release, run the workflow from the HIDCast checkout with the
version number without the leading `v`. For example, for `v0.3.13`, run

```sh
gh workflow run release.yml --ref main -f tap_version=0.3.13
```

The workflow fills the cask template (`packaging/homebrew/hidcast.rb`) with both DMG checksums
and opens a pull request against `ignito-dev/homebrew-tap`. Review and merge it, then verify
both downloads with `brew fetch --cask --arch=all ignito-dev/tap/hidcast`.

## Layout

| Path | What |
|---|---|
| `crates/hidcast-proto` | `no_std` protocol shared with the firmware: frames, crypto, session, HID types, board profiles |
| `crates/hidcast-flash` | UF2 / Nordic DFU flashing, device detection, USB management client |
| `crates/hidcast-capture` | per‑OS keyboard and mouse capture, hotkey and command‑layer router, typing layouts |
| `crates/hidcast-link` | Bluetooth LE central for the desktop: connect and reconnect, session, pacing, typing and macro jobs |
| `crates/hidcast-macros` | macros and soft keys |
| `crates/hidcast-app` | the `hidcast` binary: window, CLI, key store |
| `crates/hidcast-core`, `crates/hidcast-ffi` | the same session logic without I/O for phones, the pairing code, and its UniFFI bindings (Swift now, Kotlin later) |
| `ios/` | iOS app (SwiftUI, XcodeGen project) and `ios/HIDCastCore`, the Swift package around the generated bindings (`scripts/build-ios-core.sh`); see [ios/README.md](../ios/README.md) |
| `firmware/` | Embassy firmware for the dongle (USB HID plus a BLE peripheral); one folder per board in `firmware/boards` |
| `packaging/` | macOS `.app` bundle, Windows installer, Linux udev rule and desktop file, Homebrew cask |
| `scripts/` | `run-app.sh` (a signed macOS app bundle for development), `build-ios-core.sh`, `test-ios.sh` (the iOS app's tests in a simulator) |

## Licence

GNU General Public License v3.0 ([LICENSE](../LICENSE)). The firmware links Nordic's SoftDevice
Controller and MPSL libraries, which are under Nordic's licence
([firmware/LICENSE-NORDIC](../firmware/LICENSE-NORDIC)), with a GPLv3 section 7 linking exception
([firmware/LICENSE-EXCEPTION](../firmware/LICENSE-EXCEPTION)).
