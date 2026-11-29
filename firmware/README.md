# HIDCast receiver firmware

Build: `./build.sh nicenano` or `./build.sh pca10059` (extra features after the board, e.g. `usb-log`, `lfxo`).

Target OS detection (`src/usb/os.rs`, classifier in `hidcast_proto::os_detect`): every SETUP packet is fingerprinted. To collect signatures for tuning, build with `usb-log` (each settled fingerprint is logged on the CDC port) or read it from dev firmware with the vendor IN request `GET_OS_FINGERPRINT` (0x11, interface 3, postcard `OsFingerprint`).

Licensing: this firmware statically links Nordic's SoftDevice Controller and MPSL libraries (via `nrf-sdc`/`nrf-mpsl`), which are under the LicenseRef-Nordic-5-Clause licence; see [LICENSE-NORDIC](LICENSE-NORDIC).
