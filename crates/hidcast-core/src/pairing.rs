//! Sharing a receiver's key with another controller, such as a phone: a QR
//! code that the phone scans.
//!
//! An invite is a copy of the receiver's current key, the long-lived one in
//! its key page, **in the clear**. Whoever scans or photographs the QR code
//! has that key, until the receiver is given a new one: that is the only
//! way to make an invite worthless. Nothing is redeemed, counted or
//! expired, here or on the receiver. So whatever shows an invite says what
//! it is, and takes it off the screen again.
//!
//! There is no code to type next to it (the owner's decision, 6 December
//! 2026). An earlier format, `HIDCAST1:`, sealed the key under a typed
//! 8-character code so that a picture of the QR code alone was useless; it
//! was never released, and [`open_invite`] reports it as another version.
//!
//! This module is the definition of the format, and `VECTOR` in its tests
//! pins it byte for byte:
//!
//! ```text
//! QR text = "HIDCAST2:" ‖ crockford_base32(body ‖ check)
//! body    = dev_id (u64 LE) ‖ psk(32) ‖ name_len(1) ‖ name (UTF-8, ≤ 32 bytes)
//! check   = SHA-256("hidcast pair v2" ‖ body)[..4]
//! ```
//!
//! - The check tells a damaged or cut-off text from a good one. It is not
//!   a secret and protects nothing.
//! - The whole QR text is upper case and digits plus `:`, so it fits the QR
//!   alphanumeric mode (a smaller, easier to scan code): 133 characters at
//!   the most.

use hidcast_proto::crypto::{PSK_LEN, Psk};
use sha2::{Digest, Sha256};

/// Prefix of every invite's QR text.
pub const PREFIX: &str = "HIDCAST2:";
/// Longest receiver name carried, in UTF-8 bytes (longer names are cut).
pub const MAX_NAME_LEN: usize = 32;

/// What every version's QR text starts with, before its number.
const FAMILY: &str = "HIDCAST";
const CHECK_LEN: usize = 4;
const CHECK_CONTEXT: &[u8] = b"hidcast pair v2";
const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// What the phone stores after a scan.
#[derive(Clone, PartialEq, Eq)]
pub struct SharedReceiver {
    pub dev_id: u64,
    pub psk: Psk,
    pub name: String,
}

impl std::fmt::Debug for SharedReceiver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedReceiver")
            .field("dev_id", &format_args!("{:016x}", self.dev_id))
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PairingError {
    #[error("this isn't a HIDCast pairing QR code")]
    NotAnInvite,
    #[error("this pairing QR code is for another version of HIDCast (format {0})")]
    UnsupportedVersion(u8),
    #[error("the pairing QR code is damaged")]
    Malformed,
}

/// The QR text of an invite for one receiver (alphanumeric mode). It is
/// the key: show it only where the user asked to, and never log it.
pub fn create_invite(dev_id: u64, psk: &Psk, name: &str) -> String {
    let name = truncate_utf8(name.trim(), MAX_NAME_LEN);
    let mut body = Vec::with_capacity(8 + PSK_LEN + 1 + name.len() + CHECK_LEN);
    body.extend_from_slice(&dev_id.to_le_bytes());
    body.extend_from_slice(psk);
    body.push(name.len() as u8);
    body.extend_from_slice(name.as_bytes());
    let check = check(&body);
    body.extend_from_slice(&check);
    let text = format!("{PREFIX}{}", crockford_encode(&body));
    body.fill(0);
    text
}

/// Cheap check for the scanner: is this text a HIDCast invite at all, of
/// any version? ([`open_invite`] then says what is wrong with one.)
pub fn is_invite(qr_text: &str) -> bool {
    version(qr_text.trim()).is_some()
}

/// Read a scanned invite.
pub fn open_invite(qr_text: &str) -> Result<SharedReceiver, PairingError> {
    let text = qr_text.trim();
    let Some(payload) = text.strip_prefix(PREFIX) else {
        return Err(version(text).map_or(PairingError::NotAnInvite, PairingError::UnsupportedVersion));
    };
    let mut bytes = crockford_decode(payload).ok_or(PairingError::Malformed)?;
    if bytes.len() < 8 + PSK_LEN + 1 + CHECK_LEN {
        return Err(PairingError::Malformed);
    }
    let (body, sum) = bytes.split_at(bytes.len() - CHECK_LEN);
    if check(body) != sum {
        return Err(PairingError::Malformed);
    }
    let dev_id = u64::from_le_bytes(body[..8].try_into().unwrap());
    let psk: Psk = body[8..8 + PSK_LEN].try_into().unwrap();
    let name = &body[9 + PSK_LEN..];
    if body[8 + PSK_LEN] as usize != name.len() || name.len() > MAX_NAME_LEN {
        return Err(PairingError::Malformed);
    }
    let name = String::from_utf8(name.to_vec()).map_err(|_| PairingError::Malformed)?;
    bytes.fill(0);
    Ok(SharedReceiver { dev_id, psk, name })
}

/// `HIDCAST<n>:…` → `n`.
fn version(text: &str) -> Option<u8> {
    let (head, _) = text.split_once(':')?;
    head.strip_prefix(FAMILY)?.parse().ok()
}

fn check(body: &[u8]) -> [u8; CHECK_LEN] {
    let mut h = Sha256::new();
    h.update(CHECK_CONTEXT);
    h.update(body);
    let digest = h.finalize();
    let mut out = [0u8; CHECK_LEN];
    out.copy_from_slice(&digest[..CHECK_LEN]);
    out
}

fn truncate_utf8(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Crockford base32, no padding, upper case. Trailing bits are zero.
fn crockford_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(5) * 8);
    let (mut acc, mut bits) = (0u32, 0u32);
    for &b in data {
        acc = (acc << 8) | b as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(CROCKFORD[((acc >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(CROCKFORD[((acc << (5 - bits)) & 31) as usize] as char);
    }
    out
}

fn crockford_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 5 / 8);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = CROCKFORD.iter().position(|&x| x == c.to_ascii_uppercase())? as u32;
        acc = (acc << 5) | v;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
        acc &= (1 << bits) - 1;
    }
    // Leftover bits are padding and must be zero.
    (acc == 0).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PSK: Psk = [0x5A; 32];

    #[test]
    fn base32_roundtrip() {
        for n in 0..40 {
            let data: Vec<u8> = (0..n).map(|i| (i * 37 + 11) as u8).collect();
            assert_eq!(crockford_decode(&crockford_encode(&data)).unwrap(), data, "len {n}");
        }
        assert_eq!(crockford_encode(&[0xFF; 5]), "ZZZZZZZZ");
        assert_eq!(crockford_encode(&[0; 5]), "00000000");
    }

    #[test]
    fn roundtrip() {
        let qr = create_invite(0x1122_3344_5566_7788, &PSK, "  Bench 1 ");
        assert!(qr.starts_with(PREFIX) && is_invite(&qr));
        assert!(qr.bytes().all(|b| b.is_ascii_digit() || b.is_ascii_uppercase() || b == b':'), "alphanumeric QR mode");
        let r = open_invite(&format!("  {qr}\n")).unwrap();
        assert_eq!((r.dev_id, r.psk, r.name.as_str()), (0x1122_3344_5566_7788, PSK, "Bench 1"));
        assert_eq!(open_invite(&qr.to_lowercase().replace("hidcast", "HIDCAST")).unwrap(), r, "case doesn't matter in the payload");
        assert!(!format!("{r:?}").contains("5a5a"), "no key in a log");
        // An empty name is fine: the phone asks for one.
        assert_eq!(open_invite(&create_invite(1, &PSK, "")).unwrap().name, "");
    }

    #[test]
    fn damage_and_garbage() {
        let qr = create_invite(1, &PSK, "x");
        // Any one character changed is caught.
        for i in PREFIX.len()..qr.len() {
            let mut t: Vec<char> = qr.chars().collect();
            t[i] = if t[i] == 'A' { 'B' } else { 'A' };
            let t: String = t.into_iter().collect();
            assert_eq!(open_invite(&t).unwrap_err(), PairingError::Malformed, "character {i}");
        }
        assert_eq!(open_invite(&qr[..qr.len() - 8]).unwrap_err(), PairingError::Malformed, "cut off");
        assert_eq!(open_invite("HIDCAST2:!!").unwrap_err(), PairingError::Malformed);
        assert_eq!(open_invite("HIDCAST2:").unwrap_err(), PairingError::Malformed);
        for other in ["https://example.com", "", "HIDCAST", "HIDCASTX:00", "WIFI:S:net;;"] {
            assert_eq!(open_invite(other).unwrap_err(), PairingError::NotAnInvite, "{other:?}");
            assert!(!is_invite(other), "{other:?}");
        }
        // Another version is told apart from a stranger's QR code.
        assert!(is_invite("HIDCAST1:04H248"));
        assert_eq!(open_invite("HIDCAST1:04H248").unwrap_err(), PairingError::UnsupportedVersion(1));
        assert_eq!(open_invite("HIDCAST3:00").unwrap_err(), PairingError::UnsupportedVersion(3));
    }

    #[test]
    fn long_names_are_cut_on_a_char_boundary() {
        let name = "Prüfstand ".repeat(5);
        let qr = create_invite(9, &PSK, &name);
        let r = open_invite(&qr).unwrap();
        assert!(r.name.len() <= MAX_NAME_LEN && name.starts_with(&r.name), "{:?}", r.name);
        assert!(qr.len() <= 133, "{}", qr.len());
    }

    /// A fixed vector, so the desktop, iOS and any future implementation
    /// agree byte for byte. Regenerate only on a format change.
    #[test]
    fn vector() {
        let qr = create_invite(0x0102_0304_0506_0708, &[0x11; 32], "Line 3 PLC");
        assert_eq!(qr.len(), PREFIX.len() + ((8 + 32 + 1 + 10 + 4usize) * 8).div_ceil(5));
        assert_eq!(qr, VECTOR, "format changed? update VECTOR and the prefix's number");
        let r = open_invite(VECTOR).unwrap();
        assert_eq!((r.dev_id, r.psk, r.name.as_str()), (0x0102_0304_0506_0708, [0x11; 32], "Line 3 PLC"));
    }

    /// Checked against an independent implementation (Python's hashlib and
    /// a hand-written base32) when it was generated.
    const VECTOR: &str = "HIDCAST2:103GC1840C10248H248H248H248H248H248H248H248H248H248H248H248H248H1966JVK540SJ0M2C8DQQGA75";
}
