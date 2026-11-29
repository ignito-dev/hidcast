//! Hardware RNG shared by the SoftDevice Controller and the link session.
//!
//! The nRF52840 RNG is a true RNG (thermal noise); bias correction (DERCEN)
//! is enabled so every byte is usable as key material. The peripheral runs
//! continuously and each consumer takes whole bytes off `VALUE`.
//!
//! Two consumers share it:
//! - the SDC's `rand_poll` callback. Per `sdc_soc.h` it "will be executed in
//!   the same context as `mpsl_low_priority_process`", and nrf-mpsl 0.4 calls
//!   that only from `MultiprotocolServiceLayer::run()` (our MPSL task, thread
//!   mode); the EGU0_SWI0 handler just wakes that task. nrf-sdc 0.4 registers
//!   only `rand_poll` (the old ISR-context `rand_prio_*_get` callbacks were
//!   removed from the SDC), and HCI commands run in the calling task. So
//!   today it never runs in interrupt context;
//! - the BLE session task drawing handshake nonces, salts and addresses, also
//!   in thread mode, yielding only *between* bytes.
//!
//! Defence in depth anyway: each byte is taken inside a critical section
//! (nrf-mpsl's, which masks everything but the MPSL's own high-priority
//! IRQs), so "read VALUE, clear VALRDY" stays atomic even if a future SDC
//! version called `rand_poll` from an interrupt. No byte is ever handed out
//! twice: one that lands between the read and the clear is dropped.

use embassy_nrf::Peri;
use embassy_nrf::pac;
use embassy_nrf::peripherals::RNG;

/// Zero-sized handle; owning one proves the RNG was started.
pub struct HwRng {
    _p: Peri<'static, RNG>,
}

fn try_byte() -> Option<u8> {
    critical_section::with(|_| {
        let r = pac::RNG;
        if r.events_valrdy().read() == 0 {
            return None;
        }
        let v = r.value().read().value();
        r.events_valrdy().write_value(0);
        Some(v)
    })
}

impl HwRng {
    pub fn new(p: Peri<'static, RNG>) -> Self {
        let r = pac::RNG;
        r.tasks_stop().write_value(1);
        r.config().write(|w| w.set_dercen(true));
        r.events_valrdy().write_value(0);
        r.tasks_start().write_value(1);
        Self { _p: p }
    }

    /// Busy-waits for each byte (~0.1 ms per byte with bias correction).
    /// For the SDC callback; firmware code uses [`fill`].
    pub fn blocking_fill(dest: &mut [u8]) {
        for b in dest {
            *b = loop {
                if let Some(v) = try_byte() {
                    break v;
                }
            };
        }
    }
}

/// Fill `dest`, yielding to the executor while waiting for each byte so
/// USB tasks keep running during a 32-byte nonce draw.
pub async fn fill(dest: &mut [u8]) {
    for b in dest {
        *b = loop {
            if let Some(v) = try_byte() {
                break v;
            }
            embassy_futures::yield_now().await;
        };
    }
}

impl rand_core::RngCore for HwRng {
    fn next_u32(&mut self) -> u32 {
        let mut b = [0u8; 4];
        Self::blocking_fill(&mut b);
        u32::from_le_bytes(b)
    }

    fn next_u64(&mut self) -> u64 {
        let mut b = [0u8; 8];
        Self::blocking_fill(&mut b);
        u64::from_le_bytes(b)
    }

    fn fill_bytes(&mut self, dest: &mut [u8]) {
        Self::blocking_fill(dest)
    }
}

impl rand_core::CryptoRng for HwRng {}
