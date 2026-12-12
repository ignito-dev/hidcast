# HIDCast receiver firmware

Build: `./build.sh mdkdongle` (extra features after the board, e.g. `usb-log`), or `./build.sh all` for every supported board (`mdkdongle` and `pca10059`). `./build.sh nicenano` still builds the board that is not supported.

Flavors: without `FLAVOR`, the script makes a development build in `dist/`: it enters the bootloader on a USB request and after a panic, and has the test-typing and fingerprint requests. The computer such a dongle is plugged into can restart it and read its key from the bootloader, so it is for the bench only. `FLAVOR=release ./build.sh all` makes the images to deploy, in `dist/release/`; that is the folder the app's release builds bundle (`HIDCAST_FIRMWARE_DIR`).

Low-frequency clock (`src/clock.rs`): at boot the firmware tries the 32.768 kHz crystal, checks it ticks at about the right rate, then times it against the 32 MHz crystal for 0.25 s. It uses the crystal if it is within ±100 ppm, and otherwise the calibrated internal RC oscillator (some boards fit a crystal that is well off). `hidcast info` shows which and the measured error (`clock:`). `lfxo` forces the crystal (no checks), and `lfrc` forces the RC oscillator, to compare the two.

Target OS detection (`src/usb/os.rs`, classifier in `hidcast_proto::os_detect`): every SETUP packet is fingerprinted. To collect signatures for tuning, build with `usb-log` (each settled fingerprint is logged on the CDC port) or read it from dev firmware with the vendor IN request `GET_OS_FINGERPRINT` (0x11, interface 3, postcard `OsFingerprint`).

Clock check (`src/clockcheck.rs`): dev firmware runs a 1 MHz counter from the 32 MHz crystal and a 32.768 kHz counter from the low-frequency clock, and serves both on the vendor IN request `GET_CLOCK_SAMPLE` (0x12). `hidcast clock-check` reads them for 30 s and reports each clock's error against the computer's clock, and the two against each other. The radio's carrier has the 32 MHz crystal's error, and Bluetooth LE allows ±150 kHz (about ±61 ppm); the low-frequency clock should be within what the firmware declares (±50 ppm on the crystal, ±500 ppm on the RC oscillator).

Licensing: GPL-3.0-only with a GPLv3 section 7 linking exception ([LICENSE-EXCEPTION](LICENSE-EXCEPTION)) for Nordic's SoftDevice Controller and MPSL static libraries (linked via `nrf-sdc`/`nrf-mpsl` under `LicenseRef-Nordic-5-Clause`; see [LICENSE-NORDIC](LICENSE-NORDIC)).
