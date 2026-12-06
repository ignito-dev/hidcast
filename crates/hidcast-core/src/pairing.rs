//! Sharing a receiver's key with another controller, such as a phone: a QR
//! code plus a short code the user types on the phone.
//!
//! An invite is a sealed copy of the receiver's current key, the long-lived
//! one in its key page. Opening one ([`open_invite`]) is a pure function of
//! the QR text and the code: nothing is redeemed, counted or expired, here
//! or on the receiver. Whoever keeps a QR together with its code can recover
//! that key again at any time, until the receiver is given a new key. That
//! is the only way to make an invite worthless.
//!
//! This module is the definition of the format, and `STANDARD_VECTOR` in its
//! tests pins it byte for byte:
//!
//! ```text
//! QR text  = "HIDCAST1:" ‖ crockford_base32(envelope)
//! envelope = ver(1) = 1 ‖ salt(16) ‖ ChaCha20-Poly1305_k(nonce = 0, aad = "hidcast pair v1", body) ‖ tag(16)
//! body     = dev_id (u64 LE) ‖ psk(32) ‖ name_len(1) ‖ name (UTF-8, ≤ 32 bytes)
//! k        = Argon2id(code, salt, m = 64 MiB, t = 3, p = 1)
//! code     = 8 Crockford base32 characters (40 bits), shown as XXXX-XXXX
//! ```
//!
//! - **Why a code at all:** a photo, screenshot or screen recording of the
//!   QR alone is useless. Whatever shows an invite should show the QR first
//!   and the code only after the QR is hidden, so one picture never holds
//!   both. (The desktop app has no screen or command for this yet; it is
//!   planned in IOS_PLAN.md.)
//! - **Why 8 characters:** an attacker with the QR can guess offline. At a
//!   generous 10⁴ Argon2id guesses per second, 6 digits fall in under two
//!   minutes; 2⁴⁰ takes years.
//! - A zero nonce is safe: every invite has a fresh salt, so a fresh key.
//! - The whole QR is upper case and digits plus `:`, so it fits the QR
//!   alphanumeric mode (a smaller, easier to scan code).

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Nonce, Tag};
use chacha20poly1305::{AeadInOut, ChaCha20Poly1305, KeyInit};
use hidcast_proto::crypto::{PSK_LEN, Psk};

/// Prefix of every invite's QR text (the version is in the envelope too).
pub const PREFIX: &str = "HIDCAST1:";
/// Characters in a pairing code (without the dash).
pub const CODE_LEN: usize = 8;
/// Longest receiver name carried, in UTF-8 bytes (longer names are cut).
pub const MAX_NAME_LEN: usize = 32;

const VERSION: u8 = 1;
const SALT_LEN: usize = 16;
const TAG_LEN: usize = 16;
const AAD: &[u8] = b"hidcast pair v1";
const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// Argon2id cost. [`KdfCost::STANDARD`] for real invites; tests use less.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KdfCost {
    pub m_kib: u32,
    pub t: u32,
}

impl KdfCost {
    pub const STANDARD: Self = Self { m_kib: 64 * 1024, t: 3 };
}

/// What the sharing side shows. Both parts together are as good as the
/// receiver's key, for as long as the receiver keeps that key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invite {
    /// Put this in the QR code (alphanumeric mode).
    pub qr_text: String,
    /// Show this only after the QR is hidden, as `XXXX-XXXX`.
    pub code: String,
}

/// What the phone stores after a successful scan.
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
    #[error("this isn't a HIDCast pairing code")]
    NotAnInvite,
    #[error("this pairing code needs a newer version of HIDCast (format {0})")]
    UnsupportedVersion(u8),
    #[error("the code should be 8 letters and digits, like K7QM-3XRA")]
    BadCode,
    #[error("the code doesn't match this QR code")]
    WrongCode,
    #[error("the pairing QR code is damaged")]
    Malformed,
    #[error("random number generator failed: {0}")]
    Rng(String),
    #[error("key derivation failed: {0}")]
    Kdf(String),
}

/// Make an invite for one receiver.
pub fn create_invite(dev_id: u64, psk: &Psk, name: &str) -> Result<Invite, PairingError> {
    let mut code_bytes = [0u8; 5];
    let mut salt = [0u8; SALT_LEN];
    fill_random(&mut code_bytes)?;
    fill_random(&mut salt)?;
    let code = crockford_encode(&code_bytes);
    let qr_text = seal(dev_id, psk, name, code.as_bytes(), &salt, KdfCost::STANDARD)?;
    Ok(Invite { qr_text, code: format!("{}-{}", &code[..4], &code[4..]) })
}

/// Cheap check for the scanner: is this text a HIDCast invite at all?
pub fn is_invite(qr_text: &str) -> bool {
    qr_text.trim().starts_with(PREFIX)
}

/// Normalise what the user typed: case-insensitive, dashes and spaces
/// ignored, and the usual Crockford look-alikes (`O`→`0`, `I`/`L`→`1`).
pub fn normalise_code(code: &str) -> Result<String, PairingError> {
    let mut out = String::with_capacity(CODE_LEN);
    for c in code.chars() {
        let c = match c.to_ascii_uppercase() {
            ' ' | '-' | '\u{2010}'..='\u{2015}' => continue,
            'O' => '0',
            'I' | 'L' => '1',
            c if c.is_ascii() && CROCKFORD.contains(&(c as u8)) => c,
            _ => return Err(PairingError::BadCode),
        };
        out.push(c);
    }
    if out.len() == CODE_LEN { Ok(out) } else { Err(PairingError::BadCode) }
}

/// Open an invite with the code the user typed. Takes about a third of a
/// second (Argon2id), so call it off the main thread.
pub fn open_invite(qr_text: &str, code: &str) -> Result<SharedReceiver, PairingError> {
    open_with(qr_text, code, KdfCost::STANDARD)
}

pub(crate) fn open_with(qr_text: &str, code: &str, cost: KdfCost) -> Result<SharedReceiver, PairingError> {
    let body = qr_text.trim().strip_prefix(PREFIX).ok_or(PairingError::NotAnInvite)?;
    let code = normalise_code(code)?;
    let mut env = crockford_decode(body).ok_or(PairingError::Malformed)?;
    match env.first() {
        None => return Err(PairingError::Malformed),
        Some(&VERSION) => {}
        Some(&v) => return Err(PairingError::UnsupportedVersion(v)),
    }
    if env.len() < 1 + SALT_LEN + 8 + PSK_LEN + 1 + TAG_LEN {
        return Err(PairingError::Malformed);
    }
    let salt: [u8; SALT_LEN] = env[1..1 + SALT_LEN].try_into().unwrap();
    let key = derive(code.as_bytes(), &salt, cost)?;
    let tag_at = env.len() - TAG_LEN;
    let tag = Tag::<ChaCha20Poly1305>::try_from(&env[tag_at..]).map_err(|_| PairingError::Malformed)?;
    let body = &mut env[1 + SALT_LEN..tag_at];
    ChaCha20Poly1305::new(&key.into())
        .decrypt_inout_detached(&Nonce::<ChaCha20Poly1305>::default(), AAD, body.into(), &tag)
        .map_err(|_| PairingError::WrongCode)?;
    let dev_id = u64::from_le_bytes(body[..8].try_into().unwrap());
    let psk: Psk = body[8..8 + PSK_LEN].try_into().unwrap();
    let name_len = body[8 + PSK_LEN] as usize;
    let name = body.get(9 + PSK_LEN..9 + PSK_LEN + name_len).ok_or(PairingError::Malformed)?;
    let name = String::from_utf8(name.to_vec()).map_err(|_| PairingError::Malformed)?;
    body.fill(0);
    Ok(SharedReceiver { dev_id, psk, name })
}

pub(crate) fn seal(
    dev_id: u64,
    psk: &Psk,
    name: &str,
    code: &[u8],
    salt: &[u8; SALT_LEN],
    cost: KdfCost,
) -> Result<String, PairingError> {
    let name = truncate_utf8(name.trim(), MAX_NAME_LEN);
    let mut env = Vec::with_capacity(1 + SALT_LEN + 8 + PSK_LEN + 1 + name.len() + TAG_LEN);
    env.push(VERSION);
    env.extend_from_slice(salt);
    let body_at = env.len();
    env.extend_from_slice(&dev_id.to_le_bytes());
    env.extend_from_slice(psk);
    env.push(name.len() as u8);
    env.extend_from_slice(name.as_bytes());
    let key = derive(code, salt, cost)?;
    let tag = ChaCha20Poly1305::new(&key.into())
        .encrypt_inout_detached(&Nonce::<ChaCha20Poly1305>::default(), AAD, (&mut env[body_at..]).into())
        .map_err(|_| PairingError::Malformed)?;
    env.extend_from_slice(&tag);
    Ok(format!("{PREFIX}{}", crockford_encode(&env)))
}

/// Argon2id with one lane and a 32-byte key (also the key backup's KDF).
pub(crate) fn derive(code: &[u8], salt: &[u8; SALT_LEN], cost: KdfCost) -> Result<[u8; 32], PairingError> {
    let params = Params::new(cost.m_kib, cost.t, 1, Some(32)).map_err(|e| PairingError::Kdf(e.to_string()))?;
    let mut key = [0u8; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(code, salt, &mut key)
        .map_err(|e| PairingError::Kdf(e.to_string()))?;
    Ok(key)
}

fn fill_random(buf: &mut [u8]) -> Result<(), PairingError> {
    getrandom::fill(buf).map_err(|e| PairingError::Rng(e.to_string()))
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

    const CHEAP: KdfCost = KdfCost { m_kib: 64, t: 1 };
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
    fn roundtrip_and_wrong_code() {
        let qr = seal(0x1122_3344_5566_7788, &PSK, "Bench 1", b"K7QM3XRA", &[7; 16], CHEAP).unwrap();
        assert!(qr.starts_with(PREFIX) && is_invite(&qr));
        assert!(qr.bytes().all(|b| b.is_ascii_digit() || b.is_ascii_uppercase() || b == b':'), "alphanumeric QR mode");
        let r = open_with(&qr, "k7qm-3xra", CHEAP).unwrap();
        assert_eq!((r.dev_id, r.psk, r.name.as_str()), (0x1122_3344_5566_7788, PSK, "Bench 1"));
        assert_eq!(open_with(&qr, "K7QM-3XRB", CHEAP).unwrap_err(), PairingError::WrongCode);
    }

    #[test]
    fn look_alikes_and_bad_codes() {
        assert_eq!(normalise_code("o1l1 - ioio").unwrap(), "01111010");
        assert_eq!(normalise_code("K7QM-3XR").unwrap_err(), PairingError::BadCode);
        assert_eq!(normalise_code("K7QM-3XRAU").unwrap_err(), PairingError::BadCode);
        assert_eq!(normalise_code("K7QM-3XRU").unwrap_err(), PairingError::BadCode, "U isn't Crockford");
    }

    #[test]
    fn tampering_and_garbage() {
        let qr = seal(1, &PSK, "x", b"00000000", &[1; 16], CHEAP).unwrap();
        // Flip one character inside the ciphertext.
        let mut t: Vec<char> = qr.chars().collect();
        let i = PREFIX.len() + 40;
        t[i] = if t[i] == 'A' { 'B' } else { 'A' };
        let t: String = t.into_iter().collect();
        assert_eq!(open_with(&t, "00000000", CHEAP).unwrap_err(), PairingError::WrongCode);
        assert_eq!(open_with("https://example.com", "00000000", CHEAP).unwrap_err(), PairingError::NotAnInvite);
        assert_eq!(open_with("HIDCAST1:!!", "00000000", CHEAP).unwrap_err(), PairingError::Malformed);
        assert_eq!(open_with("HIDCAST1:", "00000000", CHEAP).unwrap_err(), PairingError::Malformed);
        let v2 = format!("{PREFIX}{}", crockford_encode(&[2; 90]));
        assert_eq!(open_with(&v2, "00000000", CHEAP).unwrap_err(), PairingError::UnsupportedVersion(2));
    }

    #[test]
    fn long_names_are_cut_on_a_char_boundary() {
        let name = "Prüfstand ".repeat(5);
        let qr = seal(9, &PSK, &name, b"ABCDEFGH", &[3; 16], CHEAP).unwrap();
        let r = open_with(&qr, "ABCDEFGH", CHEAP).unwrap();
        assert!(r.name.len() <= MAX_NAME_LEN && name.starts_with(&r.name), "{:?}", r.name);
    }

    /// Fixed vector at the real cost, so the desktop, iOS and any future
    /// implementation agree byte for byte. Regenerate only on a format change.
    #[test]
    fn standard_cost_vector() {
        let qr = seal(0x0102_0304_0506_0708, &[0x11; 32], "Line 3 PLC", b"K7QM3XRA", &[0x22; 16], KdfCost::STANDARD)
            .unwrap();
        assert_eq!(qr.len(), PREFIX.len() + ((1 + 16 + 8 + 32 + 1 + 10 + 16usize) * 8).div_ceil(5));
        assert_eq!(qr, STANDARD_VECTOR, "format changed? update STANDARD_VECTOR and bump VERSION");
        let r = open_invite(&qr, "K7QM-3XRA").unwrap();
        assert_eq!(r.name, "Line 3 PLC");
    }

    /// Checked against an independent implementation (Python argon2-cffi +
    /// cryptography's ChaCha20Poly1305) when it was generated.
    const STANDARD_VECTOR: &str = "HIDCAST1:04H248H248H248H248H248H248H3Q5Z9034GQJGJ4V4MC7M7JNM26WPBGPVW57ND7B4GK249FNNFQZCQA6MFPVGZANWB16PFGHDPS227C3W8M1QJ4HT13T78JB87J8GHV995GMR";

    #[test]
    fn real_invites_differ_and_open() {
        let a = create_invite(5, &PSK, "Bench").unwrap();
        let b = create_invite(5, &PSK, "Bench").unwrap();
        assert_ne!(a.qr_text, b.qr_text);
        assert_eq!(a.code.len(), 9);
        assert_eq!(open_invite(&a.qr_text, &a.code).unwrap().dev_id, 5);
    }
}
