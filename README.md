<p align="center"><img src="assets/icon/png/hidcast-128.png" width="96" alt="HIDCast logo"></p>

<h1 align="center">HIDCast</h1>

<p align="center">Control another computer with your laptop's keyboard and mouse through a small USB dongle.<br>A KVM without the V.</p>

<p align="center">
  <img src="docs/images/released.png" width="380" alt="HIDCast window, ready to take control">
  &nbsp;
  <img src="docs/images/controlling.png" width="380" alt="HIDCast window while controlling the other computer">
</p>

## What it does

- **Zero target software:** plugs in as a standard USB boot-protocol keyboard and mouse (works in BIOS/UEFI).
- **Encrypted BLE link:** random 256-bit key per dongle; every keystroke is encrypted and authenticated.
- **Built-in tools:** soft keys (`Ctrl+Alt+Del`, `Win+L`, Force Quit), macros, clipboard/file typing, and automatic target OS detection.
- **iPhone/iPad companion:** pair by scanning a QR code from the desktop app ([ios/README.md](ios/README.md)).

## Supported dongles

| Dongle | Enter update mode | Tested hosts |
|---|---|---|
| [GeeekPi / makerdiary nRF52840 MDK USB Dongle](https://www.amazon.co.uk/dp/B07TSJHTSY) (`mdkdongle`, UF2) | New: hold button while plugging in. Installed: press button twice. | macOS, Windows |
| [Holyiot-24031 nRF52840 USB Dongle](https://www.aliexpress.com/item/1005011752723619.html) (`pca10059`, Nordic DFU) | Press button once (light breathes red). | macOS, Windows |

Both supported dongles are tested on macOS and Windows; Linux host support is **experimental** (builds and passes tests, not yet tested on hardware). See [docs/GUIDE.md](docs/GUIDE.md#supported-dongles) for LED states and why `nice!nano` clones are unsupported.

## Quick start

1. **Install and open HIDCast.** Download the [latest release](https://github.com/ignito-dev/hidcast/releases/latest) for Windows, macOS or Linux. On macOS, you can also install the app and CLI with Homebrew on Apple silicon or Intel.

   ```sh
   brew install --cask ignito-dev/tap/hidcast
   ```

   <details>
   <summary>Build from source instead</summary>

   See the [Windows PowerShell instructions](docs/WINDOWS.md) or [Linux dependencies](docs/GUIDE.md#quick-start-from-source). On macOS or Linux, build release firmware and launch HIDCast with these commands.

   ```sh
   rustup target add thumbv7em-none-eabihf && rustup component add llvm-tools
   FLAVOR=release ./firmware/build.sh all
   HIDCAST_FIRMWARE_DIR=firmware/dist/release cargo run -p hidcast-app --release
   ```

   > Always use `FLAVOR=release` for dongles plugged into other computers — development builds accept unauthenticated USB bootloader requests.

   </details>

2. **Grant permissions** (first run):
   - **macOS:** allow **Input Monitoring**, **Accessibility**, and **Bluetooth** when prompted.
   - **Linux (experimental):** join the `input` group and install `packaging/linux/70-hidcast.rules` ([details](docs/GUIDE.md#permissions)).
   - **Windows:** none required.

3. **Set up your dongle:** put it in update mode (table above), plug it into your laptop, and follow the setup prompt in HIDCast.

4. **Control the target:** move the dongle to the target computer, then:
   - **Take control:** click **Take control** or double-tap **Right Alt** (`Right ⌥`).
   - **Command keys (while controlling):** double-tap **Right Alt**, then **Esc** (return control), **Del** (`Ctrl+Alt+Del`), **L** (lock), or **1–9** (macros).
   - **Emergency return:** hold **both Shift keys** for 0.5 s.

## Security

Each dongle is provisioned with a unique 256-bit key stored on your host. Anyone with physical access to a dongle in update mode can read its key — treat dongles like physical keys and use **Forget** / **Replace key** if one is lost. See [SECURITY.md](SECURITY.md) and [docs/GUIDE.md](docs/GUIDE.md#security-in-short).

## Documentation

- [Guide](docs/GUIDE.md) — CLI, macros, LED codes, permissions, troubleshooting, release builds
- [Windows build guide](docs/WINDOWS.md) — PowerShell setup and build steps
- [iOS app](ios/README.md) — XcodeGen build and QR pairing
- [Firmware](firmware/README.md) — board profiles, clock check, USB logging

## Licence

GNU General Public License v3.0 ([LICENSE](LICENSE)). The firmware links Nordic Semiconductor's Bluetooth controller libraries ([firmware/LICENSE-NORDIC](firmware/LICENSE-NORDIC)) under a GPLv3 section 7 exception ([firmware/LICENSE-EXCEPTION](firmware/LICENSE-EXCEPTION)).
