//! The status LED.
//!
//! A board with an RGB LED (the MDK dongle and PCA10059) breathes in a colour per state:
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
//! A board with one LED (the nice!nano and its clones) has one colour, so it
//! moves the same way where it can and differently where the RGB boards
//! rely on colour alone:
//!
//! | Motion                             | Meaning                                  |
//! |------------------------------------|------------------------------------------|
//! | slow blink (0.5 s on / 0.5 s off)  | not set up (no key)                      |
//! | slow breathing                     | set up, waiting for the app              |
//! | quick breathing                    | the app is connecting (no session yet)   |
//! | steady                             | linked to the app, in control or not     |
//! | a short flicker                    | a key press or release arrived           |
//! | double blink every second          | Bluetooth did not start                  |
//! | fast blink (10 Hz)                 | identify (2 s); 0.3 s = a connection was |
//! |                                    | refused; 3 s = the update window         |
//!
//! It is dimmer too while the computer it is plugged into is asleep.
//!
//! The LED loop also feeds the hardware watchdog, so it runs in `main`.

use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use embassy_futures::select::{Either, select};
use embassy_nrf::Peri;
use embassy_nrf::gpio::{AnyPin, Level};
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
    LINK.store(l as u8, Ordering::Relaxed);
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
    CONTROLLED.store(on, Ordering::Relaxed);
}

/// How long the LED shows the update window (and the window stays open)
/// after a press of the reset button.
const UPDATE_WINDOW: Duration = Duration::from_secs(3);

enum Hw {
    None,
    /// One LED, on PWM channel 0.
    Single { pwm: SimplePwm<'static>, active_low: bool },
    Rgb { pwm: SimplePwm<'static>, active_low: bool },
}

pub struct Led(Hw);

/// PWM counter top: 4 MHz / 1000 = 4 kHz, far above what the eye sees, and
/// a duty update waits at most one period (250 µs).
const PWM_TOP: u16 = 1000;
/// Peak on-time of a full-scale colour channel, of [`PWM_TOP`]. The LED is
/// bright; this is plenty on a desk.
const PEAK: u32 = 400;
/// Peak on-time of a single LED: all of it, a plain indicator LED is not
/// bright.
const SINGLE_PEAK: u32 = PWM_TOP as u32;
/// Brightness, of 255, while the target computer is asleep or not there.
const DIM: u32 = 40;

impl Led {
    /// `pwm`: drives the board's RGB LED, or its single LED.
    pub fn new(pwm: Peri<'static, PWM0>) -> Self {
        // SAFETY (all `steal`s): the LED pins are used by nothing else; they
        // come from the board profile so clones only need a profile change.
        let pin = |p: Pin| unsafe { AnyPin::steal(p.port * 32 + p.pin) };
        let config = |active_low: bool| {
            let off = if active_low { Level::High } else { Level::Low };
            let mut config = SimpleConfig::default();
            config.max_duty = PWM_TOP;
            config.prescaler = Prescaler::Div4;
            config.ch0_idle_level = off;
            config.ch1_idle_level = off;
            config.ch2_idle_level = off;
            config
        };
        let mut led = if let Some(rgb) = PROFILE.rgb_led {
            // One polarity for the whole LED (a common anode or cathode).
            let active_low = rgb.red.active_low;
            let pwm = SimplePwm::new_3ch(pwm, pin(rgb.red), pin(rgb.green), pin(rgb.blue), &config(active_low));
            Led(Hw::Rgb { pwm, active_low })
        } else if let Some(p) = PROFILE.led {
            let pwm = SimplePwm::new_1ch(pwm, pin(p), &config(p.active_low));
            Led(Hw::Single { pwm, active_low: p.active_low })
        } else {
            Led(Hw::None)
        };
        led.show([0, 0, 0], 0, 255);
        led
    }

    /// Does the light have colours?
    fn is_rgb(&self) -> bool {
        matches!(self.0, Hw::Rgb { .. })
    }

    /// `colour` scaled by `level` and `dim` (both of 255). A single LED
    /// has no colour: it shows `level` and `dim`.
    fn show(&mut self, colour: [u8; 3], level: u32, dim: u32) {
        // Normal polarity: the pin is low for the first `on` counts of a
        // period, which lights an active-low LED. Inverted: high for them.
        let duty = |on: u16, active_low: bool| if active_low { DutyCycle::normal(on) } else { DutyCycle::inverted(on) };
        match &mut self.0 {
            Hw::None => {}
            Hw::Single { pwm, active_low } => {
                let on = (level as u64 * dim as u64 * SINGLE_PEAK as u64 / (255 * 255)) as u16;
                pwm.set_duty(0, duty(on, *active_low));
            }
            Hw::Rgb { pwm, active_low } => {
                let mut duties = [DutyCycle::normal(0); 4];
                for (d, c) in duties.iter_mut().zip(colour) {
                    let on = (c as u64 * level as u64 * dim as u64 * PEAK as u64 / (255 * 255 * 255)) as u16;
                    *d = duty(on, *active_low);
                }
                pwm.set_all_duties(duties);
            }
        }
    }
}

/// Runs forever: shows the state and pets the watchdog (every wait is far
/// below the 2 s WDT timeout). `update_window`: this boot followed a press of
/// the reset button, see [`board::update_window`].
pub async fn run(mut led: Led, mut wdt: Option<WatchdogHandle>, provisioned: bool, update_window: bool) -> ! {
    let mut window = update_window.then(|| Instant::now() + UPDATE_WINDOW);
    let rgb = led.is_rgb();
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
            // One LED can't turn magenta, and its quick breathing already
            // says "connecting".
            (None, Some(_)) => (MAGENTA, if rgb { QUICK } else { Motion::Blink }, 255),
            (None, None) => {
                let (c, m) = if rgb { base_look(provisioned) } else { (WHITE, single_motion(provisioned)) };
                (c, m, if ready { 255 } else { DIM })
            }
        };
        let t_ms = now.duration_since(start).as_millis() as u32;
        // Bluetooth takes a moment to start: no fault shown until it had its chance.
        let starting = t_ms < BLE_START_MS && provisioned && LINK.load(Ordering::Relaxed) == Link::Idle as u8;
        let dim = if starting && flash.is_none() && window.is_none() { 0 } else { dim };
        let mut level = level(motion, t_ms);
        // A key arrived: for a moment the opposite of where the light is,
        // so it shows at the bright end and at the dim end alike.
        let left = FLICKER.load(Ordering::Relaxed);
        if left > 0 {
            FLICKER.store(left - 1, Ordering::Relaxed);
            if flash.is_none() && window.is_none() {
                level = if level < 128 { 255 } else { 0 };
            }
        }
        led.show(colour, level, dim);
        if let Either::Second((kind, ms)) = select(Timer::after(FRAME), FLASH.wait()).await {
            flash = Some((kind, Instant::now() + Duration::from_millis(ms as u64)));
        }
    }
}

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
    /// On. One LED only, like the two below.
    Steady,
    /// 0.5 s on, 0.5 s off.
    SlowBlink,
    /// Two short blinks every second.
    Double,
}

const SLOW: Motion = Motion::Breathe { period_ms: 4000 };
const QUICK: Motion = Motion::Breathe { period_ms: 800 };

/// Brightness (of 255) at `t_ms`.
fn level(motion: Motion, t_ms: u32) -> u32 {
    let on = |lit: bool| if lit { 255 } else { 0 };
    match motion {
        Motion::Blink => on(t_ms % 100 < 50),
        Motion::Steady => 255,
        Motion::SlowBlink => on(t_ms % 1000 < 500),
        Motion::Double => on(matches!(t_ms % 1000, 0..80 | 200..280)),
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

/// What one LED does where the RGB one shows [`base_look`]: the same motion
/// for waiting and connecting, and another one where that would leave two
/// states looking alike without the colour.
fn single_motion(provisioned: bool) -> Motion {
    if !provisioned {
        return Motion::SlowBlink;
    }
    match Link::from_u8(LINK.load(Ordering::Relaxed)) {
        Link::Idle => Motion::Double,
        Link::Advertising => SLOW,
        Link::Connected => QUICK,
        Link::SessionActive => Motion::Steady,
    }
}

const FRAME: Duration = Duration::from_millis(20);
/// How long after boot "Bluetooth not running" is not yet a fault to show.
const BLE_START_MS: u32 = 2000;
