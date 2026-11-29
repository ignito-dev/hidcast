//! BLE advertising and GATT identifiers.
//!
//! Advertising carries the service UUID plus manufacturer data
//! `[proto, salt(4), tag(4)]` where `tag = HMAC-SHA256(PSK, "hidcast adv" ‖ salt)[..4]`.
//! The salt is re-randomised by the device (at boot and periodically), so the
//! advertisement reveals nothing stable; only a host holding the PSK can match it.

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use crate::crypto::Psk;

/// Primary GATT service.
pub const SERVICE_UUID: u128 = 0x5ea37ca7_42f4_463a_b4bd_61ea41930cce;
/// Host → device frames. Write Without Response.
pub const TX_CHAR_UUID: u128 = 0x27f5aee8_bbaa_4dfa_91b3_c2f5e87e57e8;
/// Device → host frames. Notify.
pub const RX_CHAR_UUID: u128 = 0x50544901_a8d3_4a66_8c9d_04b6ec0efef1;

/// Bluetooth SIG company ID 0xFFFF = "no company / testing". Replace before release.
pub const COMPANY_ID: u16 = 0xFFFF;

pub const SALT_LEN: usize = 4;
pub const TAG_LEN: usize = 4;
pub const MFG_DATA_LEN: usize = 1 + SALT_LEN + TAG_LEN;

pub fn tag(psk: &Psk, salt: &[u8; SALT_LEN]) -> [u8; TAG_LEN] {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(psk).expect("any key length");
    mac.update(b"hidcast adv");
    mac.update(salt);
    let out = mac.finalize().into_bytes();
    let mut t = [0u8; TAG_LEN];
    t.copy_from_slice(&out[..TAG_LEN]);
    t
}

/// Manufacturer-specific data payload (after the 2-byte company ID).
pub fn encode_mfg_data(psk: &Psk, salt: &[u8; SALT_LEN]) -> [u8; MFG_DATA_LEN] {
    let mut d = [0u8; MFG_DATA_LEN];
    d[0] = crate::PROTO_VERSION;
    d[1..5].copy_from_slice(salt);
    d[5..9].copy_from_slice(&tag(psk, salt));
    d
}

/// Advertisement from an unprovisioned receiver: salt and tag are zero.
pub fn encode_unprovisioned_mfg_data() -> [u8; MFG_DATA_LEN] {
    let mut d = [0u8; MFG_DATA_LEN];
    d[0] = crate::PROTO_VERSION;
    d
}

/// Host side: does this advertisement belong to the receiver holding `psk`?
pub fn matches(psk: &Psk, mfg_data: &[u8]) -> bool {
    if mfg_data.len() < MFG_DATA_LEN || mfg_data[0] != crate::PROTO_VERSION {
        return false;
    }
    let salt: [u8; SALT_LEN] = mfg_data[1..5].try_into().unwrap();
    // Not secret-dependent timing in a meaningful way (tag is public), plain compare is fine.
    tag(psk, &salt) == mfg_data[5..9]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_only_with_right_psk() {
        let d = encode_mfg_data(&[1; 32], &[9, 8, 7, 6]);
        assert!(matches(&[1; 32], &d));
        assert!(!matches(&[2; 32], &d));
        assert!(!matches(&[1; 32], &encode_unprovisioned_mfg_data()));
    }
}
