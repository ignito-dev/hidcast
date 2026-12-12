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

Before opening a pull request, run tests locally so obvious issues are caught before pushing:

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
