//! The key page: one flash page written at flash time that holds the
//! receiver's identity and pre-shared key.
//!
//! The running firmware only *reads* it; there is no runtime command that
//! writes it. Re-keying means reflashing from the bootloader.
//!
//! Layout (little endian), rest of the page is 0xFF:
//! ```text
//! 0  magic   b"HCK1"
//! 4  version u16 = 1
//! 6  flags   u16 (reserved, 0)
//! 8  dev_id  u64
//! 16 psk     [u8; 32]
//! 48 reserved [u8; 12] = 0
//! 60 crc32   over bytes 0..60
//! ```

use crate::crc::crc32;
use crate::crypto::Psk;

pub const MAGIC: [u8; 4] = *b"HCK1";
pub const VERSION: u16 = 1;
pub const ENCODED_LEN: usize = 64;
/// nRF52840 flash page size.
pub const PAGE_SIZE: usize = 4096;

#[derive(Clone, PartialEq, Eq)]
pub struct KeyPage {
    pub dev_id: u64,
    pub psk: Psk,
}

impl core::fmt::Debug for KeyPage {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("KeyPage").field("dev_id", &format_args!("{:016x}", self.dev_id)).finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyPageError {
    /// Page is erased (all 0xFF): device not provisioned.
    Blank,
    BadMagic,
    UnsupportedVersion(u16),
    BadCrc,
    TooShort,
}

impl KeyPage {
    pub fn encode(&self) -> [u8; ENCODED_LEN] {
        let mut b = [0u8; ENCODED_LEN];
        b[0..4].copy_from_slice(&MAGIC);
        b[4..6].copy_from_slice(&VERSION.to_le_bytes());
        b[8..16].copy_from_slice(&self.dev_id.to_le_bytes());
        b[16..48].copy_from_slice(&self.psk);
        let crc = crc32(&b[..60]);
        b[60..64].copy_from_slice(&crc.to_le_bytes());
        b
    }

    /// A full flash page image (encoded header, then 0xFF).
    pub fn encode_page(&self) -> [u8; PAGE_SIZE] {
        let mut p = [0xFFu8; PAGE_SIZE];
        p[..ENCODED_LEN].copy_from_slice(&self.encode());
        p
    }

    pub fn decode(b: &[u8]) -> Result<Self, KeyPageError> {
        if b.len() < ENCODED_LEN {
            return Err(KeyPageError::TooShort);
        }
        let b = &b[..ENCODED_LEN];
        if b.iter().all(|&x| x == 0xFF) {
            return Err(KeyPageError::Blank);
        }
        if b[0..4] != MAGIC {
            return Err(KeyPageError::BadMagic);
        }
        let version = u16::from_le_bytes([b[4], b[5]]);
        if version != VERSION {
            return Err(KeyPageError::UnsupportedVersion(version));
        }
        let crc = u32::from_le_bytes(b[60..64].try_into().unwrap());
        if crc != crc32(&b[..60]) {
            return Err(KeyPageError::BadCrc);
        }
        let dev_id = u64::from_le_bytes(b[8..16].try_into().unwrap());
        let mut psk = [0u8; 32];
        psk.copy_from_slice(&b[16..48]);
        Ok(Self { dev_id, psk })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let k = KeyPage { dev_id: 0xDEAD_BEEF_0102_0304, psk: [0x5A; 32] };
        let page = k.encode_page();
        assert_eq!(KeyPage::decode(&page).unwrap(), k);
    }

    #[test]
    fn blank_and_corrupt() {
        assert_eq!(KeyPage::decode(&[0xFF; 64]), Err(KeyPageError::Blank));
        let mut b = KeyPage { dev_id: 1, psk: [1; 32] }.encode();
        b[20] ^= 1;
        assert_eq!(KeyPage::decode(&b), Err(KeyPageError::BadCrc));
    }
}
