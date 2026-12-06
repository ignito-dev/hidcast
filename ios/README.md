# HIDCast for iOS

SwiftUI app for iPhone and iPad. The plan, milestones and progress are in
[IOS_PLAN.md](../IOS_PLAN.md). Today: add a receiver by its ID and key, then control its target
computer with a trackpad, the phone's keyboard and the keys a phone can't type (milestone 2). The
link tests of milestone 1 are under **More → Diagnostics**.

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

Tests: `xcodebuild test -scheme HIDCast -destination 'platform=iOS Simulator,name=iPhone 17'`
runs the unit tests and two UI walkthroughs. The simulator has no Bluetooth, so connecting needs a
real device.

To look at the control screen without a receiver, debug builds take a canned link at launch:
`HIDCAST_DEMO` = `active`, `mac`, `asleep`, `held`, `notice` or `searching`, and `HIDCAST_OPEN` =
`control`, `keyboard` (control with the keyboard up) or `diagnostics` to open that screen for the
first receiver. In the simulator:

```
SIMCTL_CHILD_HIDCAST_DEMO=active SIMCTL_CHILD_HIDCAST_OPEN=control \
SIMCTL_CHILD_HIDCAST_ADD_RECEIVER="<id>:<key>" xcrun simctl launch booted dev.ignito.hidcast
xcrun simctl io booted screenshot control.png
```

Build for the simulator with signing on (the default): an unsigned build can't use the Keychain,
so no receiver is saved.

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
| `HIDCast/ReceiversView.swift` | the receivers list, adding one |
| `HIDCast/ControlView.swift` | the remote: status, trackpad, soft keys |
| `HIDCast/KeyboardView.swift` | the phone's keyboard as the target's, and the key bar |
| `HIDCast/TestView.swift` | diagnostics: link tests and measurements |
| `HIDCastCore/` | the Rust core as a local Swift package (generated parts not committed) |
