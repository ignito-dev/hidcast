# HIDCast: notes for Claude

## Version numbers (always check before committing)

Two version numbers, kept in step:

- **Apps and host crates:** `version` under `[workspace.package]` in `Cargo.toml` (every crate
  in `crates/` inherits it; release tags are `v<version>`). The phone app has the same number:
  `MARKETING_VERSION` in `ios/project.yml`. A test (`hidcast-ffi`) fails when the two differ.
- **Receiver firmware:** `version` in `firmware/Cargo.toml` (reported over USB, embedded in the
  app next to the bundled image).

The apps are on **0.3.N** (the owner's decision, 6 December 2026, with the work on the phone
app; before that, from the same day, 0.2.N). The firmware counts on its own and is still on
0.2.N. HIDCast is pre-release; the last release tag is `v0.1.0`.

- **Third number (0.3.1, 0.3.2, …):** up by one for any user-visible change, new feature or
  fix, in the desktop app, the phone app or the host crates, and for **any firmware change at
  all** (on the firmware's number).
- **Second number (0.4.0) and 1.0.0:** only when the owner decides.
- Until 6 December 2026 the same builds were numbered 2.N.0: app 2.25.0 is 0.2.25, firmware
  2.8.0 is 0.2.8. A receiver that still runs such firmware reports the old number; the app
  offers it the update, as for any version that differs from the bundled one.

Rules:

- **Every firmware change gets a new firmware version.** The app treats "same version and
  flavor" as "already running this firmware": replacing a key on a UF2 board then writes only
  the key and leaves the old firmware in place. An unchanged version means old firmware survives.
- When a change touches the desktop app, the phone app or the host crates in a user-visible
  way, bump the app version: in `Cargo.toml` and in `ios/project.yml`, always together. Bump
  the firmware's too when both change.
- Bump in the same commit as the change, and say so in the commit message.
- After bumping the firmware version, rebuild it (`./firmware/build.sh <board>`) so
  `firmware/Cargo.lock` and `firmware/dist/*.version` follow. On Forge, copy both back ("Test
  locally" below).

The full release process is in `docs/GUIDE.md` ("Release builds").

## Git workflow (follow it without being asked)

The owner wants every change to go through a branch and a pull request, and does not want to
have to ask for each step. So for any change to this repository, do all of this yourself:

1. **Start from a fresh `main`.** `git switch main && git pull --ff-only`, then
   `git switch -c <short-topic>` (for example `fix-caps-lock`, `saved-receivers-dialog`).
   Never commit on `main`.
2. **One topic per branch.** A second, unrelated change gets its own branch and pull request,
   started from `main` again. Small pull requests are the point: easy to read, easy to undo.
3. **Test** ("Test locally" below; agents on the owner's machine run these on Forge). Fix what
   fails before going on. A change is not ready for a pull request while one of these tests is red.
4. **Commit** with the version bump the rules above ask for, then **push the branch**
   (`git push -u origin HEAD`) and **open a pull request** against `main`. The description says
   what changed, what was tested (the commands and the OS) and what was not.
5. **Merge once CI is green**, unless the owner asked to hold it (for example to test a
   build on hardware first). CI (`.github/workflows/ci.yml`) runs on every pull request on
   GitHub-hosted runners (Linux, macOS, Windows, iOS core and firmware).
   Use a rebase merge, which keeps each commit; squash instead if the branch has fix-up commits
   that mean nothing on their own. Merging is not releasing.
6. **Tidy up.** GitHub deletes the branch on merge. Locally: `git switch main`,
   `git pull --ff-only`, `git branch -D <short-topic>`.
7. **Say what happened**: the pull request link, that it is merged, and anything still untested.

A release happens only when the owner asks for one: a `v<version>` tag on `main`
(`docs/GUIDE.md`, "Release builds").

What keeps this in place:

- `.githooks/pre-commit` and `.githooks/pre-push` refuse commits on `main` and pushes to it.
  They work once a clone has run `git config core.hooksPath .githooks`. Check with
  `git config --get core.hooksPath` when you start work in a clone, and set it if it is missing.
  `HIDCAST_ALLOW_MAIN=1` overrides a hook; use it only when the owner asks.
- On GitHub, merged branches are deleted automatically and merge commits are off (history stays
  linear). The git hooks and these rules keep pushes off `main` locally; enable GitHub branch
  protection on `main` once the repository is public.
- CI (`.github/workflows/ci.yml`) runs on pull requests, pushes to `main`, manual dispatch, and as
  a required gate in `.github/workflows/release.yml` on `v*` tags.

## Test locally (before every pull request)

Run the checks before opening a pull request, so obvious issues are caught before pushing.

**Agents on the owner's machine don't build or test on that machine.** Send every command in
this section to the build server with `forge-bs run`, as written under "On Forge" below; it sends
the working tree (without ignored files, so keep receiver keys and backups with other names
out of it) and returns the command's exit code. Outside
contributors have no Forge: run the plain commands on your own computer.

The checks for every change:

```sh
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
# On Linux also the tests of the app's build script, which Cargo doesn't run:
d=$(mktemp -d) && rustc --edition 2024 --test crates/hidcast-app/build.rs -o "$d/t" && "$d/t"
```

On Forge, all three systems, one after the other (Linux first):

```sh
forge-bs run --on linux -- 'set -e; cargo test --workspace --locked; rustc --edition 2024 --test crates/hidcast-app/build.rs -o "$TMPDIR/build-rs-tests"; "$TMPDIR/build-rs-tests"; cargo clippy --workspace --all-targets --locked -- -D warnings'
forge-bs run --on macos -- 'cargo test --workspace --locked && cargo clippy --workspace --all-targets --locked -- -D warnings'
forge-bs run --on windows -- 'cargo test --workspace --locked; if ($LASTEXITCODE) { exit $LASTEXITCODE }; cargo clippy --workspace --all-targets --locked -- -D warnings'
```

Then, for what the change touches:

- **Firmware** (`firmware/`, or `crates/hidcast-proto`, which the firmware builds):
  `./firmware/build.sh mdkdongle` and `FLAVOR=release ./firmware/build.sh mdkdongle`.
  On Forge:

  ```sh
  forge-bs run --on linux -- './firmware/build.sh mdkdongle && FLAVOR=release ./firmware/build.sh mdkdongle'
  ```

  The images and `firmware/Cargo.lock` stay on the build server. To get them (after a version
  bump, or to flash), add `--out <new folder>` and end the command with
  `&& cp -r firmware/dist firmware/Cargo.lock "$BS_OUT_DIR"`, then copy both from that folder
  into `firmware/`.
- **The phone's core** (`crates/hidcast-core`, `crates/hidcast-ffi`, `ios/`), on a Mac:
  `PROFILE=dev scripts/build-ios-core.sh`, then in `ios/HIDCastCore`
  `xcodebuild build -scheme HIDCastCore -destination 'generic/platform=iOS Simulator' -quiet`.
  On Forge:

  ```sh
  forge-bs run --on macos -- 'set -e; PROFILE=dev scripts/build-ios-core.sh; cd ios/HIDCastCore; xcodebuild build -scheme HIDCastCore -destination "generic/platform=iOS Simulator" -derivedDataPath "$TMPDIR/dd" -quiet'
  ```

  For the iOS app's unit and UI tests (needs XcodeGen), run `scripts/test-ios.sh`. It builds the
  core, generates the project, tests in a simulator of its own that it deletes again, and ends
  with the test counts. On Forge it covers the two commands above, apart from the separate
  build of the Swift package (the app build compiles the package too):

  ```sh
  forge-bs run --on macos -- 'export PATH="$HOME/.local/bin:$PATH"; scripts/test-ios.sh'
  ```

  Keep the simulator build signed (the script's default, ad-hoc, no certificate): unsigned, the
  app can't use the Keychain and the UI tests fail.
- **The window:** render the states the change affects (`--gui-shots`, `docs/GUIDE.md`) and
  look at them. On Forge, build the program there, then render with the finished program as
  Forge's guide for pictures says (`pool picture --offscreen`, which uses no build slot):

  ```sh
  forge-bs run --on linux --out <new folder> -- 'set -e; cargo build -p hidcast-app --locked --features gui-shots; cp "$CARGO_TARGET_DIR/debug/hidcast" "$BS_OUT_DIR"; strip "$BS_OUT_DIR/hidcast"; printf "#!/bin/sh\nexec \"\$(dirname \"\$0\")/hidcast\" --gui-shots \"\$POOL_OUT_DIR\"\n" > "$BS_OUT_DIR/shots.sh"; chmod +x "$BS_OUT_DIR/shots.sh"'
  pool picture <Linux VM> --offscreen --app <that folder> --run shots.sh --out <another new folder>
  ```

  These are Linux renders: key labels and the font differ from the Mac ones.

The pull request says which commands were run and on which OS. Without Forge, local tests cover
one OS: say so plainly when a change touches code that only another OS builds (a capture backend,
for example), and test it on that OS when there is one to hand.

CI (`.github/workflows/ci.yml`) runs on GitHub-hosted runners for pull requests, pushes to `main`,
manual dispatch (Actions → CI → Run workflow), and as the `checks` gate inside
`.github/workflows/release.yml` for `v*` tags across Windows, Linux, macOS, the phone's core, and
firmware for every board. A pull request is not merged and a release is not created while CI is red.

## Commit messages and pull requests

- No AI attribution in commits: never add a `Co-Authored-By: Claude …` trailer to commits.
- End every pull request description with this standard footer:

  ```markdown
  ---
  Built with the assistance of Anthropic, Gemini, Open-AI, Blacksmith & Github with Human oversight
  ```
