# HIDCast receiver firmware

Build: `./build.sh nicenano` or `./build.sh pca10059` (extra features after the board, e.g. `usb-log`, `lfxo`).

Licensing: this firmware statically links Nordic's SoftDevice Controller and MPSL libraries (via `nrf-sdc`/`nrf-mpsl`), which are under the LicenseRef-Nordic-5-Clause licence; see [LICENSE-NORDIC](LICENSE-NORDIC).
