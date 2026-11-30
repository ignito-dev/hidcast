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
- Swaps ⌘ and Ctrl when a Mac controls a PC
- An emergency release that always works: hold both Shift keys for 3 seconds

## What you need

- A Mac, Windows or Linux computer with Bluetooth
- An nRF52840 USB dongle (see below), about £5–£20.

Plug a new dongle into your laptop and HIDCast offers to set it up.

### Tested hardware

| Board | Result |
|---|---|
| [Annadue nRF52840 Development Board](https://www.amazon.co.uk/dp/B0DGWWZGPD) (nice!nano v2 pinout, UF2 bootloader) | Works when controlling from macOS and from the iPhone app. **A Windows laptop (Intel Bluetooth) can't find it at all.** `hidcast clock-check` shows why: the board's 32 MHz crystal runs about 100 ppm fast, which puts its radio about 250 kHz off frequency, outside Bluetooth's ±150 kHz limit. Apple's radios tolerate that; Intel's doesn't. No firmware can correct it on this chip, and the RC oscillator and 32.768 kHz crystal options made no difference. Avoid this board if a Windows computer will be the controller. |
| [GeeekPi nRF52840 MDK USB Dongle](https://www.amazon.co.uk/dp/B07TSJHTSY) (makerdiary design, UF2 bootloader) | Sets up and runs. **The Windows laptop that couldn't see the other board finds this one.** Its radio is about 113 kHz off frequency, inside Bluetooth's ±150 kHz limit. Its 32.768 kHz crystal runs about 120 ppm fast, so the firmware uses the internal RC oscillator for timing instead. Controlling from Windows is next to test. It shipped with Nordic's "nRF52 Connectivity" firmware: hold the button while plugging it in to reach the `UF2BOOT` drive. |

Nordic's own nRF52840 Dongle (PCA10059) support is written but untested.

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

MIT or Apache‑2.0, at your option. The firmware includes Nordic Semiconductor's Bluetooth
controller libraries under their own licence; see [firmware/LICENSE-NORDIC](firmware/LICENSE-NORDIC).
