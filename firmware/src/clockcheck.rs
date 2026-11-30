//! Dev builds: two free-running counters read over USB (`GET_CLOCK_SAMPLE`)
//! so the host can measure the board's clocks against its own:
//! - TIMER2 at 1 MHz from HFCLK, i.e. the 32 MHz crystal. The radio's
//!   carrier is synthesised from the same crystal, so the counter's error in
//!   ppm is the carrier's error in ppm: a board whose crystal is too far off
//!   is heard by tolerant receivers only.
//! - RTC2 at 32.768 kHz from the LFCLK (the crystal or the RC oscillator,
//!   see `clock.rs`), which Bluetooth times its radio events from.

use embassy_nrf::Peri;
use embassy_nrf::pac;
use embassy_nrf::pac::clock::vals::{HfclkstatSrc, Lfclksrc};
use embassy_nrf::peripherals::{RTC2, TIMER2};
use embassy_nrf::timer::{Frequency, Timer};
use hidcast_proto::usb::{ClockSample, LfSample};

/// Start the counters; they run for the rest of the program.
pub fn start(timer: Peri<'static, TIMER2>, _rtc: Peri<'static, RTC2>) {
    let t = Timer::new(timer);
    t.set_frequency(Frequency::F1MHz);
    t.start();
    t.persist();

    let r = pac::RTC2;
    r.prescaler().write(|w| w.set_prescaler(0));
    r.tasks_clear().write_value(1);
    r.tasks_start().write_value(1);
}

pub fn sample() -> ClockSample {
    let t = pac::TIMER2;
    // Both counters at (nearly) the same moment.
    let (micros, ticks) = critical_section::with(|_| {
        t.tasks_capture(0).write_value(1);
        (t.cc(0).read(), pac::RTC2.counter().read().counter())
    });
    let hf = pac::CLOCK.hfclkstat().read();
    let lf = pac::CLOCK.lfclkstat().read();
    ClockSample {
        micros,
        crystal: hf.state() && hf.src() == HfclkstatSrc::Xtal,
        lf: Some(LfSample { ticks, crystal: lf.state() && lf.src() == Lfclksrc::Xtal }),
    }
}
