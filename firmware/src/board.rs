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

/// nRF52840 POWER.GPREGRET (retained across soft reset).
const POWER_GPREGRET: *mut u32 = 0x4000_051C as *mut u32;

/// Reboot into the board's bootloader (UF2 drive / Nordic DFU).
/// Safe to call from the panic handler: touches only a few registers.
pub fn reset_to_bootloader() -> ! {
    cortex_m::interrupt::disable();
    match PROFILE.bootloader {
        // Stays in UF2 mode when it finds its magic value in GPREGRET.
        Bootloader::AdafruitUf2 { gpregret_magic, .. } => {
            // SAFETY: fixed, always-present MMIO register on nRF52840.
            unsafe { core::ptr::write_volatile(POWER_GPREGRET, gpregret_magic as u32) };
        }
        // Stays in update mode after a pin reset only: pull the reset pin
        // low through the GPIO the board wires to it.
        Bootloader::NordicOpenDfu { self_reset, .. } => {
            let gpio: usize = if self_reset.port == 0 { 0x5000_0000 } else { 0x5000_0300 };
            const OUTCLR: usize = 0x50C;
            const PIN_CNF: usize = 0x700;
            // Output, input buffer disconnected.
            const OUTPUT: u32 = 0b11;
            // SAFETY: fixed, always-present MMIO registers on nRF52840; the
            // pin is used for nothing else.
            unsafe {
                core::ptr::write_volatile((gpio + OUTCLR) as *mut u32, 1 << self_reset.pin);
                core::ptr::write_volatile((gpio + PIN_CNF + 4 * self_reset.pin as usize) as *mut u32, OUTPUT);
            }
            // The chip is in reset within microseconds. If it isn't, the
            // board lacks the wire: restart the firmware then, so it doesn't
            // hang here.
            cortex_m::asm::delay(64_000_000 / 100);
        }
    }
    cortex_m::peripheral::SCB::sys_reset()
}

/// The update window: a press of the reset button (or a short of the reset
/// pad) restarts the firmware, and a second one within a few seconds starts
/// the bootloader instead. The LED shows the window (`led.rs`).
///
/// The bootloader has a double reset of its own, but its window is 0.5 s and
/// it gives no sign: hard to hit on a button, harder on a pad.
///
/// Whoever can press the button can also open the case, so this gives away
/// nothing that physical access doesn't already (the bootloader shows the
/// flash, key page included, to the computer the board is plugged into).
/// Nothing on USB or Bluetooth can cause a pin reset, except, on a board
/// that reaches its bootloader that way, [`reset_to_bootloader`] itself.
///
/// A board with the Nordic Open bootloader never gets here after a press:
/// that bootloader takes every pin reset for itself and stays in update
/// mode, so there one press is enough.
///
/// The mark has to survive a pin reset, which clears GPREGRET but not RAM.
/// It lives in the first word of our RAM, which every `memory.x` keeps out
/// of the linker's RAM region, so nothing else of ours is ever there. The
/// MBR uses only the 8 bytes below it, and the Adafruit bootloader, which
/// runs between the two resets, only RAM from 0x2000_7F7C up.
pub mod update_window {
    use hidcast_proto::usb::ResetInfo;

    const MARK: *mut u32 = 0x2000_0008 as *mut u32;
    /// "Reset by the pin a moment ago." Any other value means no.
    const ARMED: u32 = 0x5550_4421;

    /// Call once at boot, with the reset cause. Returns whether the window
    /// is now open; doesn't return if this was the second press.
    pub fn open(info: ResetInfo) -> bool {
        // SAFETY: a word of RAM reserved for this in memory.x.
        let was_armed = unsafe { core::ptr::read_volatile(MARK) } == ARMED;
        // Whatever comes next, a later reset must find it clear: a crash or
        // a watchdog reset inside the window must not count as a press.
        unsafe { core::ptr::write_volatile(MARK, 0) };
        if info.resetreas & ResetInfo::RESETPIN == 0 {
            return false;
        }
        if was_armed {
            super::reset_to_bootloader()
        }
        unsafe { core::ptr::write_volatile(MARK, ARMED) };
        true
    }

    /// The window is over: the next press is a first press again.
    pub fn close() {
        // SAFETY: as above.
        unsafe { core::ptr::write_volatile(MARK, 0) };
    }
}

/// See [`update_window`].
pub fn close_update_window() {
    update_window::close()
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
