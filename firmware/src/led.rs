//! The status LED.
//!
//! A board with an RGB LED (the MDK dongle) breathes in a colour per state:
//!
//! | Colour, motion              | Meaning                                         |
//! |-----------------------------|-------------------------------------------------|
//! | red, slow breathing         | not set up (no key)                             |
//! | amber, slow breathing       | set up, waiting for the app                     |
//! | cyan, quick breathing       | the app is connecting (no session yet)          |
//! | green, slow breathing       | linked to the app                               |
//! | blue, slow breathing        | the app is controlling the target computer      |
//! | a short flicker             | a key press or release arrived from the app     |
//! |                             | (like the data light on a serial adapter)       |
//! | red, quick breathing        | Bluetooth did not start                         |
//! | magenta, quick breathing    | the button was pressed: press it again within   |
//! |                             | 3 s for update mode (see `board::update_window`)|
//! | white, fast blink (2 s)     | identify                                        |
//! | red, fast blink (0.3 s)     | a connection was refused (failed authentication)|
//!
//! The app's window draws its line in the same colours: red for a dongle
//! with no key (or not this computer's), amber for one plugged in and
//! waiting, green when linked, blue while controlling.
//!
//! Every colour is much dimmer while the computer it is plugged into is
//! asleep or hasn't started USB.
//!
//! A board with one LED blinks patterns instead:
//!
//! | Pattern                            | Meaning                                  |
//! |------------------------------------|------------------------------------------|
//! | slow blink (0.5 s on / 0.5 s off)  | key page blank/invalid (unprovisioned)   |
//! | short blip every 2 s               | provisioned, BLE advertising             |
//! | double blink every second          | provisioned, BLE idle/unavailable, or a  |
//! |                                    | central is connected but no session yet  |
//! | on, with a short off-blink every 2 s | session active                         |
//! | fast blink (10 Hz)                 | identify (2 s); 0.3 s burst = auth fail; |
//! |                                    | 3 s = the update window                  |
//!
//! The LED loop also feeds the hardware watchdog, so it runs in `main`.

use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use embassy_futures::select::{Either, Either3, select, select3};
use embassy_nrf::Peri;
use embassy_nrf::gpio::{AnyPin, Level, Output, OutputDrive};
use embassy_nrf::peripherals::PWM0;
use embassy_nrf::pwm::{DutyCycle, Prescaler, SimpleConfig, SimplePwm};
use embassy_nrf::wdt::WatchdogHandle;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer};
use hidcast_proto::board::Pin;

use crate::board::{self, PROFILE};

/// A short fast blink asked for by another task.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Flash {
    Identify,
    /// A handshake or frame failed authentication.
    Refused,
}

static FLASH: Signal<CriticalSectionRawMutex, (Flash, u32)> = Signal::new();
static STATE_CHANGED: Signal<CriticalSectionRawMutex, ()> = Signal::new();
static LINK: AtomicU8 = AtomicU8::new(Link::Idle as u8);
/// The app said its keyboard and mouse control the target now
/// (`HostMsg::Controlling`). Only means something in a session.
static CONTROLLED: AtomicBool = AtomicBool::new(false);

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
    FLASH.signal((Flash::Identify, ms));
}

/// Short fast burst: a handshake or frame failed authentication.
pub fn auth_failure() {
    FLASH.signal((Flash::Refused, 300));
}

/// The link as the light shows it (for USB `GET_LINK`).
pub fn link() -> Link {
    Link::from_u8(LINK.load(Ordering::Relaxed))
}

pub fn set_link(l: Link) {
    // A new session starts out not controlled, whatever the last one was.
    if l != Link::SessionActive {
        CONTROLLED.store(false, Ordering::Relaxed);
    }
    if LINK.swap(l as u8, Ordering::Relaxed) != l as u8 {
        STATE_CHANGED.signal(());
    }
}

/// Frames left of the flicker for a key that arrived ([`key_activity`]).
static FLICKER: AtomicU8 = AtomicU8::new(0);
/// How long one key's flicker lasts, in [`FRAME`]s (40 ms).
const FLICKER_FRAMES: u8 = 2;

/// A key press or release arrived from the app: flicker, like the data
/// light on a serial adapter. Keys that follow each other closely run into
/// one flicker.
pub fn key_activity() {
    FLICKER.store(FLICKER_FRAMES, Ordering::Relaxed);
}

/// The app is controlling the target computer (blue), or stopped (green).
pub fn set_controlled(on: bool) {
    if CONTROLLED.swap(on, Ordering::Relaxed) != on {
        STATE_CHANGED.signal(());
    }
}

/// How long the LED shows the update window (and the window stays open)
/// after a press of the reset button.
const UPDATE_WINDOW: Duration = Duration::from_secs(3);

enum Hw {
    None,
    Single { out: Output<'static>, active_low: bool },
    Rgb { pwm: SimplePwm<'static>, active_low: bool },
}

pub struct Led(Hw);

/// PWM counter top: 4 MHz / 1000 = 4 kHz, far above what the eye sees, and
/// a duty update waits at most one period (250 µs).
const PWM_TOP: u16 = 1000;
/// Peak on-time of a full-scale colour channel, of [`PWM_TOP`]. The LED is
/// bright; this is plenty on a desk.
const PEAK: u32 = 400;
/// Brightness, of 255, while the target computer is asleep or not there.
const DIM: u32 = 40;

impl Led {
    /// `pwm`: drives an RGB LED; unused on a board with a single LED.
    pub fn new(pwm: Peri<'static, PWM0>) -> Self {
        // SAFETY (all `steal`s): the LED pins are used by nothing else; they
        // come from the board profile so clones only need a profile change.
        let pin = |p: Pin| unsafe { AnyPin::steal(p.port * 32 + p.pin) };
        if let Some(rgb) = PROFILE.rgb_led {
            // One polarity for the whole LED (a common anode or cathode).
            let active_low = rgb.red.active_low;
            let off = if active_low { Level::High } else { Level::Low };
            let mut config = SimpleConfig::default();
            config.max_duty = PWM_TOP;
            config.prescaler = Prescaler::Div4;
            config.ch0_idle_level = off;
            config.ch1_idle_level = off;
            config.ch2_idle_level = off;
            let pwm = SimplePwm::new_3ch(pwm, pin(rgb.red), pin(rgb.green), pin(rgb.blue), &config);
            let mut led = Led(Hw::Rgb { pwm, active_low });
            led.set_rgb([0, 0, 0], 0, 255);
            return led;
        }
        match PROFILE.led {
            Some(p) => {
                let off = if p.active_low { Level::High } else { Level::Low };
                Led(Hw::Single { out: Output::new(pin(p), off, OutputDrive::Standard), active_low: p.active_low })
            }
            None => Led(Hw::None),
        }
    }

    fn set(&mut self, on: bool) {
        if let Hw::Single { out, active_low } = &mut self.0 {
            if on != *active_low { out.set_high() } else { out.set_low() }
        }
    }

    /// `colour` scaled by `level` and `dim` (both of 255).
    fn set_rgb(&mut self, colour: [u8; 3], level: u32, dim: u32) {
        let Hw::Rgb { pwm, active_low } = &mut self.0 else { return };
        let mut duty = [DutyCycle::normal(0); 4];
        for (d, c) in duty.iter_mut().zip(colour) {
            let on = (c as u64 * level as u64 * dim as u64 * PEAK as u64 / (255 * 255 * 255)) as u16;
            // Normal polarity: the pin is low for the first `on` counts of a
            // period, which lights an active-low LED. Inverted: high for them.
            *d = if *active_low { DutyCycle::normal(on) } else { DutyCycle::inverted(on) };
        }
        pwm.set_all_duties(duty);
    }
}

/// Runs forever: shows the state and pets the watchdog (every wait is far
/// below the 2 s WDT timeout). `update_window`: this boot followed a press of
/// the reset button, see [`board::update_window`].
pub async fn run(led: Led, wdt: Option<WatchdogHandle>, provisioned: bool, update_window: bool) -> ! {
    let window = update_window.then(|| Instant::now() + UPDATE_WINDOW);
    match led.0 {
        Hw::Rgb { .. } => run_rgb(led, wdt, provisioned, window).await,
        _ => run_single(led, wdt, provisioned, window).await,
    }
}

// ---------------------------------------------------------------- RGB ---

const AMBER: [u8; 3] = [255, 100, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const CYAN: [u8; 3] = [0, 200, 255];
const GREEN: [u8; 3] = [0, 255, 0];
const RED: [u8; 3] = [255, 0, 0];
const MAGENTA: [u8; 3] = [255, 0, 200];
const WHITE: [u8; 3] = [255, 255, 255];

#[derive(Clone, Copy)]
enum Motion {
    /// Up and down once per `period_ms`, never fully dark.
    Breathe { period_ms: u32 },
    /// 10 Hz.
    Blink,
}

const SLOW: Motion = Motion::Breathe { period_ms: 4000 };
const QUICK: Motion = Motion::Breathe { period_ms: 800 };

/// Brightness (of 255) at `t_ms`.
fn level(motion: Motion, t_ms: u32) -> u32 {
    match motion {
        Motion::Blink => {
            if t_ms % 100 < 50 {
                255
            } else {
                0
            }
        }
        Motion::Breathe { period_ms } => {
            /// The dimmest point: visibly on.
            const FLOOR: u32 = 12;
            let half = period_ms / 2;
            let x = t_ms % period_ms;
            let up = if x < half { x } else { period_ms - x };
            let linear = up * 255 / half;
            // Squared: the eye reads brightness roughly that way, so the
            // breath looks even instead of lingering at the bright end.
            FLOOR + linear * linear / 255 * (255 - FLOOR) / 255
        }
    }
}

fn base_look(provisioned: bool) -> ([u8; 3], Motion) {
    if !provisioned {
        return (RED, SLOW);
    }
    match Link::from_u8(LINK.load(Ordering::Relaxed)) {
        Link::Idle => (RED, QUICK),
        Link::Advertising => (AMBER, SLOW),
        Link::Connected => (CYAN, QUICK),
        Link::SessionActive if CONTROLLED.load(Ordering::Relaxed) => (BLUE, SLOW),
        Link::SessionActive => (GREEN, SLOW),
    }
}

const FRAME: Duration = Duration::from_millis(20);
/// How long after boot "Bluetooth not running" is not yet a fault to show.
const BLE_START_MS: u32 = 2000;

async fn run_rgb(mut led: Led, mut wdt: Option<WatchdogHandle>, provisioned: bool, mut window: Option<Instant>) -> ! {
    let start = Instant::now();
    let mut flash: Option<(Flash, Instant)> = None;
    loop {
        if let Some(w) = &mut wdt {
            w.pet();
        }
        let now = Instant::now();
        if window.is_some_and(|until| now >= until) {
            window = None;
            board::close_update_window();
        }
        if flash.is_some_and(|(_, until)| now >= until) {
            flash = None;
        }
        // The target computer takes no keys now: asleep, off, or a charger.
        let status = crate::usb::status();
        let ready = status.usb_configured && !status.usb_suspended;
        let (colour, motion, dim) = match (flash, window) {
            (Some((Flash::Identify, _)), _) => (WHITE, Motion::Blink, 255),
            (Some((Flash::Refused, _)), _) => (RED, Motion::Blink, 255),
            (None, Some(_)) => (MAGENTA, QUICK, 255),
            (None, None) => {
                let (c, m) = base_look(provisioned);
                (c, m, if ready { 255 } else { DIM })
            }
        };
        let t_ms = now.duration_since(start).as_millis() as u32;
        // Bluetooth takes a moment to start: no red until it had its chance.
        let starting = t_ms < BLE_START_MS && provisioned && LINK.load(Ordering::Relaxed) == Link::Idle as u8;
        let dim = if starting && flash.is_none() && window.is_none() { 0 } else { dim };
        let mut level = level(motion, t_ms);
        // A key arrived: for a moment the opposite of where the breath is,
        // so it shows at the bright end and at the dim end alike.
        let left = FLICKER.load(Ordering::Relaxed);
        if left > 0 {
            FLICKER.store(left - 1, Ordering::Relaxed);
            if flash.is_none() && window.is_none() {
                level = if level < 128 { 255 } else { 0 };
            }
        }
        led.set_rgb(colour, level, dim);
        if let Either::Second((kind, ms)) = select(Timer::after(FRAME), FLASH.wait()).await {
            flash = Some((kind, Instant::now() + Duration::from_millis(ms as u64)));
        }
    }
}

// ------------------------------------------------------------- one LED ---

const SLOW_BLINK: &[(bool, u16)] = &[(true, 500), (false, 500)];
const DOUBLE: &[(bool, u16)] = &[(true, 80), (false, 120), (true, 80), (false, 720)];
const FAST: &[(bool, u16)] = &[(true, 50), (false, 50)];
/// Steps stay well below the 2 s watchdog timeout (it is petted per step).
const ADVERTISING: &[(bool, u16)] = &[(true, 100), (false, 950), (false, 950)];
const ACTIVE: &[(bool, u16)] = &[(true, 950), (true, 950), (false, 100)];

fn base_pattern(provisioned: bool) -> &'static [(bool, u16)] {
    if !provisioned {
        return SLOW_BLINK;
    }
    match Link::from_u8(LINK.load(Ordering::Relaxed)) {
        Link::Idle | Link::Connected => DOUBLE,
        Link::Advertising => ADVERTISING,
        Link::SessionActive => ACTIVE,
    }
}

async fn run_single(mut led: Led, mut wdt: Option<WatchdogHandle>, provisioned: bool, mut window: Option<Instant>) -> ! {
    // The update window shows as the fast blink.
    let mut fast_until: Option<Instant> = window;
    loop {
        let now = Instant::now();
        if window.is_some_and(|until| now >= until) {
            window = None;
            board::close_update_window();
        }
        let pattern = match fast_until {
            Some(t) if now < t => FAST,
            _ => {
                fast_until = None;
                base_pattern(provisioned)
            }
        };
        for &(on, ms) in pattern {
            if let Some(w) = &mut wdt {
                w.pet();
            }
            led.set(on);
            match select3(Timer::after(Duration::from_millis(ms as u64)), FLASH.wait(), STATE_CHANGED.wait()).await {
                Either3::First(()) => {}
                Either3::Second((_, ms)) => {
                    let until = Instant::now() + Duration::from_millis(ms as u64);
                    // Never cut the update window's blink short.
                    fast_until = Some(fast_until.map_or(until, |t| t.max(until)));
                    break;
                }
                // Restart with the new pattern (unless blinking fast).
                Either3::Third(()) => break,
            }
        }
    }
}
