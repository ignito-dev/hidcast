#!/usr/bin/env bash
# Build HIDCast.app, a .zip and a drag-to-Applications .dmg (macOS).
#
#   packaging/macos/build-app.sh                 # ad-hoc signed (dev)
#   SIGN_IDENTITY="HIDCast Dev" packaging/macos/build-app.sh
#   SIGN_IDENTITY="Developer ID Application: …" NOTARY_PROFILE=hidcast-notary \
#     packaging/macos/build-app.sh      # signed, notarized, stapled .app/.zip/.dmg
#
# Options (environment):
#   SKIP_FIRMWARE=1   use the release firmware already in firmware/dist/release
#                     (CI builds it once on Linux) instead of building it here.
#                     Either way the app build fails unless that directory
#                     holds current release firmware for every supported board.
#   OUT_NAME=…        base name of the .zip/.dmg (default HIDCast)
#   TARGET=…          Rust target triple, e.g. x86_64-apple-darwin for an
#                     Intel build on Apple silicon (default: this Mac's)
#   NOTARY_KEYCHAIN=… keychain holding NOTARY_PROFILE (default: the search list)
#   NOTARY_KEY=… NOTARY_KEY_ID=… NOTARY_ISSUER=…
#                     notarize with an App Store Connect API key (.p8 file)
#                     instead of NOTARY_PROFILE (CI)
#
# Why sign with a stable identity: macOS ties the Input Monitoring /
# Accessibility / Bluetooth grants to the code signature. Ad-hoc signatures
# change every build, so the grants are lost after each rebuild. For
# development create a self-signed "Code Signing" certificate named e.g.
# "HIDCast Dev" in Keychain Access (Certificate Assistant → Create a
# Certificate…) and pass it as SIGN_IDENTITY. For distribution use a Developer
# ID certificate, then notarize (NOTARY_PROFILE, created once with
# `xcrun notarytool store-credentials hidcast-notary --apple-id … --team-id …`
# or `--key … --key-id … --issuer …`).
set -euo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$root"

if [[ "${SKIP_FIRMWARE:-}" != 1 ]]; then
  # Every supported board (the list in firmware/build.sh).
  FLAVOR=release ./firmware/build.sh all >/dev/null
fi
target_args=()
bin="target/release/hidcast"
if [[ -n "${TARGET:-}" ]]; then
  target_args=(--target "$TARGET")
  bin="target/$TARGET/release/hidcast"
fi
# HIDCAST_REQUIRE_RELEASE_FIRMWARE: the build fails unless it bundles release
# firmware of the current version for every supported board (crates/hidcast-app/build.rs),
# so a missing, stale or dev image can't end up in the .app.
HIDCAST_FIRMWARE_DIR="${HIDCAST_FIRMWARE_DIR:-$root/firmware/dist/release}" \
  HIDCAST_REQUIRE_RELEASE_FIRMWARE=1 \
  cargo build --release --locked -p hidcast-app --features embed-firmware "${target_args[@]+"${target_args[@]}"}"

version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
name="${OUT_NAME:-HIDCast}"
app="dist/HIDCast.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$bin" "$app/Contents/MacOS/hidcast"
cp assets/icon/HIDCast.icns "$app/Contents/Resources/HIDCast.icns"
cp LICENSE firmware/LICENSE-EXCEPTION firmware/LICENSE-NORDIC "$app/Contents/Resources/"
sed "s/__VERSION__/${version:-0.1.0}/g" packaging/macos/Info.plist > "$app/Contents/Info.plist"

identity="${SIGN_IDENTITY:--}"
# Notarization needs a secure timestamp; ad-hoc signing can't get one.
ts="--timestamp"; [[ "$identity" == "-" ]] && ts="--timestamp=none"
codesign --force --options runtime "$ts" \
  --entitlements packaging/macos/entitlements.plist \
  --sign "$identity" "$app"
codesign --verify --deep --strict "$app"

notarize() {
  if [[ -n "${NOTARY_KEY:-}" ]]; then
    xcrun notarytool submit "$1" --key "$NOTARY_KEY" --key-id "$NOTARY_KEY_ID" \
      --issuer "$NOTARY_ISSUER" --wait
  else
    xcrun notarytool submit "$1" --keychain-profile "$NOTARY_PROFILE" \
      ${NOTARY_KEYCHAIN:+--keychain "$NOTARY_KEYCHAIN"} --wait
  fi
}
notarizing=""
[[ "$identity" != "-" && -n "${NOTARY_KEY:-}${NOTARY_PROFILE:-}" ]] && notarizing=1
if [[ -n "$notarizing" ]]; then
  echo "notarizing the app (this takes a few minutes)…"
  ( cd dist && rm -f notarize.zip && ditto -c -k --keepParent HIDCast.app notarize.zip )
  notarize dist/notarize.zip
  rm -f dist/notarize.zip
  xcrun stapler staple "$app"
fi
( cd dist && rm -f "$name.zip" && ditto -c -k --keepParent HIDCast.app "$name.zip" )

# A drag-to-Applications disk image.
stage="$(mktemp -d)"
cp -R "$app" "$stage/"
ln -s /Applications "$stage/Applications"
rm -f "dist/$name.dmg"
hdiutil create -volname HIDCast -srcfolder "$stage" -ov -format UDZO "dist/$name.dmg" >/dev/null
rm -rf "$stage"
if [[ "$identity" != "-" ]]; then
  codesign --force --timestamp --sign "$identity" "dist/$name.dmg"
  if [[ -n "$notarizing" ]]; then
    notarize "dist/$name.dmg"
    xcrun stapler staple "dist/$name.dmg"
  fi
fi
echo "built $root/$app, dist/$name.zip, dist/$name.dmg (signed with: $identity${notarizing:+, notarized})"
