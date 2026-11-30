# HIDCast for iOS

SwiftUI app for iPhone and iPad. The plan, milestones and progress are in
[IOS_PLAN.md](../IOS_PLAN.md). Today it is the milestone 1 test app: add a receiver by its ID and
key, connect, and run link tests against the target computer.

## Build and run (on a Mac with Xcode and XcodeGen)

```
scripts/build-ios-core.sh      # the Rust core → ios/HIDCastCore
cd ios
echo 'DEVELOPMENT_TEAM = <your team ID>' > Config/Local.xcconfig   # once; not committed
xcodegen                       # → HIDCast.xcodeproj (not committed)
open HIDCast.xcodeproj         # pick your iPhone and press Run
```

Rebuild the core after changing `crates/hidcast-core` or `crates/hidcast-ffi`, and run `xcodegen`
again after adding or removing Swift files.

Tests: `xcodebuild test -scheme HIDCast -destination 'platform=iOS Simulator,name=iPhone 17 Pro'`
runs the unit tests and one UI walkthrough. The simulator has no Bluetooth, so connecting needs a
real device.

## Adding a receiver

The ID and key are in the desktop app's key file (`keys.json`: the ID is an entry's name, the key
its value). In the app, Add a receiver → **Paste ID and key** takes them copied together as
`ID:key`. QR pairing (milestone 3) will replace this.

Debug builds can also take a receiver at launch from the Mac, which avoids the clipboard:

```
xcrun devicectl device process launch --device <phone> --terminate-existing \
  -e '{"HIDCAST_ADD_RECEIVER": "<id>:<key>", "HIDCAST_ADD_NAME": "Bench"}' dev.ignito.hidcast
```

Keys are stored in the Keychain on this device only (never synced or restored to another
device); names are in Application Support.

## Layout

| Path | What |
|---|---|
| `project.yml` | XcodeGen project: app, unit tests, UI tests |
| `HIDCast/LinkController.swift` | CoreBluetooth and the timer; drives the Rust `HidcastDriver` |
| `HIDCast/LinkModel.swift` | link state for the screens; release on leaving the foreground |
| `HIDCast/ReceiverStore.swift` | receivers list and Keychain keys |
| `HIDCast/ReceiversView.swift`, `TestView.swift` | the screens |
| `HIDCastCore/` | the Rust core as a local Swift package (generated parts not committed) |
