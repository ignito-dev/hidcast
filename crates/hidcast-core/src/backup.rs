//! Password-protected key backup: the bytes of a file that carries saved
//! receivers, keys included, from one computer to another.
//!
//! ```text
//! file   = header ‖ ChaCha20-Poly1305_k(nonce = 0, aad = header, contents) ‖ tag(16)
//! header = "HIDCASTK" ‖ ver(1) = 1 ‖ m_kib(4, LE) ‖ t(4, LE) ‖ salt(16)
//! k      = Argon2id(password, salt, m = m_kib KiB, t, p = 1)
//! ```
//!
//! - The contents are opaque here: the desktop app writes JSON (its
//!   `backup` module). This module only seals and opens bytes, so a phone
//!   can open the same file.
//! - The Argon2id cost is in the header, so it can be raised later without a
//!   new format. It is authenticated with the rest of the header, and
//!   [`open`] refuses a cost far above anything HIDCast writes: a crafted
//!   file must not make the app allocate gigabytes.
//! - A zero nonce is safe because every file has a fresh salt, so a fresh
//!   key.
//! - **The password is the only protection.** Whoever has the file can guess
//!   passwords offline, at Argon2id speed, for as long as they like, and the
//!   keys in it stay valid until each receiver is given a new one. Hence a
//!   minimum length, and the app says so where it asks for the password.

use chacha20poly1305::aead::{Nonce, Tag};
use chacha20poly1305::{AeadInOut, ChaCha20Poly1305, KeyInit};

use argon2::{Algorithm, Argon2, Params, Version};

/// Argon2id cost. [`KdfCost::STANDARD`] for real backups; tests use less.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KdfCost {
    pub m_kib: u32,
    pub t: u32,
}

impl KdfCost {
    pub const STANDARD: Self = Self { m_kib: 64 * 1024, t: 3 };
}

pub const MAGIC: &[u8; 8] = b"HIDCASTK";
/// File name extension, without the dot.
pub const EXTENSION: &str = "hidcastkeys";
/// The shortest password [`seal`] accepts, in characters.
pub const MIN_PASSWORD_CHARS: usize = 8;

const VERSION: u8 = 1;
const SALT_LEN: usize = 16;
const TAG_LEN: usize = 16;
const HEADER_LEN: usize = MAGIC.len() + 1 + 4 + 4 + SALT_LEN;
/// The most [`open`] will spend on a file: 1 GiB and 16 passes.
const MAX_M_KIB: u32 = 1024 * 1024;
const MAX_T: u32 = 16;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BackupError {
    #[error("this isn't a HIDCast key backup")]
    NotABackup,
    #[error("this backup needs a newer version of HIDCast (format {0})")]
    UnsupportedVersion(u8),
    #[error("the password needs at least {MIN_PASSWORD_CHARS} characters")]
    PasswordTooShort,
    #[error("wrong password, or the file is damaged")]
    WrongPassword,
    #[error("the backup file is damaged")]
    Malformed,
    #[error("random number generator failed: {0}")]
    Rng(String),
    #[error("key derivation failed: {0}")]
    Kdf(String),
}

/// Does `file` start like a key backup? (Says nothing about the password.)
pub fn is_backup(file: &[u8]) -> bool {
    file.starts_with(MAGIC)
}

/// Seal `contents` under `password`. Takes a moment (Argon2id), so call it
/// off the main thread.
pub fn seal(password: &str, contents: &[u8]) -> Result<Vec<u8>, BackupError> {
    let mut salt = [0u8; SALT_LEN];
    getrandom::fill(&mut salt).map_err(|e| BackupError::Rng(e.to_string()))?;
    seal_with(password, contents, &salt, KdfCost::STANDARD)
}

/// Open a file made by [`seal`]. Takes a moment (Argon2id), so call it off
/// the main thread.
pub fn open(password: &str, file: &[u8]) -> Result<Vec<u8>, BackupError> {
    if !is_backup(file) {
        return Err(BackupError::NotABackup);
    }
    match file.get(MAGIC.len()) {
        None => return Err(BackupError::Malformed),
        Some(&VERSION) => {}
        Some(&v) => return Err(BackupError::UnsupportedVersion(v)),
    }
    if file.len() < HEADER_LEN + TAG_LEN {
        return Err(BackupError::Malformed);
    }
    let (header, rest) = file.split_at(HEADER_LEN);
    let at = MAGIC.len() + 1;
    let m_kib = u32::from_le_bytes(header[at..at + 4].try_into().unwrap());
    let t = u32::from_le_bytes(header[at + 4..at + 8].try_into().unwrap());
    if m_kib == 0 || m_kib > MAX_M_KIB || t == 0 || t > MAX_T {
        return Err(BackupError::Malformed);
    }
    let salt: [u8; SALT_LEN] = header[at + 8..].try_into().unwrap();
    let key = derive(password, &salt, KdfCost { m_kib, t })?;
    let (body, tag) = rest.split_at(rest.len() - TAG_LEN);
    let tag = Tag::<ChaCha20Poly1305>::try_from(tag).map_err(|_| BackupError::Malformed)?;
    let mut out = body.to_vec();
    ChaCha20Poly1305::new(&key.into())
        .decrypt_inout_detached(&Nonce::<ChaCha20Poly1305>::default(), header, out.as_mut_slice().into(), &tag)
        .map_err(|_| BackupError::WrongPassword)?;
    Ok(out)
}

pub(crate) fn seal_with(password: &str, contents: &[u8], salt: &[u8; SALT_LEN], cost: KdfCost) -> Result<Vec<u8>, BackupError> {
    if password.chars().count() < MIN_PASSWORD_CHARS {
        return Err(BackupError::PasswordTooShort);
    }
    let mut file = Vec::with_capacity(HEADER_LEN + contents.len() + TAG_LEN);
    file.extend_from_slice(MAGIC);
    file.push(VERSION);
    file.extend_from_slice(&cost.m_kib.to_le_bytes());
    file.extend_from_slice(&cost.t.to_le_bytes());
    file.extend_from_slice(salt);
    debug_assert_eq!(file.len(), HEADER_LEN);
    file.extend_from_slice(contents);
    let key = derive(password, salt, cost)?;
    let (header, body) = file.split_at_mut(HEADER_LEN);
    let tag = ChaCha20Poly1305::new(&key.into())
        .encrypt_inout_detached(&Nonce::<ChaCha20Poly1305>::default(), header, body.into())
        .map_err(|_| BackupError::Malformed)?;
    file.extend_from_slice(&tag);
    Ok(file)
}

/// Argon2id with one lane and a 32-byte key.
fn derive(password: &str, salt: &[u8; SALT_LEN], cost: KdfCost) -> Result<[u8; 32], BackupError> {
    let params = Params::new(cost.m_kib, cost.t, 1, Some(32)).map_err(|e| BackupError::Kdf(e.to_string()))?;
    let mut key = [0u8; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), salt, &mut key)
        .map_err(|e| BackupError::Kdf(e.to_string()))?;
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cheap Argon2id for tests.
    const FAST: KdfCost = KdfCost { m_kib: 64, t: 1 };
    const PASSWORD: &str = "correct horse";

    fn sealed(contents: &[u8]) -> Vec<u8> {
        seal_with(PASSWORD, contents, &[7; SALT_LEN], FAST).unwrap()
    }

    #[test]
    fn round_trip() {
        let file = sealed(b"{\"receivers\":[]}");
        assert!(is_backup(&file));
        assert_eq!(file.len(), HEADER_LEN + 16 + TAG_LEN);
        assert_eq!(open(PASSWORD, &file).unwrap(), b"{\"receivers\":[]}");
        // Nothing of the contents is readable in the file.
        assert!(!file.windows(9).any(|w| w == b"receivers"));
    }

    #[test]
    fn empty_contents_round_trip() {
        assert_eq!(open(PASSWORD, &sealed(b"")).unwrap(), b"");
    }

    #[test]
    fn the_real_cost_round_trips() {
        let file = seal("a long enough password", b"keys").unwrap();
        assert_eq!(&file[9..13], &(64u32 * 1024).to_le_bytes());
        assert_eq!(open("a long enough password", &file).unwrap(), b"keys");
    }

    #[test]
    fn wrong_password_is_refused() {
        assert_eq!(open("correct horsf", &sealed(b"keys")), Err(BackupError::WrongPassword));
        assert_eq!(open("", &sealed(b"keys")), Err(BackupError::WrongPassword));
    }

    #[test]
    fn short_passwords_are_refused() {
        assert_eq!(seal_with("1234567", b"keys", &[0; SALT_LEN], FAST), Err(BackupError::PasswordTooShort));
        // Characters, not bytes.
        assert_eq!(seal_with("ééééééé", b"keys", &[0; SALT_LEN], FAST), Err(BackupError::PasswordTooShort));
        assert!(seal_with("éééééééé", b"keys", &[0; SALT_LEN], FAST).is_ok());
    }

    #[test]
    fn every_changed_byte_is_noticed() {
        let file = sealed(b"keys");
        for i in 0..file.len() {
            let mut bad = file.clone();
            bad[i] ^= 1;
            assert!(open(PASSWORD, &bad).is_err(), "byte {i} changed unnoticed");
        }
    }

    #[test]
    fn other_files_are_told_apart() {
        assert_eq!(open(PASSWORD, b""), Err(BackupError::NotABackup));
        assert_eq!(open(PASSWORD, b"{\"0102030405060708\": \"00\"}"), Err(BackupError::NotABackup));
        assert_eq!(open(PASSWORD, MAGIC), Err(BackupError::Malformed));
        let file = sealed(b"keys");
        assert_eq!(open(PASSWORD, &file[..HEADER_LEN + TAG_LEN - 1]), Err(BackupError::Malformed));
        let mut newer = file.clone();
        newer[MAGIC.len()] = 2;
        assert_eq!(open(PASSWORD, &newer), Err(BackupError::UnsupportedVersion(2)));
    }

    #[test]
    fn an_absurd_cost_is_refused_before_any_work() {
        let mut file = sealed(b"keys");
        // 4 TiB of memory: must fail at once, not try to allocate.
        file[9..13].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(open(PASSWORD, &file), Err(BackupError::Malformed));
        let mut file = sealed(b"keys");
        file[13..17].copy_from_slice(&1000u32.to_le_bytes());
        assert_eq!(open(PASSWORD, &file), Err(BackupError::Malformed));
        let mut file = sealed(b"keys");
        file[9..13].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(open(PASSWORD, &file), Err(BackupError::Malformed));
    }

    #[test]
    fn two_backups_of_the_same_keys_differ() {
        let a = seal_with(PASSWORD, b"keys", &[1; SALT_LEN], FAST).unwrap();
        let b = seal_with(PASSWORD, b"keys", &[2; SALT_LEN], FAST).unwrap();
        assert_ne!(a[HEADER_LEN..], b[HEADER_LEN..]);
    }
}
