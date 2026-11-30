# HIDCast receiver firmware

Build: `./build.sh nicenano`, `./build.sh pca10059` or `./build.sh mdkdongle` (extra features after the board, e.g. `usb-log`).

Low-frequency clock (`src/clock.rs`): at boot the firmware tries the 32.768 kHz crystal and checks it ticks at the right rate. It uses the crystal if so, and otherwise the calibrated internal RC oscillator. `hidcast info` shows which (`clock:`). `lfxo` forces the crystal (no probe; the MDK dongle build does this), and `lfrc` forces the RC oscillator, to compare the two.

Target OS detection (`src/usb/os.rs`, classifier in `hidcast_proto::os_detect`): every SETUP packet is fingerprinted. To collect signatures for tuning, build with `usb-log` (each settled fingerprint is logged on the CDC port) or read it from dev firmware with the vendor IN request `GET_OS_FINGERPRINT` (0x11, interface 3, postcard `OsFingerprint`).

Radio crystal check (`src/clockcheck.rs`): dev firmware runs a 1 MHz counter from the 32 MHz crystal and serves it on the vendor IN request `GET_CLOCK_SAMPLE` (0x12). `hidcast clock-check` reads it for 30 s and reports the crystal's error against the computer's clock; the radio's carrier has the same error, and Bluetooth LE allows ±150 kHz (about ±61 ppm).

Licensing: this firmware statically links Nordic's SoftDevice Controller and MPSL libraries (via `nrf-sdc`/`nrf-mpsl`), which are under the LicenseRef-Nordic-5-Clause licence; see [LICENSE-NORDIC](LICENSE-NORDIC).
