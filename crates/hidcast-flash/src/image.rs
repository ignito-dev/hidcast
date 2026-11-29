//! Firmware images: a sparse set of (address, bytes) segments loaded from an
//! ELF file or a raw binary, validated against a [`BoardProfile`].

use std::collections::BTreeMap;
use std::path::Path;

use hidcast_proto::board::BoardProfile;
use hidcast_proto::keypage::KeyPage;
use hidcast_proto::usb::Flavor;
use object::elf::PT_LOAD;
use object::read::elf::{ElfFile32, ProgramHeader};
use object::{Endianness, FileKind};

use crate::error::{Error, Result};

/// A sparse flash image. Segments never overlap; adjacent ones are merged.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FlashImage {
    segments: BTreeMap<u32, Vec<u8>>,
}

impl FlashImage {
    pub fn new() -> Self {
        Self::default()
    }

    /// Load a firmware file. ELF files are detected by their magic; anything
    /// else is treated as a raw binary placed at `bin_base`.
    pub fn load(path: &Path, bin_base: u32) -> Result<Self> {
        let data = std::fs::read(path).map_err(|e| Error::io(path, e))?;
        if data.starts_with(b"\x7fELF") {
            Self::from_elf(&data)
        } else {
            Self::from_bin(&data, bin_base)
        }
    }

    /// Raw binary placed at `base`.
    pub fn from_bin(data: &[u8], base: u32) -> Result<Self> {
        if data.is_empty() {
            return Err(Error::EmptyImage);
        }
        let mut img = Self::new();
        img.add(base, data)?;
        Ok(img)
    }

    /// Take every `PT_LOAD` segment with file data, placed at its *physical*
    /// address (so `.data` initialisers land in flash, not RAM).
    pub fn from_elf(data: &[u8]) -> Result<Self> {
        match FileKind::parse(data) {
            Ok(FileKind::Elf32) => {}
            Ok(FileKind::Elf64) => return Err(Error::BadImage("64-bit ELF; expected a 32-bit Cortex-M image".into())),
            Ok(other) => return Err(Error::BadImage(format!("unsupported object format {other:?}"))),
            Err(e) => return Err(Error::BadImage(e.to_string())),
        }
        let elf = ElfFile32::<Endianness>::parse(data).map_err(|e| Error::BadImage(e.to_string()))?;
        let endian = elf.endian();
        let mut img = Self::new();
        for ph in elf.elf_program_headers() {
            if ph.p_type(endian) != PT_LOAD || ph.p_filesz(endian) == 0 {
                continue;
            }
            let bytes = ph.data(endian, data).map_err(|_| Error::BadImage("segment data out of bounds".into()))?;
            img.add(ph.p_paddr(endian), bytes)?;
        }
        if img.is_empty() {
            return Err(Error::EmptyImage);
        }
        Ok(img)
    }

    /// Add `data` at `addr`. Fails on overlap with existing data.
    pub fn add(&mut self, addr: u32, data: &[u8]) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let end = addr
            .checked_add(u32::try_from(data.len()).map_err(|_| Error::BadImage("segment too large".into()))?)
            .ok_or_else(|| Error::BadImage(format!("segment at 0x{addr:08x} wraps the address space")))?;
        // Overlap with the previous segment?
        if let Some((&s, v)) = self.segments.range(..=addr).next_back()
            && s as u64 + v.len() as u64 > addr as u64 {
                return Err(Error::Overlap(addr));
            }
        // Overlap with a following segment?
        if let Some((&s, _)) = self.segments.range(addr..).next()
            && s < end {
                return Err(Error::Overlap(s));
            }
        self.segments.insert(addr, data.to_vec());
        self.merge_adjacent();
        Ok(())
    }

    fn merge_adjacent(&mut self) {
        let old = std::mem::take(&mut self.segments);
        for (addr, data) in old {
            if let Some((&s, prev)) = self.segments.iter_mut().next_back()
                && s as u64 + prev.len() as u64 == addr as u64 {
                    prev.extend_from_slice(&data);
                    continue;
                }
            self.segments.insert(addr, data);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }

    /// `(address, bytes)` in ascending address order.
    pub fn segments(&self) -> impl Iterator<Item = (u32, &[u8])> {
        self.segments.iter().map(|(&a, d)| (a, d.as_slice()))
    }

    /// Lowest address and one past the highest address with data.
    pub fn range(&self) -> Option<(u32, u32)> {
        let (&start, _) = self.segments.first_key_value()?;
        let (&last, d) = self.segments.last_key_value()?;
        Some((start, last + d.len() as u32))
    }

    /// Total number of data bytes (excluding gaps).
    pub fn data_len(&self) -> usize {
        self.segments.values().map(Vec::len).sum()
    }

    /// Check that all data lies inside `[app_start, app_end)` of `profile`.
    pub fn validate(&self, profile: &BoardProfile) -> Result<()> {
        let (start, end) = self.range().ok_or(Error::EmptyImage)?;
        if start < profile.app_start || end > profile.app_end {
            return Err(Error::OutOfBounds {
                start,
                end,
                app_start: profile.app_start,
                app_end: profile.app_end,
                board: profile.name,
            });
        }
        Ok(())
    }

    /// A copy of this image plus the key page at `profile.key_page`.
    pub fn with_key_page(&self, profile: &BoardProfile, key: &KeyPage) -> Result<Self> {
        let mut img = self.clone();
        img.add(profile.key_page, &key.encode_page())?;
        Ok(img)
    }

    /// Flatten into one contiguous buffer starting at `start`, gaps filled
    /// with 0xFF and the length padded to a multiple of 4 (Nordic DFU needs
    /// this). Returns `None` if any data lies below `start`.
    pub fn flatten(&self, start: u32) -> Option<Vec<u8>> {
        let (lo, hi) = self.range()?;
        if lo < start {
            return None;
        }
        let mut out = vec![0xFFu8; (hi - start) as usize];
        for (addr, data) in self.segments() {
            let off = (addr - start) as usize;
            out[off..off + data.len()].copy_from_slice(data);
        }
        while !out.len().is_multiple_of(4) {
            out.push(0xFF);
        }
        Some(out)
    }

    /// Build flavor from the marker the firmware embeds
    /// ([`hidcast_proto::usb::FLAVOR_MARKER`]); `None` for images built
    /// before the marker existed (or that aren't HIDCast firmware).
    pub fn flavor(&self) -> Option<Flavor> {
        self.segments.values().find_map(|d| Flavor::from_image_bytes(d))
    }

    /// Read one byte, if present.
    pub fn byte_at(&self, addr: u32) -> Option<u8> {
        let (&s, d) = self.segments.range(..=addr).next_back()?;
        d.get((addr - s) as usize).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hidcast_proto::board::NICENANO;

    #[test]
    fn add_merges_and_detects_overlap() {
        let mut img = FlashImage::new();
        img.add(0x100, &[1, 2]).unwrap();
        img.add(0x102, &[3]).unwrap();
        img.add(0x200, &[9]).unwrap();
        assert_eq!(img.segments().count(), 2);
        assert_eq!(img.range(), Some((0x100, 0x201)));
        assert!(matches!(img.add(0x101, &[0]), Err(Error::Overlap(_))));
        assert!(matches!(img.add(0xF0, &[0; 0x20]), Err(Error::Overlap(0x100))));
        assert!(img.add(0xFFFF_FFFF, &[0, 1]).is_err());
        assert_eq!(img.byte_at(0x102), Some(3));
        assert_eq!(img.byte_at(0x103), None);
    }

    #[test]
    fn validate_bounds() {
        let ok = FlashImage::from_bin(&[0; 16], NICENANO.app_start).unwrap();
        ok.validate(&NICENANO).unwrap();
        let low = FlashImage::from_bin(&[0; 16], 0x1000).unwrap();
        assert!(matches!(low.validate(&NICENANO), Err(Error::OutOfBounds { .. })));
        let high = FlashImage::from_bin(&[0; 16], NICENANO.app_end - 8).unwrap();
        assert!(matches!(high.validate(&NICENANO), Err(Error::OutOfBounds { .. })));
        assert!(matches!(FlashImage::from_bin(&[], 0), Err(Error::EmptyImage)));
    }

    #[test]
    fn flatten_pads() {
        let mut img = FlashImage::new();
        img.add(0x1000, &[1, 2, 3, 4]).unwrap();
        img.add(0x1008, &[5]).unwrap();
        assert_eq!(img.flatten(0x1000).unwrap(), vec![1, 2, 3, 4, 0xFF, 0xFF, 0xFF, 0xFF, 5, 0xFF, 0xFF, 0xFF]);
        assert!(img.flatten(0x1004).is_none());
    }

    /// Hand-built minimal ELF32 with two PT_LOAD segments where vaddr != paddr
    /// for the second (like `.data`), plus a PT_LOAD with filesz 0 (`.bss`).
    fn tiny_elf() -> Vec<u8> {
        let mut f = vec![0u8; 52 + 3 * 32];
        f[0..4].copy_from_slice(b"\x7fELF");
        f[4] = 1; // ELFCLASS32
        f[5] = 1; // little endian
        f[6] = 1; // version
        let w16 = |f: &mut Vec<u8>, o: usize, v: u16| f[o..o + 2].copy_from_slice(&v.to_le_bytes());
        let w32 = |f: &mut Vec<u8>, o: usize, v: u32| f[o..o + 4].copy_from_slice(&v.to_le_bytes());
        w16(&mut f, 16, 2); // ET_EXEC
        w16(&mut f, 18, 40); // EM_ARM
        w32(&mut f, 20, 1);
        w32(&mut f, 28, 52); // e_phoff
        w16(&mut f, 40, 52); // e_ehsize
        w16(&mut f, 42, 32); // e_phentsize
        w16(&mut f, 44, 3); // e_phnum
        w16(&mut f, 46, 40); // e_shentsize
        let data_off = f.len() as u32;
        f.extend_from_slice(&[0xAA; 8]);
        f.extend_from_slice(&[0xBB; 4]);
        // (offset, vaddr, paddr, filesz, memsz)
        let phs = [
            (data_off, 0x26000, 0x26000, 8, 8),
            (data_off + 8, 0x2000_0000, 0x26008, 4, 4),
            (0, 0x2000_0004, 0x2000_0004, 0, 64),
        ];
        for (i, (off, va, pa, fsz, msz)) in phs.into_iter().enumerate() {
            let b = 52 + i * 32;
            w32(&mut f, b, 1); // PT_LOAD
            w32(&mut f, b + 4, off);
            w32(&mut f, b + 8, va);
            w32(&mut f, b + 12, pa);
            w32(&mut f, b + 16, fsz);
            w32(&mut f, b + 20, msz);
        }
        f
    }

    #[test]
    fn elf_uses_physical_addresses() {
        let img = FlashImage::from_elf(&tiny_elf()).unwrap();
        assert_eq!(img.range(), Some((0x26000, 0x2600C)));
        assert_eq!(img.segments().count(), 1);
        assert_eq!(img.byte_at(0x26008), Some(0xBB));
        img.validate(&NICENANO).unwrap();
    }

    #[test]
    fn garbage_elf_is_an_error_not_a_panic() {
        let mut e = tiny_elf();
        e.truncate(60);
        assert!(FlashImage::from_elf(&e).is_err());
        assert!(FlashImage::from_elf(b"\x7fELFjunk").is_err());
    }
}
