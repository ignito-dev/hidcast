#!/usr/bin/env bash
# Build HIDCast.app (macOS).
#
#   packaging/macos/build-app.sh                 # ad-hoc signed (dev)
#   SIGN_IDENTITY="HIDCast Dev" packaging/macos/build-app.sh
#   SIGN_IDENTITY="Developer ID Application: …" NOTARY_PROFILE=hidcast-notary \
#     packaging/macos/build-app.sh      # signed, notarized, stapled .app/.zip/.dmg
#
# Why sign with a stable identity: macOS ties the Input Monitoring /
# Accessibility / Bluetooth grants to the code signature. Ad-hoc signatures
# change every build, so the grants are lost after each rebuild. For
# development create a self-signed "Code Signing" certificate named e.g.
# "HIDCast Dev" in Keychain Access (Certificate Assistant → Create a
# Certificate…) and pass it as SIGN_IDENTITY. For distribution use a Developer
# ID certificate, then notarize:
#   xcrun notarytool submit dist/HIDCast.zip --keychain-profile <profile> --wait
#   xcrun stapler staple dist/HIDCast.app
set -euo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$root"

FLAVOR=release ./firmware/build.sh nicenano >/dev/null
FLAVOR=release ./firmware/build.sh pca10059 >/dev/null
HIDCAST_FIRMWARE_DIR="$root/firmware/dist/release" \
  cargo build --release -p hidcast-app --features embed-firmware

version="$(cargo metadata --format-version 1 --no-deps | sed -n 's/.*"name":"hidcast-app","version":"\([^"]*\)".*/\1/p')"
app="dist/HIDCast.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp target/release/hidcast "$app/Contents/MacOS/hidcast"
cp assets/icon/HIDCast.icns "$app/Contents/Resources/HIDCast.icns"
sed "s/__VERSION__/${version:-0.1.0}/g" packaging/macos/Info.plist > "$app/Contents/Info.plist"

identity="${SIGN_IDENTITY:--}"
# Notarization needs a secure timestamp; ad-hoc signing can't get one.
ts="--timestamp"; [[ "$identity" == "-" ]] && ts="--timestamp=none"
codesign --force --options runtime "$ts" \
  --entitlements packaging/macos/entitlements.plist \
  --sign "$identity" "$app"
codesign --verify --deep --strict "$app"
( cd dist && rm -f HIDCast.zip && ditto -c -k --keepParent HIDCast.app HIDCast.zip )

# Notarize when a Developer ID identity and a notarytool keychain profile are
# set: NOTARY_PROFILE=hidcast-notary (created once with
# `xcrun notarytool store-credentials hidcast-notary --apple-id … --team-id …`).
if [[ -n "${NOTARY_PROFILE:-}" && "$identity" != "-" ]]; then
  echo "notarizing (this takes a few minutes)…"
  xcrun notarytool submit dist/HIDCast.zip --keychain-profile "$NOTARY_PROFILE" --wait
  xcrun stapler staple "$app"
  ( cd dist && rm -f HIDCast.zip && ditto -c -k --keepParent HIDCast.app HIDCast.zip )
  # A drag-to-Applications disk image.
  rm -f dist/HIDCast.dmg
  hdiutil create -volname HIDCast -srcfolder "$app" -ov -format UDZO dist/HIDCast.dmg >/dev/null
  codesign --force --sign "$identity" dist/HIDCast.dmg
  xcrun notarytool submit dist/HIDCast.dmg --keychain-profile "$NOTARY_PROFILE" --wait
  xcrun stapler staple dist/HIDCast.dmg
  echo "notarized: dist/HIDCast.app, dist/HIDCast.zip, dist/HIDCast.dmg"
fi
echo "built $root/$app (signed with: $identity)"
