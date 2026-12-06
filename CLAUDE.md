# HIDCast: notes for Claude

## Version numbers (always check before committing)

Two version numbers, kept in step:

- **App and host crates:** `version` under `[workspace.package]` in `Cargo.toml` (every crate
  in `crates/` inherits it; release tags are `v<version>`).
- **Receiver firmware:** `version` in `firmware/Cargo.toml` (reported over USB, embedded in the
  app next to the bundled image).

The scheme is **0.2.N** while HIDCast is pre-release (the owner's decision, 6 December 2026;
the last release tag is `v0.1.0`). The app and the firmware each count on their own:

- **Third number (0.2.25, 0.2.26, …):** up by one for any user-visible change, new feature or
  fix, and for **any firmware change at all**.
- **Second number (0.3.0) and 1.0.0:** only when the owner decides.
- Until 6 December 2026 the same builds were numbered 2.N.0: app 2.25.0 is 0.2.25, firmware
  2.8.0 is 0.2.8. A receiver that still runs such firmware reports the old number; the app
  offers it the update, as for any version that differs from the bundled one.

Rules:

- **Every firmware change gets a new firmware version.** The app treats "same version and
  flavor" as "already running this firmware": replacing a key on a UF2 board then writes only
  the key and leaves the old firmware in place. An unchanged version means old firmware survives.
- When a change touches the app or host crates in a user-visible way, bump the app version too.
  Bump both when both change.
- Bump in the same commit as the change, and say so in the commit message.
- After bumping the firmware version, rebuild it (`./firmware/build.sh <board>`) so
  `firmware/Cargo.lock` and `firmware/dist/*.version` follow.

The full release process is in `docs/GUIDE.md` ("Release builds").

## Git workflow (follow it without being asked)

The owner wants every change to go through a branch and a pull request, and does not want to
have to ask for each step. So for any change to this repository, do all of this yourself:

1. **Start from a fresh `main`.** `git switch main && git pull --ff-only`, then
   `git switch -c <short-topic>` (for example `fix-caps-lock`, `saved-receivers-dialog`).
   Never commit on `main`.
2. **One topic per branch.** A second, unrelated change gets its own branch and pull request,
   started from `main` again. Small pull requests are the point: easy to read, easy to undo.
3. **Test locally** ("Test locally" below), on the computer you are working on. Fix what fails
   before going on. A change is not ready for a pull request while a local test is red.
4. **Commit** with the version bump the rules above ask for, then **push the branch**
   (`git push -u origin HEAD`) and **open a pull request** against `main`. The description says
   what changed, what was tested (the commands and the OS) and what was not.
5. **Merge once the local tests pass**, unless the owner asked to hold it (for example to test a
   build on hardware first). No CI runs on a pull request, so there is no check to wait for.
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
  linear). Branch protection is not available: the repository is private on the free plan. So
  nothing on GitHub's side stops a push to `main`; the hooks and these rules do.
- CI does not run on pull requests or on `main` (the owner's decision, 6 December 2026): the
  local tests below are the check before a merge.

## Test locally (before every pull request)

Every CI run costs money, so the owner wants changes tested on whichever computer they are
being written on, and CI kept for releases. Before opening a pull request, run there:

```sh
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
```

Then, for what the change touches:

- **Firmware** (`firmware/`, or `crates/hidcast-proto`, which the firmware builds):
  `./firmware/build.sh mdkdongle` and `FLAVOR=release ./firmware/build.sh mdkdongle`.
- **The phone's core** (`crates/hidcast-core`, `crates/hidcast-ffi`, `ios/`), on a Mac:
  `PROFILE=dev scripts/build-ios-core.sh`, then in `ios/HIDCastCore`
  `xcodebuild build -scheme HIDCastCore -destination 'generic/platform=iOS Simulator' -quiet`.
- **The window:** render the states the change affects (`--gui-shots`, `docs/GUIDE.md`) and
  look at them.

The pull request says which commands were run and on which OS. Local tests cover one OS: say
so plainly when a change touches code that only another OS builds (a capture backend, for
example), and test it on that OS when there is one to hand.

CI still exists (`.github/workflows/ci.yml`): it runs for a `v*` tag, next to the release
build, and by hand (Actions → CI → Run workflow). That is where Windows, Linux and macOS are
all built and tested, so a release is not published while its CI run is red. Do not start CI
by hand unless the owner asks.

## Commit messages and pull requests

- No AI attribution: never add a `Co-Authored-By: Claude …` trailer to commits, and no
  "Generated with Claude Code" line in pull request descriptions.
