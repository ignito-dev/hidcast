//! Session key schedule and AEAD sealing.
//!
//! Handshake (every connection):
//! 1. H→D `Hello{dev_id, Nh}`   2. D→H `Challenge{Nd}`
//! 3. both: `K_h2d ‖ K_d2h = HKDF-SHA256(salt = Nh‖Nd, ikm = PSK, info = "hidcast v1 session"‖dev_id)`
//! 4. first sealed message each way is `Confirm`.
//!
//! Frames are ChaCha20-Poly1305 with an explicit 32-bit counter. A receiver
//! rejects any counter that is not strictly greater than the last accepted one
//! (gaps are fine), so replays are impossible within a session; fresh nonces
//! per session make cross-session replay impossible.
//!
//! No forward secrecy: anyone holding the PSK can decrypt recorded sessions.

use chacha20poly1305::{
    AeadInOut, ChaCha20Poly1305, KeyInit,
    aead::{Nonce, Tag},
};
use hkdf::Hkdf;
use sha2::Sha256;

use crate::msg::NONCE_LEN;

pub const PSK_LEN: usize = 32;
pub const TAG_LEN: usize = 16;

pub type Psk = [u8; PSK_LEN];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CryptoError {
    /// Output buffer too small.
    Buffer,
    /// Authentication failed (wrong key, tampered, or wrong direction).
    Auth,
    /// Counter not greater than the last accepted (replay or reorder).
    Replay,
    /// Counter space exhausted; start a new session.
    Exhausted,
    /// Frame malformed.
    Malformed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Direction {
    HostToDevice = b'H',
    DeviceToHost = b'D',
}

/// Keys for one session.
#[derive(Clone)]
pub struct SessionKeys {
    pub h2d: [u8; 32],
    pub d2h: [u8; 32],
}

impl core::fmt::Debug for SessionKeys {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("SessionKeys(..)")
    }
}

pub fn derive_session(
    psk: &Psk,
    dev_id: u64,
    host_nonce: &[u8; NONCE_LEN],
    device_nonce: &[u8; NONCE_LEN],
) -> SessionKeys {
    let mut salt = [0u8; NONCE_LEN * 2];
    salt[..NONCE_LEN].copy_from_slice(host_nonce);
    salt[NONCE_LEN..].copy_from_slice(device_nonce);
    let mut info = [0u8; 18 + 8];
    info[..18].copy_from_slice(b"hidcast v1 session");
    info[18..].copy_from_slice(&dev_id.to_le_bytes());
    let hk = Hkdf::<Sha256>::new(Some(&salt), psk);
    let mut okm = [0u8; 64];
    hk.expand(&info, &mut okm).expect("64 bytes is a valid HKDF length");
    let mut h2d = [0u8; 32];
    let mut d2h = [0u8; 32];
    h2d.copy_from_slice(&okm[..32]);
    d2h.copy_from_slice(&okm[32..]);
    SessionKeys { h2d, d2h }
}

fn nonce_for(dir: Direction, ctr: u32) -> Nonce<ChaCha20Poly1305> {
    let mut n = [0u8; 12];
    n[0] = dir as u8;
    n[4..8].copy_from_slice(&ctr.to_le_bytes());
    n.into()
}

/// Additional authenticated data: the frame header plus direction.
fn aad_for(header: &[u8], dir: Direction) -> [u8; 6] {
    let mut aad = [0u8; 6];
    aad[..5].copy_from_slice(header);
    aad[5] = dir as u8;
    aad
}

/// Encrypts outgoing messages for one direction.
pub struct Sealer {
    cipher: ChaCha20Poly1305,
    dir: Direction,
    next: u32,
}

impl Sealer {
    pub fn new(key: &[u8; 32], dir: Direction) -> Self {
        Self { cipher: ChaCha20Poly1305::new(&(*key).into()), dir, next: 0 }
    }

    /// Seal `plaintext` into `out` as a complete sealed frame
    /// (`[KIND_SEALED][ctr u32 LE][ciphertext][tag]`). Returns the frame.
    pub fn seal<'a>(&mut self, plaintext: &[u8], out: &'a mut [u8]) -> Result<&'a [u8], CryptoError> {
        use crate::frame::{KIND_SEALED, SEALED_HEADER};
        let total = SEALED_HEADER + plaintext.len() + TAG_LEN;
        if out.len() < total {
            return Err(CryptoError::Buffer);
        }
        if self.next == u32::MAX {
            return Err(CryptoError::Exhausted);
        }
        let ctr = self.next;
        self.next += 1;
        out[0] = KIND_SEALED;
        out[1..5].copy_from_slice(&ctr.to_le_bytes());
        let aad = aad_for(&out[..SEALED_HEADER], self.dir);
        let body = &mut out[SEALED_HEADER..SEALED_HEADER + plaintext.len()];
        body.copy_from_slice(plaintext);
        let tag = self
            .cipher
            .encrypt_inout_detached(&nonce_for(self.dir, ctr), &aad, body.into())
            .map_err(|_| CryptoError::Buffer)?;
        out[SEALED_HEADER + plaintext.len()..total].copy_from_slice(&tag);
        Ok(&out[..total])
    }
}

/// Decrypts and replay-checks incoming messages for one direction.
pub struct Opener {
    cipher: ChaCha20Poly1305,
    dir: Direction,
    last: Option<u32>,
}

impl Opener {
    pub fn new(key: &[u8; 32], dir: Direction) -> Self {
        Self { cipher: ChaCha20Poly1305::new(&(*key).into()), dir, last: None }
    }

    /// Open a sealed frame in place. Returns the plaintext slice within `frame`.
    pub fn open<'a>(&mut self, frame: &'a mut [u8]) -> Result<&'a [u8], CryptoError> {
        use crate::frame::{KIND_SEALED, SEALED_HEADER};
        if frame.len() < SEALED_HEADER + TAG_LEN || frame[0] != KIND_SEALED {
            return Err(CryptoError::Malformed);
        }
        let ctr = u32::from_le_bytes(frame[1..5].try_into().unwrap());
        if let Some(last) = self.last {
            if ctr <= last {
                return Err(CryptoError::Replay);
            }
        }
        let aad = aad_for(&frame[..SEALED_HEADER], self.dir);
        let body_end = frame.len() - TAG_LEN;
        let tag = Tag::<ChaCha20Poly1305>::try_from(&frame[body_end..]).map_err(|_| CryptoError::Malformed)?;
        let body = &mut frame[SEALED_HEADER..body_end];
        self.cipher
            .decrypt_inout_detached(&nonce_for(self.dir, ctr), &aad, body.into(), &tag)
            .map_err(|_| CryptoError::Auth)?;
        self.last = Some(ctr);
        Ok(&frame[SEALED_HEADER..body_end])
    }
}

/// Both halves of a session from one side's perspective.
pub struct Session {
    pub tx: Sealer,
    pub rx: Opener,
}

impl Session {
    pub fn host(keys: &SessionKeys) -> Self {
        Self {
            tx: Sealer::new(&keys.h2d, Direction::HostToDevice),
            rx: Opener::new(&keys.d2h, Direction::DeviceToHost),
        }
    }

    pub fn device(keys: &SessionKeys) -> Self {
        Self {
            tx: Sealer::new(&keys.d2h, Direction::DeviceToHost),
            rx: Opener::new(&keys.h2d, Direction::HostToDevice),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (Session, Session) {
        let k = derive_session(&[7; 32], 42, &[1; 32], &[2; 32]);
        (Session::host(&k), Session::device(&k))
    }

    #[test]
    fn roundtrip_and_replay() {
        let (mut h, mut d) = pair();
        let mut buf = [0u8; 64];
        let f = h.tx.seal(b"hello", &mut buf).unwrap().to_vec();
        let mut f1 = f.clone();
        assert_eq!(d.rx.open(&mut f1).unwrap(), b"hello");
        let mut f2 = f.clone();
        assert_eq!(d.rx.open(&mut f2), Err(CryptoError::Replay));
    }

    #[test]
    fn tamper_and_wrong_direction() {
        let (mut h, mut d) = pair();
        let mut buf = [0u8; 64];
        let mut f = h.tx.seal(b"abc", &mut buf).unwrap().to_vec();
        f[6] ^= 1;
        assert_eq!(d.rx.open(&mut f), Err(CryptoError::Auth));
        // A host frame reflected back at the host must not verify.
        let mut f = h.tx.seal(b"abc", &mut buf).unwrap().to_vec();
        assert_eq!(h.rx.open(&mut f), Err(CryptoError::Auth));
    }

    #[test]
    fn header_is_authenticated() {
        let (mut h, mut d) = pair();
        let mut buf = [0u8; 64];
        let mut f = h.tx.seal(b"abc", &mut buf).unwrap().to_vec();
        f[1] = 9; // bump counter without re-sealing
        assert_eq!(d.rx.open(&mut f), Err(CryptoError::Auth));
    }

    #[test]
    fn different_psk_fails() {
        let k1 = derive_session(&[7; 32], 42, &[1; 32], &[2; 32]);
        let k2 = derive_session(&[8; 32], 42, &[1; 32], &[2; 32]);
        let mut h = Session::host(&k1);
        let mut d = Session::device(&k2);
        let mut buf = [0u8; 64];
        let mut f = h.tx.seal(b"x", &mut buf).unwrap().to_vec();
        assert_eq!(d.rx.open(&mut f), Err(CryptoError::Auth));
    }

    #[test]
    fn gaps_allowed() {
        let (mut h, mut d) = pair();
        let mut buf = [0u8; 64];
        let _lost = h.tx.seal(b"1", &mut buf).unwrap().to_vec();
        let mut f = h.tx.seal(b"2", &mut buf).unwrap().to_vec();
        assert_eq!(d.rx.open(&mut f).unwrap(), b"2");
    }
}
