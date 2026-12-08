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
    NordicOpenDfu {
        vid: u16,
        pid: u16,
        /// A GPIO the board wires to the chip's reset pin. This bootloader
        /// stays in update mode after a pin reset and after nothing else
        /// (it ignores GPREGRET), so the firmware reaches it by pulling its
        /// own reset pin low through this one.
        self_reset: Pin,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pin {
    pub port: u8,
    pub pin: u8,
    pub active_low: bool,
}

/// The three pins of one RGB LED.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RgbLed {
    pub red: Pin,
    pub green: Pin,
    pub blue: Pin,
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
    /// A single status LED, used when there is no [`Self::rgb_led`].
    pub led: Option<Pin>,
    /// An RGB status LED: the firmware shows its state in colour.
    pub rgb_led: Option<RgbLed>,
    /// What a person presses to reset the board. The firmware opens its
    /// update window after a pin reset on every board; this is how to tell
    /// the user to cause one.
    pub reset: ResetControl,
}

/// How a person resets a board by hand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetControl {
    /// A push button wired to the chip's reset pin.
    Button,
    /// No button: a reset pad that has to be shorted to ground.
    Pads,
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
    // The user LED on P0.15 (active high): blue on a nice!nano v2, red on the
    // SuperMini clones, whose blue LED is the battery charger's.
    led: Some(Pin { port: 0, pin: 15, active_low: false }),
    rgb_led: None,
    reset: ResetControl::Pads,
};

/// Nordic nRF52840 Dongle (PCA10059) and its clones, with Nordic's Open USB
/// bootloader. Tested on a clone, the Holyiot-24031, set up from macOS; a
/// PCA10059 itself has not been tried.
///
/// The Holyiot-24031 as it arrives (read from its bootloader over DFU):
/// - nRF52840 (variant AAD0), USB 1915:C00A "nRF52 Connectivity": Nordic's
///   `ble-connectivity 0.1.0` at 0x23000 on an S132 5.0.0 SoftDevice at
///   0x1000. Both are overwritten by the first set-up: our init packet asks
///   for no SoftDevice, and the bootloader then writes from 0x1000.
/// - Bootloader at 0xE0000, "Open DFU Bootloader", USB 1915:521F, a serial
///   port. It takes commands only: it can't be asked for the flash, so the
///   key can't be read back from it the way a UF2 drive shows it.
/// - Its button is the chip's reset pin, and this bootloader stays in update
///   mode after every pin reset: one press, a breathing red light, until it
///   is unplugged or told to abort (it had not timed out after three
///   minutes). P0.19 is wired to the reset pin so that firmware can press
///   the button itself.
/// - Its light is on the PCA10059's pins, all active low: P0.08 red, P1.09
///   green and P0.12 blue (LD2 there, the one used), and green again on
///   P0.06 (LD1 there, unused).
/// - Both crystals are fitted. On the board tested the 32 MHz one runs about
///   20 ppm fast and the 32.768 kHz one about 100 ppm fast.
///
/// A DFU transfer is one image from `app_start` through the key page, and
/// the bootloader erases and writes all of it, about 0.2 s a page. So the
/// key page sits straight after the room kept for the application. It can
/// move when the firmware outgrows that: every write over DFU sends the key
/// again. The bootloader refuses an image that reaches into the three pages
/// below itself (from 0xDD000).
pub const PCA10059: BoardProfile = BoardProfile {
    name: "pca10059",
    match_board_ids: &["PCA10059"],
    bootloader: Bootloader::NordicOpenDfu {
        vid: 0x1915,
        pid: 0x521F,
        self_reset: Pin { port: 0, pin: 19, active_low: true },
    },
    app_start: 0x0000_1000,
    app_end: 0x0004_0000,
    key_page: 0x0004_0000,
    // LD1, green (unused: the RGB LED is).
    led: Some(Pin { port: 0, pin: 6, active_low: true }),
    // LD2.
    rgb_led: Some(RgbLed {
        red: Pin { port: 0, pin: 8, active_low: true },
        green: Pin { port: 1, pin: 9, active_low: true },
        blue: Pin { port: 0, pin: 12, active_low: true },
    }),
    // The button on the end (SW2 on a PCA10059).
    reset: ResetControl::Button,
};

/// makerdiary nRF52840 MDK USB Dongle (also sold as "GeeekPi nRF52840 MDK USB
/// Dongle"), hardware v1.1, with makerdiary's UF2 Bootloader 0.7.1 "nosd"
/// (shipped since July 2023). Tested: set up from macOS and Windows.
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
/// - The button is on P0.18, the chip's reset pin. As shipped it is a plain
///   input and the bootloader starts when it is held while plugging in. The
///   firmware's first boot makes P0.18 the reset pin for good (embassy-nrf
///   writes UICR PSELRESET), and from then on the button resets the chip:
///   holding it while plugging in no longer reaches the bootloader. Two
///   presses do: within 0.5 s (the bootloader's own double reset), or within
///   the firmware's 3 s update window (firmware 0.2.5).
/// - A 32.768 kHz crystal (Y2) is fitted. On the board tested it runs about
///   120 ppm fast, so the firmware's boot check picks the RC oscillator.
pub const MDK_DONGLE: BoardProfile = BoardProfile {
    name: "mdkdongle",
    match_board_ids: &["nRF52840-MDK-USB-DONGLE", "nRF52840-Dongle-v1"],
    bootloader: Bootloader::AdafruitUf2 { family_id: UF2_FAMILY_NRF52840, gpregret_magic: 0x57 },
    app_start: 0x0000_1000,
    app_end: 0x000A_C000,
    key_page: 0x000A_C000,
    // Blue, like the nice!nano's user LED (unused: the RGB LED is).
    led: Some(Pin { port: 0, pin: 24, active_low: true }),
    rgb_led: Some(RgbLed {
        red: Pin { port: 0, pin: 23, active_low: true },
        green: Pin { port: 0, pin: 22, active_low: true },
        blue: Pin { port: 0, pin: 24, active_low: true },
    }),
    reset: ResetControl::Button,
};

/// Every board the firmware builds for.
pub const ALL: &[BoardProfile] = &[NICENANO, PCA10059, MDK_DONGLE];

/// The boards HIDCast supports: the app bundles firmware for these and sets
/// up only these. The MDK dongle is tested end to end from macOS and Windows
/// hosts; the PCA10059 profile on a Holyiot-24031 from macOS so far. The
/// nice!nano clone tested can't be found by a Windows host (its radio is off
/// frequency).
pub const SUPPORTED: &[BoardProfile] = &[MDK_DONGLE, PCA10059];

/// Is `name` a board in [`SUPPORTED`]?
pub fn is_supported(name: &str) -> bool {
    SUPPORTED.iter().any(|b| b.name == name)
}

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

    #[test]
    fn supported_boards_are_known() {
        for b in SUPPORTED {
            assert_eq!(by_name(b.name), Some(b), "{}", b.name);
            assert!(is_supported(b.name));
        }
        assert!(is_supported("mdkdongle"));
        assert!(is_supported("pca10059"));
        assert!(!is_supported("nicenano"));
        assert!(!is_supported("nope"));
    }

    #[test]
    fn an_rgb_led_has_one_polarity() {
        // The firmware drives the three channels with one polarity.
        for b in ALL {
            if let Some(l) = b.rgb_led {
                assert!(l.red.active_low == l.green.active_low && l.green.active_low == l.blue.active_low, "{}", b.name);
            }
        }
    }
}
