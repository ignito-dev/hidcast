//! Board selection. Everything board-specific comes from the shared profile in
//! `hidcast_proto::board`, picked by a cargo feature (build.rs picks the
//! matching memory.x and checks it against the same profile).

use hidcast_proto::board::{self, BoardProfile, Bootloader};

#[cfg(any(
    all(feature = "board-nicenano", feature = "board-pca10059"),
    all(feature = "board-nicenano", feature = "board-mdkdongle"),
    all(feature = "board-pca10059", feature = "board-mdkdongle"),
))]
compile_error!("enable only one board-* feature (use --no-default-features)");

#[cfg(feature = "board-nicenano")]
pub const PROFILE: &BoardProfile = &board::NICENANO;
#[cfg(all(feature = "board-pca10059", not(feature = "board-nicenano")))]
pub const PROFILE: &BoardProfile = &board::PCA10059;
#[cfg(all(feature = "board-mdkdongle", not(any(feature = "board-nicenano", feature = "board-pca10059"))))]
pub const PROFILE: &BoardProfile = &board::MDK_DONGLE;

#[cfg(not(any(feature = "board-nicenano", feature = "board-pca10059", feature = "board-mdkdongle")))]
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

/// nRF52840 POWER.GPREGRET2, used for the panic marker. Bit 0 is left clear
/// (the nRF5 SDK bootloader uses it as "skip CRC").
const POWER_GPREGRET2: *mut u32 = 0x4000_0520 as *mut u32;
/// nRF52840 POWER.RESETREAS (write 1s to clear).
const POWER_RESETREAS: *mut u32 = 0x4000_0400 as *mut u32;
const PANIC_MARK: u32 = 0xA0;

/// Remember that this run is ending in a panic. Safe in the panic handler.
pub fn mark_panic() {
    // SAFETY: fixed, always-present MMIO register on nRF52840.
    unsafe { core::ptr::write_volatile(POWER_GPREGRET2, PANIC_MARK) };
}

/// Read and clear the reset cause. Call once, early in `main`.
pub fn take_reset_info() -> hidcast_proto::usb::ResetInfo {
    // SAFETY: fixed MMIO registers; writing 1s clears RESETREAS bits.
    unsafe {
        let reas = core::ptr::read_volatile(POWER_RESETREAS);
        core::ptr::write_volatile(POWER_RESETREAS, reas);
        let g2 = core::ptr::read_volatile(POWER_GPREGRET2);
        let panic = g2 & 0xF0 == PANIC_MARK;
        if panic {
            core::ptr::write_volatile(POWER_GPREGRET2, g2 & !0xF0);
        }
        hidcast_proto::usb::ResetInfo { resetreas: reas, panic }
    }
}

static RESET_INFO: embassy_sync::blocking_mutex::Mutex<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    core::cell::Cell<hidcast_proto::usb::ResetInfo>,
> = embassy_sync::blocking_mutex::Mutex::new(core::cell::Cell::new(hidcast_proto::usb::ResetInfo {
    resetreas: 0,
    panic: false,
}));

pub fn init_reset_info() {
    let r = take_reset_info();
    RESET_INFO.lock(|c| c.set(r));
}

pub fn reset_info() -> hidcast_proto::usb::ResetInfo {
    RESET_INFO.lock(|c| c.get())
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
