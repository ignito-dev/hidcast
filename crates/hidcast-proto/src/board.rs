//! Board profiles shared by the firmware (memory layout, pins) and the host
//! flasher (how to detect and program the board).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bootloader {
    /// Adafruit nRF52 UF2 bootloader (mass storage drive with INFO_UF2.TXT).
    AdafruitUf2 {
        /// UF2 familyID to stamp on blocks.
        family_id: u32,
        /// Value written to GPREGRET before reset to enter UF2 mode.
        gpregret_magic: u8,
    },
    /// Nordic nRF5 SDK Open USB bootloader (Secure DFU over CDC ACM).
    NordicOpenDfu { vid: u16, pid: u16, gpregret_magic: u8 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pin {
    pub port: u8,
    pub pin: u8,
    pub active_low: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoardProfile {
    /// Short name used in firmware file names and DeviceInfo ("nicenano").
    pub name: &'static str,
    /// Strings that identify the board in its bootloader, e.g. UF2 `Board-ID`.
    pub match_board_ids: &'static [&'static str],
    pub bootloader: Bootloader,
    /// Where the application image starts.
    pub app_start: u32,
    /// First address *not* usable by the application image.
    pub app_end: u32,
    /// Address of the key page (one 4 KiB page, outside the app image).
    pub key_page: u32,
    pub led: Option<Pin>,
}

/// nRF52840 flash is 1 MiB, 4 KiB pages.
pub const FLASH_SIZE: u32 = 0x10_0000;
pub const PAGE_SIZE: u32 = 4096;

/// UF2 family ID for nRF52840 used by Adafruit's bootloader.
pub const UF2_FAMILY_NRF52840: u32 = 0xADA5_2840;

/// nice!nano (and clones). Verified on a real board: UF2 Bootloader 0.6.0,
/// `Board-ID: nRF52840-nicenano`, S140 6.1.1 at 0x1000..0x26000.
///
/// The Adafruit bootloader only accepts UF2 writes in `0x1000..USER_FLASH_END`
/// (`USER_FLASH_END = 0xAD000` in 0.6.0, src/usb/uf2/uf2cfg.h; the space above
/// is reserved for bootloader updates / app data). Out-of-range blocks are
/// rejected and not counted, so the transfer never completes. Hence the key
/// page sits in the last writable page, 0xAC000. UF2 only erases pages it
/// writes, so a firmware-only update preserves it.
pub const NICENANO: BoardProfile = BoardProfile {
    name: "nicenano",
    match_board_ids: &["nRF52840-nicenano"],
    bootloader: Bootloader::AdafruitUf2 { family_id: UF2_FAMILY_NRF52840, gpregret_magic: 0x57 },
    app_start: 0x0002_6000,
    app_end: 0x000A_C000,
    key_page: 0x000A_C000,
    // Blue user LED on P0.15 (active high) on nice!nano v2; clones may differ.
    led: Some(Pin { port: 0, pin: 15, active_low: false }),
};

/// Nordic nRF52840 Dongle (PCA10059) with its stock Open USB bootloader.
/// Not yet tested on hardware.
pub const PCA10059: BoardProfile = BoardProfile {
    name: "pca10059",
    match_board_ids: &["PCA10059"],
    bootloader: Bootloader::NordicOpenDfu { vid: 0x1915, pid: 0x521F, gpregret_magic: 0xB1 },
    app_start: 0x0000_1000,
    app_end: 0x000D_E000,
    key_page: 0x000D_E000,
    // LD2 blue on P0.12 (active low). LD1 green P0.06, LD2 red P0.08 / green P1.09.
    led: Some(Pin { port: 0, pin: 12, active_low: true }),
};

/// makerdiary nRF52840 MDK USB Dongle (also sold as "GeeekPi nRF52840 MDK USB
/// Dongle"), hardware v1.1, with makerdiary's UF2 Bootloader 0.7.1 "nosd"
/// (shipped since July 2023). Not yet tested on hardware.
///
/// From makerdiary's published bootloader image, schematic and docs
/// (github.com/makerdiary/nrf52840-mdk-usb-dongle):
/// - `INFO_UF2.TXT`: `Board-ID: nRF52840-MDK-USB-DONGLE`, drive `UF2BOOT`,
///   USB 2886:F00F. Adafruit's own build for this board says
///   `nRF52840-Dongle-v1`, so both are matched.
/// - No SoftDevice: MBR at 0x0, application at 0x1000, bootloader at 0xF4000.
/// - The key page sits at 0xAC000, like the nice!nano: below the UF2 write
///   limit of every Adafruit-based bootloader version (0xAD000 in 0.6.0,
///   0xEA000 in 0.7.x for the nRF52840), so it is writable whichever
///   bootloader a dongle shipped with.
/// - RGB LED, common anode, active low: green P0.22, red P0.23, blue P0.24.
///   The button is wired to RESET (P0.18): double-tap it for the bootloader.
/// - A 32.768 kHz crystal (Y2) is fitted. On the board tested it runs about
///   120 ppm fast, so the firmware's boot check picks the RC oscillator.
pub const MDK_DONGLE: BoardProfile = BoardProfile {
    name: "mdkdongle",
    match_board_ids: &["nRF52840-MDK-USB-DONGLE", "nRF52840-Dongle-v1"],
    bootloader: Bootloader::AdafruitUf2 { family_id: UF2_FAMILY_NRF52840, gpregret_magic: 0x57 },
    app_start: 0x0000_1000,
    app_end: 0x000A_C000,
    key_page: 0x000A_C000,
    // Blue, like the nice!nano's user LED.
    led: Some(Pin { port: 0, pin: 24, active_low: true }),
};

pub const ALL: &[BoardProfile] = &[NICENANO, PCA10059, MDK_DONGLE];

pub fn by_name(name: &str) -> Option<&'static BoardProfile> {
    ALL.iter().find(|b| b.name == name)
}

pub fn by_board_id(board_id: &str) -> Option<&'static BoardProfile> {
    ALL.iter().find(|b| b.match_board_ids.iter().any(|m| m.eq_ignore_ascii_case(board_id.trim())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_are_sane() {
        for b in ALL {
            assert_eq!(b.app_start % PAGE_SIZE, 0, "{}", b.name);
            assert_eq!(b.key_page % PAGE_SIZE, 0, "{}", b.name);
            assert!(b.app_start < b.app_end && b.app_end <= b.key_page, "{}", b.name);
            assert!(b.key_page + PAGE_SIZE <= FLASH_SIZE, "{}", b.name);
        }
        assert_eq!(by_board_id("nRF52840-nicenano").unwrap().name, "nicenano");
        assert_eq!(by_board_id("nRF52840-MDK-USB-DONGLE").unwrap().name, "mdkdongle");
        assert_eq!(by_board_id("nRF52840-Dongle-v1").unwrap().name, "mdkdongle");
    }
}
