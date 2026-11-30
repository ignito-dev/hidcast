//! Dev builds: a free-running 1 MHz counter clocked from HFCLK, read over
//! USB (`GET_CLOCK_SAMPLE`) so the host can measure the board's 32 MHz
//! crystal against its own clock. The radio's carrier is synthesised from
//! the same crystal, so the counter's error in ppm is the carrier's error
//! in ppm: a board whose crystal is too far off is heard by tolerant
//! receivers only.

use embassy_nrf::Peri;
use embassy_nrf::pac;
use embassy_nrf::pac::clock::vals::HfclkstatSrc;
use embassy_nrf::peripherals::TIMER2;
use embassy_nrf::timer::{Frequency, Timer};
use hidcast_proto::usb::ClockSample;

/// Start the counter; it runs for the rest of the program.
pub fn start(p: Peri<'static, TIMER2>) {
    let t = Timer::new(p);
    t.set_frequency(Frequency::F1MHz);
    t.start();
    t.persist();
}

pub fn sample() -> ClockSample {
    let t = pac::TIMER2;
    t.tasks_capture(0).write_value(1);
    let stat = pac::CLOCK.hfclkstat().read();
    ClockSample { micros: t.cc(0).read(), crystal: stat.state() && stat.src() == HfclkstatSrc::Xtal }
}
