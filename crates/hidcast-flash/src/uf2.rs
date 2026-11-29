//! UF2 file format (<https://github.com/microsoft/uf2>): writer and reader.
//!
//! Each 512-byte block carries up to 476 payload bytes; we always use
//! 256-byte payloads aligned to 256 bytes, which is what the Adafruit nRF52
//! bootloader expects (it is also what its own `CURRENT.UF2` uses).

use crate::error::{Error, Result};
use crate::image::FlashImage;

pub const BLOCK_SIZE: usize = 512;
pub const PAYLOAD_SIZE: u32 = 256;
pub const MAGIC_START0: u32 = 0x0A32_4655;
pub const MAGIC_START1: u32 = 0x9E5D_5157;
pub const MAGIC_END: u32 = 0x0AB1_6F30;

pub const FLAG_NOT_MAIN_FLASH: u32 = 0x0000_0001;
pub const FLAG_FILE_CONTAINER: u32 = 0x0000_1000;
pub const FLAG_FAMILY_ID_PRESENT: u32 = 0x0000_2000;
pub const FLAG_MD5_PRESENT: u32 = 0x0000_4000;
pub const FLAG_EXTENSION_TAGS: u32 = 0x0000_8000;

/// Family ID the nice!nano's bootloader stamps on its own `CURRENT.UF2`
/// (USB VID:PID 239A:00B3 as a u32). Observed on the test board; the
/// bootloader also accepts the generic [`hidcast_proto::board::UF2_FAMILY_NRF52840`].
pub const FAMILY_NICENANO_BOARD: u32 = 0x239A_00B3;

/// One decoded UF2 block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub flags: u32,
    pub target_addr: u32,
    pub block_no: u32,
    pub num_blocks: u32,
    /// Family ID when [`FLAG_FAMILY_ID_PRESENT`] is set, otherwise file size.
    pub family_or_size: u32,
    pub data: Vec<u8>,
}

impl Block {
    pub fn family_id(&self) -> Option<u32> {
        (self.flags & FLAG_FAMILY_ID_PRESENT != 0).then_some(self.family_or_size)
    }
}

/// Encode `image` as UF2 blocks for `family_id`. Only 256-byte windows that
/// contain data get a block; bytes in a window not covered by the image are
/// 0xFF.
pub fn write(image: &FlashImage, family_id: u32) -> Result<Vec<u8>> {
    // Collect the 256-aligned windows that have any data.
    let mut windows: Vec<u32> = Vec::new();
    for (addr, data) in image.segments() {
        let end = addr as u64 + data.len() as u64;
        let mut w = (addr / PAYLOAD_SIZE) * PAYLOAD_SIZE;
        while (w as u64) < end {
            if windows.last() != Some(&w) {
                windows.push(w);
            }
            w = match w.checked_add(PAYLOAD_SIZE) {
                Some(n) => n,
                None => break,
            };
        }
    }
    if windows.is_empty() {
        return Err(Error::EmptyImage);
    }
    let num_blocks = windows.len() as u32;
    let mut out = Vec::with_capacity(windows.len() * BLOCK_SIZE);
    for (i, &w) in windows.iter().enumerate() {
        let mut payload = [0xFFu8; PAYLOAD_SIZE as usize];
        for (k, p) in payload.iter_mut().enumerate() {
            if let Some(b) = image.byte_at(w + k as u32) {
                *p = b;
            }
        }
        let mut blk = [0u8; BLOCK_SIZE];
        let hdr = [
            MAGIC_START0,
            MAGIC_START1,
            FLAG_FAMILY_ID_PRESENT,
            w,
            PAYLOAD_SIZE,
            i as u32,
            num_blocks,
            family_id,
        ];
        for (j, v) in hdr.iter().enumerate() {
            blk[j * 4..j * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        blk[32..32 + PAYLOAD_SIZE as usize].copy_from_slice(&payload);
        blk[BLOCK_SIZE - 4..].copy_from_slice(&MAGIC_END.to_le_bytes());
        out.extend_from_slice(&blk);
    }
    Ok(out)
}

fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

/// Decode every block of a UF2 file, checking magics and sizes.
pub fn read_blocks(data: &[u8]) -> Result<Vec<Block>> {
    if data.is_empty() || !data.len().is_multiple_of(BLOCK_SIZE) {
        return Err(Error::BadUf2(format!("length {} is not a non-zero multiple of 512", data.len())));
    }
    let mut blocks = Vec::with_capacity(data.len() / BLOCK_SIZE);
    for (i, b) in data.as_chunks::<BLOCK_SIZE>().0.iter().enumerate() {
        if u32_at(b, 0) != MAGIC_START0 || u32_at(b, 4) != MAGIC_START1 || u32_at(b, 508) != MAGIC_END {
            return Err(Error::BadUf2(format!("bad magic in block {i}")));
        }
        let size = u32_at(b, 16);
        if size > 476 {
            return Err(Error::BadUf2(format!("payload size {size} too large in block {i}")));
        }
        blocks.push(Block {
            flags: u32_at(b, 8),
            target_addr: u32_at(b, 12),
            block_no: u32_at(b, 20),
            num_blocks: u32_at(b, 24),
            family_or_size: u32_at(b, 28),
            data: b[32..32 + size as usize].to_vec(),
        });
    }
    Ok(blocks)
}

/// Summary of a parsed UF2 file.
#[derive(Clone, Debug)]
pub struct Uf2File {
    pub image: FlashImage,
    /// Distinct family IDs seen (blocks without the flag are not counted).
    pub family_ids: Vec<u32>,
    pub num_blocks: u32,
}

/// Parse a UF2 file into a flash image. Blocks flagged "not main flash" or
/// "file container" are skipped. Block numbering must be consistent.
pub fn read(data: &[u8]) -> Result<Uf2File> {
    let blocks = read_blocks(data)?;
    let num_blocks = blocks[0].num_blocks;
    let mut image = FlashImage::new();
    let mut family_ids = Vec::new();
    for (i, b) in blocks.iter().enumerate() {
        if b.num_blocks != num_blocks || b.block_no != i as u32 {
            return Err(Error::BadUf2(format!(
                "inconsistent numbering at block {i}: block_no {} num_blocks {}",
                b.block_no, b.num_blocks
            )));
        }
        if b.flags & (FLAG_NOT_MAIN_FLASH | FLAG_FILE_CONTAINER) != 0 {
            continue;
        }
        if let Some(f) = b.family_id()
            && !family_ids.contains(&f) {
                family_ids.push(f);
            }
        image.add(b.target_addr, &b.data)?;
    }
    if num_blocks as usize != blocks.len() {
        return Err(Error::BadUf2(format!("header says {num_blocks} blocks, file has {}", blocks.len())));
    }
    Ok(Uf2File { image, family_ids, num_blocks })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hidcast_proto::board::{NICENANO, UF2_FAMILY_NRF52840};
    use hidcast_proto::keypage::KeyPage;

    #[test]
    fn write_then_read_roundtrip_sparse_with_key_page() {
        // Unaligned start and a gap: 0x26010..0x26310 and 0x27000..0x27004.
        let mut img = FlashImage::new();
        let fw: Vec<u8> = (0..0x300u32).map(|i| i as u8).collect();
        img.add(0x26010, &fw).unwrap();
        img.add(0x27000, &[1, 2, 3, 4]).unwrap();
        img.validate(&NICENANO).unwrap();
        let key = KeyPage { dev_id: 0x1122_3344_5566_7788, psk: [7; 32] };
        let full = img.with_key_page(&NICENANO, &key).unwrap();

        let uf2 = write(&full, UF2_FAMILY_NRF52840).unwrap();
        let blocks = read_blocks(&uf2).unwrap();
        // 0x26000,0x26100,0x26200,0x26300 + 0x27000 + 16 key page blocks
        assert_eq!(blocks.len(), 4 + 1 + 16);
        for (i, b) in blocks.iter().enumerate() {
            assert_eq!(b.block_no, i as u32);
            assert_eq!(b.num_blocks, 21);
            assert_eq!(b.flags, FLAG_FAMILY_ID_PRESENT);
            assert_eq!(b.family_id(), Some(UF2_FAMILY_NRF52840));
            assert_eq!(b.data.len(), 256);
            assert_eq!(b.target_addr % 256, 0);
        }
        assert_eq!(blocks[0].target_addr, 0x26000);
        assert_eq!(&blocks[0].data[..16], &[0xFF; 16]);
        assert_eq!(blocks[0].data[16], 0);
        assert_eq!(blocks[5].target_addr, NICENANO.key_page);

        let parsed = read(&uf2).unwrap();
        assert_eq!(parsed.family_ids, vec![UF2_FAMILY_NRF52840]);
        for (i, &b) in fw.iter().enumerate() {
            assert_eq!(parsed.image.byte_at(0x26010 + i as u32), Some(b));
        }
        // The key page decodes back.
        let page: Vec<u8> = (0..64).map(|i| parsed.image.byte_at(NICENANO.key_page + i).unwrap()).collect();
        assert_eq!(KeyPage::decode(&page).unwrap(), key);
    }

    #[test]
    fn update_mode_has_no_key_page_blocks() {
        let img = FlashImage::from_bin(&[0x42; 1000], NICENANO.app_start).unwrap();
        let uf2 = write(&img, UF2_FAMILY_NRF52840).unwrap();
        let blocks = read_blocks(&uf2).unwrap();
        assert_eq!(blocks.len(), 4);
        assert!(blocks.iter().all(|b| b.target_addr < NICENANO.app_end));
    }

    #[test]
    fn reader_rejects_garbage() {
        assert!(read(&[]).is_err());
        assert!(read(&[0u8; 512]).is_err());
        let img = FlashImage::from_bin(&[1; 512], 0x26000).unwrap();
        let mut uf2 = write(&img, 1).unwrap();
        uf2[512 + 20] = 7; // corrupt block_no of 2nd block
        assert!(read(&uf2).is_err());
        let mut uf2 = write(&img, 1).unwrap();
        uf2[16] = 0xFF; // payload size 0x1FF... > 476
        uf2[17] = 0x01;
        assert!(read(&uf2).is_err());
    }

    /// Parse the real `CURRENT.UF2` dumped from the test board's bootloader
    /// (read-only copy). Skipped if the file isn't present.
    #[test]
    fn parses_real_current_uf2_dump() {
        // Point HIDCAST_CURRENT_UF2 at a CURRENT.UF2 copied from a nice!nano
        // bootloader drive. Not checked in: it contains Nordic's SoftDevice.
        let Ok(path) = std::env::var("HIDCAST_CURRENT_UF2") else {
            eprintln!("skipping: set HIDCAST_CURRENT_UF2 to run");
            return;
        };
        let Ok(data) = std::fs::read(&path) else {
            eprintln!("skipping: {path} not found");
            return;
        };
        let f = read(&data).unwrap();
        // The nice!nano bootloader stamps its board ID (VID:PID), not 0xADA52840.
        assert_eq!(f.family_ids, vec![FAMILY_NICENANO_BOARD]);
        assert_eq!(f.num_blocks as usize, data.len() / BLOCK_SIZE);
        let (start, end) = f.image.range().unwrap();
        assert_eq!(start, 0x1000, "dump starts after the MBR");
        // CURRENT.UF2 spans exactly the bootloader's UF2 write window, which ends at
        // USER_FLASH_END = 0xAD000: the key page (last writable page) is inside it.
        assert_eq!(end, NICENANO.key_page + hidcast_proto::board::PAGE_SIZE);
        // SoftDevice present: its vector table is not erased.
        assert_ne!(f.image.byte_at(0x1000), Some(0xFF));
        // Application area is blank on the fresh board.
        let app_blank = (NICENANO.app_start..end).step_by(97).all(|a| f.image.byte_at(a) == Some(0xFF));
        assert!(app_blank, "expected an empty application area in the dump");
        // Re-encoding with the same family reproduces the file byte-for-byte.
        assert_eq!(write(&f.image, FAMILY_NICENANO_BOARD).unwrap(), data);
    }
}
