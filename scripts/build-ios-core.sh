#!/usr/bin/env bash
# Build the Rust core for iOS and package it for Xcode (run on a Mac).
#
#   scripts/build-ios-core.sh            # release
#   PROFILE=dev scripts/build-ios-core.sh
#
# Produces, in ios/HIDCastCore/ (a local Swift package the app depends on):
#   HidcastFFI.xcframework                  device (arm64) + simulator (arm64) static libs + C header
#   Sources/HIDCastCore/hidcast_ffi.swift   the UniFFI Swift bindings
# Both are generated: never edit them, and they aren't committed.
set -euo pipefail

cd "$(dirname "$0")/.."
PROFILE="${PROFILE:-release}"
DIR="$PROFILE"
[ "$PROFILE" = "dev" ] && DIR=debug
PKG=ios/HIDCastCore
TARGET_DIR="${CARGO_TARGET_DIR:-target}"
GEN="$TARGET_DIR/uniffi-swift"

if [ "$(uname)" != "Darwin" ]; then
    echo "build-ios-core.sh needs macOS and Xcode (on Linux: cargo check -p hidcast-ffi --target aarch64-apple-ios)" >&2
    exit 1
fi

# Add the iOS targets only where they're missing.
sysroot="$(rustc --print sysroot)"
for t in aarch64-apple-ios aarch64-apple-ios-sim; do
    [ -d "$sysroot/lib/rustlib/$t" ] && continue
    if [ -n "${BS_JOB_ID:-}" ]; then
        echo "the build server has no Rust target $t; ask for it, don't install it in a job" >&2
        exit 1
    fi
    rustup target add "$t" >/dev/null
done

for t in aarch64-apple-ios aarch64-apple-ios-sim; do
    cargo build -p hidcast-ffi --lib --locked --profile "$PROFILE" --target "$t"
done

# The interface is read from a host build of the same crate.
cargo build -p hidcast-ffi --lib --locked --profile "$PROFILE"
rm -rf "$GEN"
cargo run -q -p hidcast-ffi --features bindgen --bin uniffi-bindgen --locked -- \
    generate --library "$TARGET_DIR/$DIR/libhidcast_ffi.dylib" --language swift --out-dir "$GEN"

# XCFramework headers: the C header plus a module map named module.modulemap.
HDR="$GEN/headers"
mkdir -p "$HDR"
cp "$GEN/hidcast_ffiFFI.h" "$HDR/"
cp "$GEN/hidcast_ffiFFI.modulemap" "$HDR/module.modulemap"

rm -rf "$PKG/HidcastFFI.xcframework"
xcodebuild -create-xcframework \
    -library "$TARGET_DIR/aarch64-apple-ios/$DIR/libhidcast_ffi.a" -headers "$HDR" \
    -library "$TARGET_DIR/aarch64-apple-ios-sim/$DIR/libhidcast_ffi.a" -headers "$HDR" \
    -output "$PKG/HidcastFFI.xcframework"

cp "$GEN/hidcast_ffi.swift" "$PKG/Sources/HIDCastCore/hidcast_ffi.swift"
echo "Built $PKG (profile $PROFILE)"
