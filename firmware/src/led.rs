//! Status LED patterns.
//!
//! | Pattern                            | Meaning                                  |
//! |------------------------------------|------------------------------------------|
//! | slow blink (0.5 s on / 0.5 s off)  | key page blank/invalid (unprovisioned)   |
//! | short blip every 2 s               | provisioned, BLE advertising             |
//! | double blink every second          | provisioned, BLE idle/unavailable, or a  |
//! |                                    | central is connected but no session yet  |
//! | on, with a short off-blink every 2 s | session active                         |
//! | fast blink (10 Hz)                 | identify (2 s); 0.3 s burst = auth fail  |
//!
//! The LED loop also feeds the hardware watchdog, so it runs in `main`.

use core::sync::atomic::{AtomicU8, Ordering};

use embassy_futures::select::{Either3, select3};
use embassy_nrf::gpio::{AnyPin, Level, Output, OutputDrive};
use embassy_nrf::wdt::WatchdogHandle;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer};

use crate::board::PROFILE;

static IDENTIFY: Signal<CriticalSectionRawMutex, u32> = Signal::new();
static STATE_CHANGED: Signal<CriticalSectionRawMutex, ()> = Signal::new();
static LINK: AtomicU8 = AtomicU8::new(Link::Idle as u8);

/// BLE link state shown on the LED (provisioned receivers only).
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Link {
    /// BLE not running (yet), or failed to start.
    Idle = 0,
    Advertising = 1,
    /// A central is connected; no authenticated session yet.
    Connected = 2,
    SessionActive = 3,
}

impl Link {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Link::Advertising,
            2 => Link::Connected,
            3 => Link::SessionActive,
            _ => Link::Idle,
        }
    }
}

/// Blink fast for `ms` milliseconds.
pub fn identify(ms: u32) {
    IDENTIFY.signal(ms);
}

/// Short fast burst: a handshake or frame failed authentication.
pub fn auth_failure() {
    identify(300);
}

pub fn set_link(l: Link) {
    if LINK.swap(l as u8, Ordering::Relaxed) != l as u8 {
        STATE_CHANGED.signal(());
    }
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
/// Steps stay well below the 2 s watchdog timeout (it is petted per step).
const ADVERTISING: &[(bool, u16)] = &[(true, 100), (false, 950), (false, 950)];
const ACTIVE: &[(bool, u16)] = &[(true, 950), (true, 950), (false, 100)];

fn base_pattern(provisioned: bool) -> &'static [(bool, u16)] {
    if !provisioned {
        return SLOW;
    }
    match Link::from_u8(LINK.load(Ordering::Relaxed)) {
        Link::Idle | Link::Connected => DOUBLE,
        Link::Advertising => ADVERTISING,
        Link::SessionActive => ACTIVE,
    }
}

/// Runs forever: plays the status pattern and pets the watchdog each step
/// (every step is far below the 2 s WDT timeout).
pub async fn run(mut led: Led, mut wdt: Option<WatchdogHandle>, provisioned: bool) -> ! {
    let mut identify_until: Option<Instant> = None;
    loop {
        let pattern = match identify_until {
            Some(t) if Instant::now() < t => FAST,
            _ => {
                identify_until = None;
                base_pattern(provisioned)
            }
        };
        for &(on, ms) in pattern {
            if let Some(w) = &mut wdt {
                w.pet();
            }
            led.set(on);
            match select3(Timer::after(Duration::from_millis(ms as u64)), IDENTIFY.wait(), STATE_CHANGED.wait()).await
            {
                Either3::First(()) => {}
                Either3::Second(ms) => {
                    identify_until = Some(Instant::now() + Duration::from_millis(ms as u64));
                    break;
                }
                // Restart with the new pattern (unless identifying).
                Either3::Third(()) => break,
            }
        }
    }
}
