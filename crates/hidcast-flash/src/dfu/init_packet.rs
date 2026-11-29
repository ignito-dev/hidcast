//! Hand-rolled protobuf encoding of the Nordic DFU init packet
//! (`dfu-cc.proto`, unsigned `Packet { command { op_code: INIT, init } }`).
//!
//! Only the fields the Open USB bootloader needs are emitted.

use sha2::{Digest, Sha256};

const WT_VARINT: u64 = 0;
const WT_LEN: u64 = 2;

/// `dfu-cc.proto` FwType.
#[derive(Clone, Copy, Debug)]
pub enum FwType {
    Application = 0,
}

#[derive(Clone, Debug)]
pub struct InitCommand {
    pub fw_version: u32,
    pub hw_version: u32,
    /// Required SoftDevice FWIDs; `[0x00]` = "no SoftDevice required".
    pub sd_req: Vec<u32>,
    pub fw_type: FwType,
    pub app_size: u32,
    /// SHA-256 of the image, **byte-reversed** (Nordic stores it little endian).
    pub hash_le: [u8; 32],
    pub is_debug: bool,
}

impl InitCommand {
    /// The init command HIDCast uses for an application image.
    pub fn for_application(image: &[u8]) -> Self {
        let mut hash: [u8; 32] = Sha256::digest(image).into();
        hash.reverse();
        InitCommand {
            fw_version: 0,
            hw_version: 52,
            sd_req: vec![0x00],
            fw_type: FwType::Application,
            app_size: image.len() as u32,
            hash_le: hash,
            is_debug: true,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut init = Vec::new();
        field_varint(&mut init, 1, self.fw_version as u64);
        field_varint(&mut init, 2, self.hw_version as u64);
        if !self.sd_req.is_empty() {
            // repeated uint32 sd_req = 3 [packed = true]
            let mut packed = Vec::new();
            for &s in &self.sd_req {
                varint(&mut packed, s as u64);
            }
            field_bytes(&mut init, 3, &packed);
        }
        field_varint(&mut init, 4, self.fw_type as u64);
        field_varint(&mut init, 5, 0); // sd_size
        field_varint(&mut init, 6, 0); // bl_size
        field_varint(&mut init, 7, self.app_size as u64);
        let mut hash = Vec::new();
        field_varint(&mut hash, 1, 3); // HashType::SHA256
        field_bytes(&mut hash, 2, &self.hash_le);
        field_bytes(&mut init, 8, &hash);
        field_varint(&mut init, 9, self.is_debug as u64);

        let mut command = Vec::new();
        field_varint(&mut command, 1, 1); // OpCode::INIT
        field_bytes(&mut command, 2, &init);

        let mut packet = Vec::new();
        field_bytes(&mut packet, 1, &command); // Packet.command
        packet
    }
}

fn varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7F) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

fn field_varint(out: &mut Vec<u8>, field: u32, v: u64) {
    varint(out, ((field as u64) << 3) | WT_VARINT);
    varint(out, v);
}

fn field_bytes(out: &mut Vec<u8>, field: u32, b: &[u8]) {
    varint(out, ((field as u64) << 3) | WT_LEN);
    varint(out, b.len() as u64);
    out.extend_from_slice(b);
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: [u8; 32] = [
        0xae, 0x4b, 0x32, 0x80, 0xe5, 0x6e, 0x2f, 0xaf, 0x83, 0xf4, 0x14, 0xa6, 0xe3, 0xda, 0xbe, 0x9d, 0x5f, 0xbe,
        0x18, 0x97, 0x65, 0x44, 0xc0, 0x5f, 0xed, 0x12, 0x1a, 0xcc, 0xb8, 0x5b, 0x53, 0xfc,
    ];

    #[test]
    fn varints() {
        let mut v = Vec::new();
        varint(&mut v, 300);
        assert_eq!(v, [0xAC, 0x02]);
        v.clear();
        varint(&mut v, 0x000D_D000);
        assert_eq!(v, [0x80, 0xA0, 0x37]);
    }

    /// Without sd_req the encoding matches nrfdfu-rs's known-good test vector byte for byte.
    #[test]
    fn matches_nrfdfu_rs_vector() {
        let cmd = InitCommand {
            fw_version: 0,
            hw_version: 52,
            sd_req: vec![],
            fw_type: FwType::Application,
            app_size: 0x55,
            hash_le: HASH,
            is_debug: true,
        };
        let mut expect = vec![
            0x0a, 0x38, 0x08, 0x01, 0x12, 0x34, 0x08, 0x00, 0x10, 0x34, 0x20, 0x00, 0x28, 0x00, 0x30, 0x00, 0x38, 0x55,
            0x42, 0x24, 0x08, 0x03, 0x12, 0x20,
        ];
        expect.extend_from_slice(&HASH);
        expect.extend_from_slice(&[0x48, 0x01]);
        assert_eq!(cmd.encode(), expect);
    }

    #[test]
    fn with_sd_req_and_real_hash() {
        let image = [0x11u8; 0x55];
        let cmd = InitCommand::for_application(&image);
        let enc = cmd.encode();
        // Lengths grow by the 3-byte packed sd_req field (1a 01 00).
        assert_eq!(&enc[..2], &[0x0a, 0x3b]);
        assert_eq!(&enc[2..6], &[0x08, 0x01, 0x12, 0x37]);
        assert_eq!(&enc[6..13], &[0x08, 0x00, 0x10, 0x34, 0x1a, 0x01, 0x00]);
        let mut h: [u8; 32] = Sha256::digest(image).into();
        h.reverse();
        assert_eq!(cmd.hash_le, h);
        assert_eq!(&enc[enc.len() - 34..enc.len() - 2], &h);
        assert_eq!(&enc[enc.len() - 2..], &[0x48, 0x01]);
    }
}
