# Windows: update, build and run from source

The steps for testing the latest `main` on a Windows computer. Commands are for **PowerShell**,
run from the root of your HIDCast clone.

The firmware isn't in git (`firmware/dist/` is ignored), so `git pull` brings new source but not
new firmware. The app bundles whatever firmware it finds when it is built. Skip the firmware
step and the app ships old firmware, and the window says the dongle's firmware is out of date.
So build both, every time.

## Every time

```powershell
git switch main
git pull --ff-only
& "C:\Program Files\Git\bin\bash.exe" -c "FLAVOR=release ./firmware/build.sh all"
$env:HIDCAST_FIRMWARE_DIR = "firmware/dist/release"
cargo run -p hidcast-app --release
```

That's it. The firmware step builds release firmware for every supported board (the MDK dongle
and the Holyiot-24031 / PCA10059) into `firmware\dist\release`. After the first time it only
rebuilds what changed. The app build then bundles that firmware and opens the window.

To check the firmware is current, compare these two. They should show the same version:

```powershell
Get-Content firmware\dist\release\hidcast-pca10059.version
Select-String '^version' firmware\Cargo.toml
```

The app build also prints a warning when a board's firmware is missing or isn't that version.

## Once per computer

1. **Git for Windows** (it brings Git Bash, which runs `firmware/build.sh`).
2. **Rust** through [rustup](https://rustup.rs), with the MSVC toolchain. Its installer offers
   the Visual Studio Build Tools ("Desktop development with C++"); accept them.
3. The firmware's target and tools:

   ```powershell
   rustup target add thumbv7em-none-eabihf
   rustup component add llvm-tools
   ```

4. **LLVM**, for libclang (the firmware's Nordic radio library is bound at build time), and tell
   the build where it is, for good:

   ```powershell
   winget install LLVM.LLVM
   [Environment]::SetEnvironmentVariable("LIBCLANG_PATH", "C:\Program Files\LLVM\bin", "User")
   ```

   Open a new PowerShell window afterwards so it sees the variable.

5. The git hooks that stop commits on `main`:

   ```powershell
   git config core.hooksPath .githooks
   ```

## If something goes wrong

- **`$'\r': command not found` or `set: pipefail: invalid option`** from `build.sh`: the script
  was checked out with Windows line endings. The repository now keeps shell scripts LF; refresh
  the checked-out copies once:

  ```powershell
  Remove-Item firmware\build.sh, .githooks\*
  git checkout -- firmware/build.sh .githooks
  ```

- **The build runs in WSL, or says `cargo: command not found`:** a plain `bash` in PowerShell can
  be WSL's. Use the full path to Git Bash, as above.
- **`Unable to find libclang`:** LLVM isn't installed, or isn't where `LIBCLANG_PATH` says. Check
  that `C:\Program Files\LLVM\bin\libclang.dll` exists and that the variable points at its
  folder.
- **The window still says the firmware is out of date:** the app was built before the firmware,
  or without `HIDCAST_FIRMWARE_DIR`. Run the last two commands of "Every time" again in the same
  PowerShell window.
- **The command line (`hidcast flash`) writes an old development build:** it prefers
  `firmware\dist\hidcast-<board>.bin` over the bundled firmware whenever that file exists, and
  prints a warning box. Delete the old files in `firmware\dist` (not the `release` folder).

## Development firmware

Leave out `FLAVOR=release` and `build.sh` makes a development build in `firmware\dist` instead.
That build lets the computer it's plugged into restart it into its bootloader and read its key,
so it's only for a dongle on your own desk. The [guide](GUIDE.md#working-on-the-firmware) has
more.
