//! HIDCast receiver firmware (Track A, Phase 1: USB only).
//!
//! Boot path on the nice!nano: MBR -> Adafruit UF2 bootloader -> (S140 left
//! in place but disabled; it forwards IRQs) -> this image at 0x26000.
//! cortex-m-rt's `set-vtor` points VTOR at our own vector table, so
//! interrupts no longer go through the MBR/SoftDevice forwarding.

#![no_std]
#![no_main]

/// Debug log over the `usb-log` CDC-ACM port; compiled out otherwise.
#[macro_export]
macro_rules! dlog {
    ($($t:tt)*) => {{
        #[cfg(feature = "usb-log")]
        log::info!($($t)*);
        #[cfg(not(feature = "usb-log"))]
        let _ = format_args!($($t)*);
    }};
}

mod board;
mod cmd;
mod keypage;
mod led;
mod panic;
mod report;
#[cfg(feature = "test-mode")]
mod test_mode;
mod usb;

use embassy_executor::Spawner;
use embassy_nrf::config::{Config, Debug, HfclkSource, LfclkSource};
use embassy_nrf::usb::vbus_detect::{self, HardwareVbusDetect};
use embassy_nrf::wdt::{self, HaltConfig, SleepConfig, Watchdog};
use embassy_nrf::{bind_interrupts, peripherals, usb as nrf_usb};

bind_interrupts!(struct Irqs {
    USBD => nrf_usb::InterruptHandler<peripherals::USBD>;
    CLOCK_POWER => vbus_detect::InterruptHandler;
});

/// Hardware watchdog timeout: 2 s (32768 Hz ticks).
const WDT_TICKS: u32 = 2 * 32_768;

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    let mut config = Config::default();
    // USB needs the 32 MHz crystal.
    config.hfclk_source = HfclkSource::ExternalXtal;
    // Not every clone fits the 32.768 kHz crystal; the RC is fine for timers.
    config.lfclk_source = LfclkSource::InternalRC;
    // Don't touch UICR APPROTECT (embassy's default `Allowed` writes UICR and
    // resets on newer chips). Provisioning handles protection later.
    config.debug = Debug::NotConfigured;
    let p = embassy_nrf::init(config);

    // Hardware watchdog. It survives soft resets, and the Adafruit bootloader
    // keeps feeding it while in UF2 mode, so use the same config every boot.
    let mut wdt_config = wdt::Config::default();
    wdt_config.timeout_ticks = WDT_TICKS;
    wdt_config.action_during_sleep = SleepConfig::Run;
    wdt_config.action_during_debug_halt = HaltConfig::Pause;
    let wdt_handle = match Watchdog::try_new::<_, 1>(p.WDT, wdt_config) {
        Ok((_wdt, [handle])) => Some(handle),
        // Already running with another config (older firmware): it will
        // reset us once, after which it is stopped and we start it ourselves.
        Err(_) => None,
    };

    let provisioned = keypage::is_provisioned();
    dlog!("hidcast-fw {} board={} key page: {:?}", env!("CARGO_PKG_VERSION"), board::PROFILE.name, keypage::get().as_ref().map(|k| k.dev_id));
    let led = led::Led::new();

    spawner.spawn(cmd::dispatcher().unwrap());
    spawner.spawn(cmd::link_failsafe().unwrap());
    #[cfg(feature = "test-mode")]
    spawner.spawn(test_mode::run().unwrap());

    let driver = nrf_usb::Driver::new(p.USBD, Irqs, HardwareVbusDetect::new(Irqs));
    usb::start(&spawner, driver);

    // Main loop: status LED + watchdog feed.
    led::run(led, wdt_handle, provisioned).await
}
