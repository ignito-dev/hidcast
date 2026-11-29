//! Board selection. Everything board-specific comes from the shared profile in
//! `hidcast_proto::board`, picked by a cargo feature (build.rs picks the
//! matching memory.x and checks it against the same profile).

use hidcast_proto::board::{self, BoardProfile, Bootloader};

#[cfg(all(feature = "board-nicenano", feature = "board-pca10059"))]
compile_error!("enable only one board-* feature (use --no-default-features)");

#[cfg(feature = "board-nicenano")]
pub const PROFILE: &BoardProfile = &board::NICENANO;
#[cfg(all(feature = "board-pca10059", not(feature = "board-nicenano")))]
pub const PROFILE: &BoardProfile = &board::PCA10059;

#[cfg(not(any(feature = "board-nicenano", feature = "board-pca10059")))]
compile_error!("enable one board-* feature");

/// GPREGRET value that makes this board's bootloader stay in DFU/UF2 mode.
pub const fn bootloader_magic() -> u8 {
    match PROFILE.bootloader {
        Bootloader::AdafruitUf2 { gpregret_magic, .. } => gpregret_magic,
        Bootloader::NordicOpenDfu { gpregret_magic, .. } => gpregret_magic,
    }
}

/// nRF52840 POWER.GPREGRET (retained across soft reset).
const POWER_GPREGRET: *mut u32 = 0x4000_051C as *mut u32;

/// Reboot into the board's bootloader (UF2 drive / Nordic DFU).
/// Safe to call from the panic handler: touches only two registers.
pub fn reset_to_bootloader() -> ! {
    cortex_m::interrupt::disable();
    // SAFETY: fixed, always-present MMIO register on nRF52840.
    unsafe { core::ptr::write_volatile(POWER_GPREGRET, bootloader_magic() as u32) };
    cortex_m::peripheral::SCB::sys_reset()
}

/// Plain reboot into the application.
#[allow(dead_code)]
pub fn reset() -> ! {
    cortex_m::interrupt::disable();
    // Make sure a stale magic doesn't send us to the bootloader.
    // SAFETY: as above.
    unsafe { core::ptr::write_volatile(POWER_GPREGRET, 0) };
    cortex_m::peripheral::SCB::sys_reset()
}

/// 64-bit FICR DEVICEID, used as the USB serial number.
pub fn device_id() -> u64 {
    // SAFETY: FICR is read-only factory memory, always mapped.
    unsafe {
        let lo = core::ptr::read_volatile(0x1000_0060 as *const u32) as u64;
        let hi = core::ptr::read_volatile(0x1000_0064 as *const u32) as u64;
        (hi << 32) | lo
    }
}
