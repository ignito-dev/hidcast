<p align="center"><img src="assets/icon/png/hidcast-128.png" width="96" alt=""></p>

<h1 align="center">HIDCast</h1>

<p align="center">Use your laptop's keyboard and mouse on another computer, through a small USB dongle.<br>A KVM without the V.</p>

<p align="center">
  <img src="docs/images/released.png" width="380" alt="HIDCast window, ready to take control">
  &nbsp;
  <img src="docs/images/controlling.png" width="380" alt="HIDCast window while controlling the other computer">
</p>

## How it works

Plug the HIDCast dongle into the computer you want to control. It shows up there as an ordinary
USB keyboard and mouse, so no software or drivers are needed, and it even works in the BIOS.

On your laptop, open HIDCast and press **Take control**, or double‑tap the right Alt (⌥) key.
Your keyboard and mouse now drive the other computer over Bluetooth. Double‑tap again and press
Esc to come back.

It's handy for industrial PCs, headless machines, servers in a rack, or any computer where you'd
rather not dig out another keyboard.

## Features

- Nothing to install on the computer you control
- Works in BIOS/UEFI setup screens
- Encrypted, paired link between your laptop and the dongle
- Send keys your own computer keeps for itself, like Ctrl+Alt+Del or Win+L
- Macros, and typing out your clipboard
- Detects whether the other computer runs Windows, macOS or Linux, and adapts its shortcuts
- A second way back that doesn't depend on your shortcut: hold both Shift keys

## What you need

- A Mac, Windows or Linux computer with Bluetooth
- An nRF52840 USB dongle (see below), about £5–£20.

Plug a new dongle into your laptop and HIDCast offers to set it up.

### Supported hardware

HIDCast supports two dongles. On both, the light shows what the dongle is doing (see the
[guide](docs/GUIDE.md#dongle-light-and-button)), and the button puts it in update mode.

**[GeeekPi nRF52840 MDK USB Dongle](https://www.amazon.co.uk/dp/B07TSJHTSY)** (makerdiary design, UF2 bootloader). Sets up and
runs from macOS and Windows: the one tested from every kind of computer.

A new one shows up as a `UF2BOOT` drive when you hold its button while plugging it in. Once
HIDCast is on it, the button restarts it instead, and two presses put it in update mode.

**[Holyiot-24031 nRF52840 USB dongle](https://www.aliexpress.com/item/1005011752723619.html)** (a clone of Nordic's nRF52840 Dongle,
PCA10059, with Nordic's bootloader). Set up from macOS so far; not yet tried from Windows or
Linux. Its radio is the closest to the right frequency of the boards tested.

Press its button once and its light breathes red: that is update mode, and HIDCast offers to
set it up. It stays in update mode until it is written, or unplugged and plugged in again, so
don't press the button on one that is in use. Setting it up replaces the Nordic test firmware
it comes with.

One other board has firmware in the source tree but is not supported, and the app does not set
it up:

| Board | Why not |
|---|---|
| [Annadue nRF52840 Development Board](https://www.amazon.co.uk/dp/B0DGWWZGPD) (nice!nano v2 pinout) | Works from macOS and the iPhone app, but **a Windows laptop (Intel Bluetooth) can't find it at all.** `hidcast clock-check` shows why: its 32 MHz crystal runs about 100 ppm fast, which puts its radio about 250 kHz off frequency, outside Bluetooth's ±150 kHz limit. Apple's radios tolerate that; Intel's doesn't. No firmware can correct it on this chip. |

## Install

Download the latest release from the
[Releases page](https://github.com/ignito-dev/hidcast/releases).

- **Windows:** run `HIDCast-…-windows-x64-setup.exe` (no admin rights needed), or use the
  portable `HIDCast-…-windows-x64.exe` as is.
- **macOS:** open `HIDCast-…-macos-arm64.dmg` (Apple silicon) or `…-macos-x86_64.dmg` (Intel)
  and drag HIDCast to Applications. Or, from the first release on:
  `brew install --cask ignito-dev/tap/hidcast`.
- **Linux:** unpack `HIDCast-…-linux-x64.tar.gz` and follow `INSTALL.txt` inside.

On first run, macOS asks for **Input Monitoring**, **Accessibility** and **Bluetooth**; HIDCast
shows the steps and opens the right Settings pages. On Linux, join the `input` group and install
the udev rule (see the [guide](docs/GUIDE.md#permissions)).

## Build from source

```sh
rustup target add thumbv7em-none-eabihf && rustup component add llvm-tools
FLAVOR=release ./firmware/build.sh all      # release firmware for every supported board
HIDCAST_FIRMWARE_DIR=firmware/dist/release cargo run -p hidcast-app --release
```

On Windows, see [Windows: update, build and run](docs/WINDOWS.md) for the PowerShell version
and the one-time setup.

The app bundles the firmware it finds when it is built, and writes that to the dongles it sets
up, so the firmware comes first. `FLAVOR=release` matters: without it the firmware is a
development build, which lets the computer it is plugged into restart it into its bootloader and
read its key there. Development builds are for a dongle on your own desk.

See the [guide](docs/GUIDE.md) for platform notes, permissions, the command-line tool and
troubleshooting.

## Security

When HIDCast sets up a dongle it creates a random key that only your laptop and that dongle know.
Every keystroke is encrypted and authenticated with it. Anyone with physical access to a dongle
can read its key, so treat dongles like keys. The [guide](docs/GUIDE.md#security-in-short) has
the details.

## Licence

GNU General Public License v3.0 ([LICENSE](LICENSE)). The firmware includes Nordic Semiconductor's
Bluetooth controller libraries under their own licence ([firmware/LICENSE-NORDIC](firmware/LICENSE-NORDIC)),
linked under a GPLv3 section 7 exception ([firmware/LICENSE-EXCEPTION](firmware/LICENSE-EXCEPTION)).
