#!/usr/bin/env bash
# Development: build HIDCast as a real macOS app bundle, sign it with a stable
# identity, and launch it. macOS ties Input Monitoring / Accessibility /
# Bluetooth grants to the bundle + signature, so they survive rebuilds
# (unlike `cargo run`, where the grants belong to your terminal).
#
#   scripts/run-app.sh            # debug build, bundles dev firmware for
#                                 # every supported board
#   RELEASE=1 scripts/run-app.sh  # release build, bundles release firmware
#                                 # for every supported board
#
# Signing identity, first match wins:
#   $HIDCAST_SIGN_IDENTITY
#   .signing/identity (one line, untracked; e.g. the SHA-1 from
#     `security find-identity -v -p codesigning`)
#   the first "Apple Development" identity in your keychain
#   ad-hoc ("-"), so the grants reset every build
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

profile=debug; flags=()
firmware=(./firmware/build.sh all)
if [[ "${RELEASE:-}" == 1 ]]; then
  profile=release; flags=(--release)
  # Dev firmware is for the debug loop only (see firmware/build.sh): a
  # release build of the app gets release firmware.
  firmware=(env FLAVOR=release ./firmware/build.sh all)
  export HIDCAST_FIRMWARE_DIR="$root/firmware/dist/release"
fi

"${firmware[@]}" >/dev/null 2>&1 || echo "note: firmware build failed; the app keeps any firmware it finds already built"
cargo build -q "${flags[@]+"${flags[@]}"}" -p hidcast-app

identity="${HIDCAST_SIGN_IDENTITY:-}"
[[ -z "$identity" && -f .signing/identity ]] && identity="$(head -1 .signing/identity | tr -d '[:space:]')"
if [[ -z "$identity" ]]; then
  identity="$(security find-identity -v -p codesigning 2>/dev/null | awk '/Apple Development/ {print $2; exit}')"
fi
identity="${identity:--}"

app="target/$profile/HIDCast.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "target/$profile/hidcast" "$app/Contents/MacOS/hidcast"
cp assets/icon/HIDCast.icns "$app/Contents/Resources/HIDCast.icns"
version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
sed "s/__VERSION__/${version:-0.1.0}/g" packaging/macos/Info.plist > "$app/Contents/Info.plist"

codesign --force --sign "$identity" --entitlements packaging/macos/entitlements.plist "$app" 2>&1 | grep -v "replacing existing signature" || true
if [[ "$identity" == "-" ]]; then
  echo "signed ad-hoc: permissions will be asked again after each rebuild"
else
  echo "signed with a stable identity"
fi

# Quit a running copy so the new build is the one that opens.
pkill -f "$app/Contents/MacOS/hidcast" 2>/dev/null || true
open "$app"
