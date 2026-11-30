//! Low-frequency clock (32.768 kHz) selection: the crystal when the board has
//! one, else the calibrated internal RC oscillator.
//!
//! Bluetooth timing runs off this clock. The crystal is about ±50 ppm; the RC
//! oscillator is ±500 ppm even when calibrated, the worst the Bluetooth spec
//! allows, which strict centrals may not tolerate well. Most nRF52840 boards
//! fit the crystal (nice!nano and the "SuperMini" clones put it on
//! P0.00/P0.01), but not every clone does, and with the crystal selected but
//! missing, the clock never starts and the firmware would hang at boot.
//!
//! So [`choose`] probes it once at boot, before `embassy_nrf::init` and the
//! MPSL touch the CLOCK peripheral:
//! 1. start the LFCLK from the crystal and wait up to [`PROBE_MS`] for
//!    `LFCLKSTARTED` (a fitted crystal starts in about 0.25 s);
//! 2. if it started, check it really ticks at 32.768 kHz: count 1024 RTC2
//!    ticks against the CPU's cycle counter (HFINT, accurate to a few %), so
//!    a floating XL1 pin picking up noise can't pass;
//! 3. check it is accurate: start the 32 MHz crystal and time 8192 ticks
//!    (0.25 s) of the 32.768 kHz one against it with the cycle counter. Some
//!    boards fit a 32.768 kHz crystal that runs well over 100 ppm off (wrong
//!    load capacitors, for example), though the Bluetooth controller is told
//!    it is good to ±50 ppm. Further off than [`LF_CRYSTAL_MAX_PPM`], the RC
//!    oscillator is used instead: it is calibrated against the 32 MHz
//!    crystal and declared as ±500 ppm, so the controller allows for it;
//! 4. stop both clocks again and leave LFCLKSRC at RC; `embassy_nrf::init`
//!    and the MPSL then start the LFCLK from the chosen source.
//!
//! This takes about half a second at boot. Features: `lfxo` forces the
//! crystal (no checks, no boot delay), `lfrc` forces RC (to compare the
//! two).

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering};

use core::sync::atomic::AtomicI32;

use cortex_m::peripheral::DWT;
use hidcast_proto::usb::{LfClock, LF_CRYSTAL_MAX_PPM};

#[cfg(all(feature = "lfxo", feature = "lfrc"))]
compile_error!("features `lfxo` and `lfrc` contradict each other");

/// How long to wait for the crystal to start.
const PROBE_MS: u32 = 750;

/// The CPU runs from HFINT at 64 MHz until the MPSL starts the HFXO.
const CYCLES_PER_MS: u32 = 64_000;
/// RTC ticks counted to check the crystal's frequency (31.25 ms).
const CHECK_TICKS: u32 = 1024;
/// CPU cycles that `CHECK_TICKS` should take at 32.768 kHz.
const CHECK_CYCLES: u32 = CHECK_TICKS * (64_000_000 / 32_768);
/// RTC ticks timed against the 32 MHz crystal for the accuracy check
/// (0.25 s: the edge-polling jitter is then a few ppm).
const ACCURACY_TICKS: u32 = 8192;
/// CPU cycles `ACCURACY_TICKS` take when both crystals are exact.
const ACCURACY_CYCLES: i64 = ACCURACY_TICKS as i64 * 64_000_000 / 32_768;

// nRF52840 CLOCK.
const CLOCK: usize = 0x4000_0000;
const TASKS_HFCLKSTART: usize = CLOCK;
const TASKS_HFCLKSTOP: usize = CLOCK + 0x004;
const EVENTS_HFCLKSTARTED: usize = CLOCK + 0x100;
const TASKS_LFCLKSTART: usize = CLOCK + 0x008;
const TASKS_LFCLKSTOP: usize = CLOCK + 0x00C;
const EVENTS_LFCLKSTARTED: usize = CLOCK + 0x104;
const LFCLKSTAT: usize = CLOCK + 0x418;
const LFCLKSTAT_RUNNING: u32 = 1 << 16;
const LFCLKSRC: usize = CLOCK + 0x518;
const SRC_RC: u32 = 0;
const SRC_XTAL: u32 = 1;

// RTC2: unused by embassy (time driver: RTC1) and the MPSL (RTC0).
const RTC2: usize = 0x4002_4000;
const RTC2_TASKS_START: usize = RTC2;
const RTC2_TASKS_STOP: usize = RTC2 + 0x004;
const RTC2_TASKS_CLEAR: usize = RTC2 + 0x008;
const RTC2_COUNTER: usize = RTC2 + 0x504;
const RTC2_PRESCALER: usize = RTC2 + 0x508;

// WDT: may already be running from the last boot (2 s timeout).
const WDT_RUNSTATUS: usize = 0x4001_0400;
const WDT_RR0: usize = 0x4001_0600;
const WDT_RELOAD: u32 = 0x6E52_4635;

static CRYSTAL: AtomicBool = AtomicBool::new(false);
/// The crystal's error against the 32 MHz crystal, or `NOT_MEASURED`.
static CRYSTAL_PPM: AtomicI32 = AtomicI32::new(NOT_MEASURED);
const NOT_MEASURED: i32 = i32::MIN;

fn rd(addr: usize) -> u32 {
    // SAFETY: fixed, always-present nRF52840 MMIO registers.
    unsafe { read_volatile(addr as *const u32) }
}

fn wr(addr: usize, v: u32) {
    // SAFETY: as above. Only called before embassy/MPSL own these peripherals.
    unsafe { write_volatile(addr as *mut u32, v) }
}

/// Pick the LFCLK source. Call once, early in `main`, before
/// `embassy_nrf::init`.
pub fn choose() -> LfClock {
    let crystal = if cfg!(feature = "lfxo") {
        true
    } else if cfg!(feature = "lfrc") {
        false
    } else {
        crystal_works()
    };
    CRYSTAL.store(crystal, Ordering::Relaxed);
    chosen()
}

/// What [`choose`] picked (reported in `DeviceInfo`).
pub fn chosen() -> LfClock {
    if CRYSTAL.load(Ordering::Relaxed) { LfClock::Crystal } else { LfClock::Rc }
}

/// How far the 32.768 kHz crystal ran from the 32 MHz one at boot, in ppm
/// (reported in `DeviceInfo`); `None` if it wasn't measured.
pub fn crystal_ppm() -> Option<i16> {
    match CRYSTAL_PPM.load(Ordering::Relaxed) {
        NOT_MEASURED => None,
        p => Some(p.clamp(i16::MIN as i32, i16::MAX as i32) as i16),
    }
}

fn crystal_works() -> bool {
    // SAFETY: only the cycle counter is touched, before anything else uses
    // the core peripherals.
    let mut cp = unsafe { cortex_m::Peripherals::steal() };
    cp.DCB.enable_trace();
    cp.DWT.enable_cycle_counter();

    stop_lfclk();
    wr(EVENTS_LFCLKSTARTED, 0);
    wr(LFCLKSRC, SRC_XTAL);
    wr(TASKS_LFCLKSTART, 1);
    let started = wait_until(PROBE_MS, || rd(EVENTS_LFCLKSTARTED) != 0);
    let mut ok = started && ticks_at_32k();
    if ok && let Some(ppm) = ppm_against_hfxo() {
        CRYSTAL_PPM.store(ppm, Ordering::Relaxed);
        ok = ppm.unsigned_abs() <= LF_CRYSTAL_MAX_PPM as u32;
    }

    stop_lfclk();
    wr(EVENTS_LFCLKSTARTED, 0);
    wr(LFCLKSRC, SRC_RC);
    ok
}

/// Count `CHECK_TICKS` RTC2 ticks and compare with the CPU cycle counter.
fn ticks_at_32k() -> bool {
    wr(RTC2_PRESCALER, 0);
    wr(RTC2_TASKS_CLEAR, 1);
    wr(RTC2_TASKS_START, 1);
    let c0 = rd(RTC2_COUNTER);
    // Align to a tick edge first.
    let ticking = wait_until(5, || rd(RTC2_COUNTER) != c0);
    let mut ok = false;
    if ticking {
        let c1 = rd(RTC2_COUNTER);
        let t0 = DWT::cycle_count();
        let done = wait_until(100, || rd(RTC2_COUNTER).wrapping_sub(c1) & 0x00FF_FFFF >= CHECK_TICKS);
        let cycles = DWT::cycle_count().wrapping_sub(t0);
        // HFINT is within a few % of 64 MHz; noise on a floating pin is
        // nowhere near 32.768 kHz.
        ok = done && (CHECK_CYCLES / 100 * 85..=CHECK_CYCLES / 100 * 115).contains(&cycles);
    }
    wr(RTC2_TASKS_STOP, 1);
    wr(RTC2_TASKS_CLEAR, 1);
    ok
}

/// Time `ACCURACY_TICKS` of the running LFCLK against the 32 MHz crystal:
/// its error in ppm (positive = fast), or `None` if the HFXO didn't start.
fn ppm_against_hfxo() -> Option<i32> {
    wr(EVENTS_HFCLKSTARTED, 0);
    wr(TASKS_HFCLKSTART, 1);
    // The CPU runs from the crystal once it has started (about 0.4 ms).
    let hf = wait_until(10, || rd(EVENTS_HFCLKSTARTED) != 0);
    let mut ppm = None;
    if hf {
        wr(RTC2_PRESCALER, 0);
        wr(RTC2_TASKS_CLEAR, 1);
        wr(RTC2_TASKS_START, 1);
        let c0 = rd(RTC2_COUNTER);
        // Start on a tick edge, and end on one.
        if wait_until(5, || rd(RTC2_COUNTER) != c0) {
            let c1 = rd(RTC2_COUNTER);
            let t0 = DWT::cycle_count();
            let done = wait_until(400, || rd(RTC2_COUNTER).wrapping_sub(c1) & 0x00FF_FFFF >= ACCURACY_TICKS);
            let cycles = i64::from(DWT::cycle_count().wrapping_sub(t0));
            if done && cycles > 0 {
                // Fewer cycles than expected: the 32.768 kHz crystal is fast.
                ppm = Some(((ACCURACY_CYCLES - cycles) * 1_000_000 / cycles) as i32);
            }
        }
        wr(RTC2_TASKS_STOP, 1);
        wr(RTC2_TASKS_CLEAR, 1);
    }
    wr(TASKS_HFCLKSTOP, 1);
    ppm
}

fn stop_lfclk() {
    wr(TASKS_LFCLKSTOP, 1);
    wait_until(10, || rd(LFCLKSTAT) & LFCLKSTAT_RUNNING == 0);
}

/// Busy-wait up to `ms` for `done`, feeding a running watchdog meanwhile.
fn wait_until(ms: u32, mut done: impl FnMut() -> bool) -> bool {
    let start = DWT::cycle_count();
    loop {
        if done() {
            return true;
        }
        feed_watchdog();
        if DWT::cycle_count().wrapping_sub(start) >= ms * CYCLES_PER_MS {
            return false;
        }
    }
}

/// Reload every RR register; ones the running config doesn't enable ignore it.
fn feed_watchdog() {
    if rd(WDT_RUNSTATUS) & 1 != 0 {
        for n in 0..8 {
            wr(WDT_RR0 + 4 * n, WDT_RELOAD);
        }
    }
}
