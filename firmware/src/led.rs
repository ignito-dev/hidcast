//! Status LED patterns.
//!
//! | Pattern                         | Meaning                          |
//! |---------------------------------|----------------------------------|
//! | slow blink (0.5 s on / 0.5 off) | running, key page blank/invalid  |
//! | double blink every second       | running, provisioned             |
//! | fast blink (10 Hz)              | identify (2 s)                   |
//!
//! The LED loop also feeds the hardware watchdog, so it runs in `main`.

use embassy_futures::select::{Either, select};
use embassy_nrf::gpio::{AnyPin, Level, Output, OutputDrive};
use embassy_nrf::wdt::WatchdogHandle;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer};

use crate::board::PROFILE;

static IDENTIFY: Signal<CriticalSectionRawMutex, u32> = Signal::new();

/// Blink fast for `ms` milliseconds.
pub fn identify(ms: u32) {
    IDENTIFY.signal(ms);
}

pub struct Led {
    out: Option<Output<'static>>,
    active_low: bool,
}

impl Led {
    pub fn new() -> Self {
        let out = PROFILE.led.map(|p| {
            // SAFETY: the LED pin is used by nothing else; it comes from the
            // board profile so clones only need a profile change.
            let pin = unsafe { AnyPin::steal(p.port * 32 + p.pin) };
            let off = if p.active_low { Level::High } else { Level::Low };
            Output::new(pin, off, OutputDrive::Standard)
        });
        Self { out, active_low: PROFILE.led.map(|p| p.active_low).unwrap_or(false) }
    }

    pub fn set(&mut self, on: bool) {
        if let Some(o) = &mut self.out {
            if on != self.active_low { o.set_high() } else { o.set_low() }
        }
    }
}

const SLOW: &[(bool, u16)] = &[(true, 500), (false, 500)];
const DOUBLE: &[(bool, u16)] = &[(true, 80), (false, 120), (true, 80), (false, 720)];
const FAST: &[(bool, u16)] = &[(true, 50), (false, 50)];

/// Runs forever: plays the status pattern and pets the watchdog each step
/// (every step is far below the 2 s WDT timeout).
pub async fn run(mut led: Led, mut wdt: Option<WatchdogHandle>, provisioned: bool) -> ! {
    let base = if provisioned { DOUBLE } else { SLOW };
    let mut identify_until: Option<Instant> = None;
    loop {
        let pattern = match identify_until {
            Some(t) if Instant::now() < t => FAST,
            _ => {
                identify_until = None;
                base
            }
        };
        for &(on, ms) in pattern {
            if let Some(w) = &mut wdt {
                w.pet();
            }
            led.set(on);
            match select(Timer::after(Duration::from_millis(ms as u64)), IDENTIFY.wait()).await {
                Either::First(()) => {}
                Either::Second(ms) => {
                    identify_until = Some(Instant::now() + Duration::from_millis(ms as u64));
                    break;
                }
            }
        }
    }
}
