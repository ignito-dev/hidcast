# Security Policy

## Supported versions

HIDCast is currently pre-release. Security fixes are applied to `main` and the latest release (desktop/iOS app and its bundled receiver firmware) only; older pre-release versions are not backported.

## Reporting a vulnerability

Please do **not** open a public GitHub issue for security vulnerabilities.

Instead, use GitHub's private vulnerability reporting on this repository (**Security → Advisories → Report a vulnerability**). Include steps to reproduce, the affected version (desktop/iOS app and receiver firmware), and the board model if relevant.

## Threat model and known boundaries

HIDCast is a wireless keyboard and mouse bridge — treat every provisioned dongle like a physical key to the machine it plugs into:

- **Physical access = key access:** in bootloader/update mode, a dongle's flash (including its 256-bit key) is readable over USB. If a dongle is lost or untrusted, use **Forget** and **Replace key**.
- **Deploy release firmware only:** always flash `FLAVOR=release` firmware to dongles plugged into other computers. Development builds accept unauthenticated USB bootloader requests.
- **No forward secrecy:** the current protocol uses a pre-shared key without ephemeral key exchange; anyone who obtains the key could decrypt recorded Bluetooth traffic.
- **Pairing QR codes:** the phone pairing QR code contains the receiver's key in the clear. Show it only where nobody else can scan or record the screen.

More details: [docs/GUIDE.md](docs/GUIDE.md#security-in-short).
