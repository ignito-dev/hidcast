# HIDCast: notes for Claude

## Version numbers (always check before committing)

Two version numbers, kept in step:

- **App and host crates:** `version` under `[workspace.package]` in `Cargo.toml` (every crate
  in `crates/` inherits it; release tags are `v<version>`).
- **Receiver firmware:** `version` in `firmware/Cargo.toml` (reported over USB, embedded in the
  app next to the bundled image).

The scheme is **major.minor.patch**, currently **2.x**:

- **Minor (2.1.0, 2.2.0, 2.3.0, …):** any user-visible change or new feature, and **any
  firmware change at all**.
- **Patch (2.1.1):** a fix that changes nothing else.
- **Major (3.0.0):** only when the user decides on a big step.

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

## Commit messages and pull requests

- No AI attribution: never add a `Co-Authored-By: Claude …` trailer to commits, and no
  "Generated with Claude Code" line in pull request descriptions.
