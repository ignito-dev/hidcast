# HIDCast for iOS

SwiftUI app for iPhone and iPad. The plan, milestones and progress are in
[IOS_PLAN.md](../IOS_PLAN.md). Today: add a receiver by scanning the QR code the desktop app shows
(milestone 3), then control its target computer with a trackpad, the phone's keyboard and the
keys a phone can't type (milestone 2). The app opens on the control screen of the receiver used
last and connects; the menu in that screen's title changes receiver or adds one. The link tests
of milestone 1 are under **More → Diagnostics**.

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
runs the unit tests and three UI walkthroughs. The simulator has no Bluetooth, so connecting needs a
real device.

To look at the control screen without a receiver, debug builds take a canned link at launch:
`HIDCAST_DEMO` = `active`, `mac`, `asleep`, `held`, `notice` or `searching`, and `HIDCAST_OPEN` =
`keyboard` (the keyboard up) or `diagnostics` (that screen, for the receiver in use).
`HIDCAST_TOUCH` = `x,y` (fractions of the trackpad) shows a finger on the trackpad, which a
simulator screenshot can't hold down. In the simulator:

```
SIMCTL_CHILD_HIDCAST_DEMO=active \
SIMCTL_CHILD_HIDCAST_ADD_RECEIVER="<id>:<key>" xcrun simctl launch booted dev.ignito.hidcast
xcrun simctl io booted screenshot control.png
```

Build for the simulator with signing on (the default): an unsigned build can't use the Keychain,
so no receiver is saved.

## Adding a receiver

On the computer that set the receiver up, HIDCast's **Pair a phone…** (in the view of a receiver
plugged into it, and in Settings; or `hidcast receivers share NAME`) shows a QR code. While it
is shown, that computer keeps off the receiver, so the phone can connect at once. In the app, **Add a receiver** opens the camera
on it, and the phone asks for a name. The QR code is the receiver's key: anyone who scans or
photographs it can control that computer. The camera is only used on that screen.

Without the window or a terminal to hand, **Type an ID and key instead** takes both from the
desktop app's key file (`keys.json`: the ID is an entry's name, the key its value); **Paste ID
and key** takes them copied together as `ID:key`.

The simulator has no camera: a debug build takes a scanned QR text at launch as `HIDCAST_SCAN`,
and `HIDCAST_OPEN=add` opens Add a receiver.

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
| `HIDCast/AddReceiverView.swift` | adding a receiver: scan the QR code and name it; or ID and key by hand |
| `HIDCast/Errors.swift` | the core's errors as sentences |
| `HIDCast/RootView.swift` | the first screen: the control screen of the receiver used last, or how to add one |
| `HIDCast/ControlView.swift` | the remote: the receiver menu, status, trackpad, soft keys; the colours (`Theme`) |
| `HIDCast/KeyboardView.swift` | the phone's keyboard as the target's, the key bar, and how a key looks (`KeycapStyle`) |
| `HIDCast/TestView.swift` | diagnostics: link tests and measurements |
| `HIDCastCore/` | the Rust core as a local Swift package (generated parts not committed) |
