#!/usr/bin/env bash
# Build the receiver firmware and produce a raw .bin per board.
#
#   ./build.sh                 # mdkdongle
#   ./build.sh nicenano        # any directory in boards/
#   ./build.sh mdkdongle usb-log   # extra features after the board name
#   FLAVOR=release ./build.sh mdkdongle  # release: no test-mode, no
#                                        # bootloader-anytime, panic -> reset
#   FLAVOR=release ./build.sh all        # every supported board (below)
#
# Output, in dist/ for a dev build and in dist/release/ for a release build:
# hidcast-<board>.bin (raw image, starts at the board's app base address
# printed below), the ELF, hidcast-<board>.flavor ("dev" or "release", read
# by `hidcast flash` to warn about dev images) and hidcast-<board>.version
# (from Cargo.toml, embedded by the app). The host flasher wraps the .bin into
# UF2 / DFU packages and appends the key page.
#
# Only release builds are for receivers that get plugged into another
# computer; see the flavors below.
set -euo pipefail
cd "$(dirname "$0")"

# The boards HIDCast supports: what "all" builds, so what packaging and the
# release workflow bundle. Keep in step with hidcast_proto::board::SUPPORTED:
# the app's build checks what it bundles against that list, so a board
# missing here doesn't go unnoticed. The other directories in boards/ still
# build by name.
supported=(mdkdongle pca10059)

board="${1:-mdkdongle}"
shift || true
extra=("$@")

if [[ "${board}" == "all" ]]; then
  for b in "${supported[@]}"; do
    bash "./$(basename "$0")" "${b}" "${extra[@]+"${extra[@]}"}"
  done
  exit 0
fi
[[ -d "boards/${board}" ]] || {
  echo "unknown board '${board}'; boards: $(cd boards && echo *) (or 'all')" >&2
  exit 2
}

flavor="${FLAVOR:-dev}"
case "${flavor}" in
  # Dev: TEST_TYPE request, panic reboots into the board's bootloader, and the USB
  # ENTER_BOOTLOADER request works (so the target PC could reach the key page:
  # never deploy a dev build).
  dev) features="board-${board},test-mode,panic-bootloader,bootloader-anytime" ;;
  # Release: none of the above. The bootloader is reachable only over an
  # authenticated BLE session (`hidcast flash --update` does that) or via the
  # reset button (two presses on UF2 boards, one on PCA10059).
  release) features="board-${board}" ;;
  *) echo "FLAVOR must be dev or release" >&2; exit 2 ;;
esac
for f in "${extra[@]+"${extra[@]}"}"; do features="${features},${f}"; done

cargo build --release --no-default-features --features "${features}"

target_dir="$(cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"
elf="${target_dir}/thumbv7em-none-eabihf/release/hidcast-fw"

# objcopy: llvm-tools (rustup component add llvm-tools), else GNU arm-none-eabi.
sysroot="$(rustc --print sysroot)"
host="$(rustc -vV | sed -n 's/^host: //p')"
objcopy="${sysroot}/lib/rustlib/${host}/bin/llvm-objcopy"
if [[ ! -x "${objcopy}" ]]; then
  objcopy="$(command -v rust-objcopy || command -v arm-none-eabi-objcopy || true)"
fi
[[ -n "${objcopy}" ]] || { echo "no objcopy found: rustup component add llvm-tools" >&2; exit 1; }

outdir="dist"
[[ "${flavor}" == "release" ]] && outdir="dist/release"
mkdir -p "${outdir}"
bin="${outdir}/hidcast-${board}.bin"
"${objcopy}" -O binary "${elf}" "${bin}"
cp "${elf}" "${outdir}/hidcast-${board}.elf"
printf '%s\n' "${flavor}" > "${outdir}/hidcast-${board}.flavor"
# Firmware version (Cargo.toml), embedded by the host app next to the image.
version="$(sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -n1)"
printf '%s\n' "${version}" > "${outdir}/hidcast-${board}.version"

base="$("${objcopy%objcopy}readobj" --sections "${elf}" 2>/dev/null \
  | awk '/Name: .vector_table/{f=1} f&&/Address:/{print $2; exit}')" || true
[[ -n "${base}" ]] || base="(see memory.x)"
size="$(wc -c < "${bin}" | tr -d ' ')"

echo
echo "board:   ${board} (${flavor})"
echo "ELF:     ${elf} (copied to $(pwd)/${outdir}/hidcast-${board}.elf)"
echo "BIN:     $(pwd)/${bin} (${size} bytes)"
echo "base:    ${base}   (flash the .bin at this address)"
