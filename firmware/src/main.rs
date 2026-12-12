//! HIDCast receiver firmware: USB composite HID device driven over BLE.
//!
//! Boot path: MBR -> board bootloader -> this image (at `app_start` in
//! `boards/<board>/memory.x`; on nice!nano an unused S140 remains in place
//! below 0x26000). `cortex-m-rt`'s `set-vtor` points VTOR at our own vector
//! table, so interrupts bypass MBR/SoftDevice forwarding.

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

mod ble;
mod board;
mod clock;
#[cfg(feature = "test-mode")]
mod clockcheck;
mod cmd;
mod delivery;
mod keypage;
mod led;
mod panic;
mod report;
mod rng;
#[cfg(feature = "test-mode")]
mod test_mode;
mod usb;

use embassy_executor::Spawner;
use embassy_nrf::config::{Config, Debug, HfclkSource, LfclkSource};
use embassy_nrf::interrupt::{InterruptExt, Priority};
use embassy_nrf::usb::vbus_detect::{self, HardwareVbusDetect};
use embassy_nrf::wdt::{self, HaltConfig, SleepConfig, Watchdog};
use embassy_nrf::{bind_interrupts, interrupt, peripherals, usb as nrf_usb};
use nrf_sdc::mpsl::{self, MultiprotocolServiceLayer};
use static_cell::StaticCell;

bind_interrupts!(struct Irqs {
    USBD => nrf_usb::InterruptHandler<peripherals::USBD>;
    // Shared: MPSL's clock driver (HFXO/LFCLK, RC calibration) and USB VBUS
    // detection (POWER events) both live on this vector.
    CLOCK_POWER => mpsl::ClockInterruptHandler, vbus_detect::InterruptHandler;
    EGU0_SWI0 => mpsl::LowPrioInterruptHandler;
    RADIO => mpsl::HighPrioInterruptHandler;
    TIMER0 => mpsl::HighPrioInterruptHandler;
    RTC0 => mpsl::HighPrioInterruptHandler;
});

/// Priority 0 belongs to the MPSL (RADIO/TIMER0/RTC0); everything of ours
/// runs below it so radio timing is never disturbed.
const APP_IRQ_PRIORITY: Priority = Priority::P2;

/// Hardware watchdog timeout: 2 s (32768 Hz ticks).
const WDT_TICKS: u32 = 2 * 32_768;

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    let mut config = Config::default();
    // The MPSL owns the CLOCK peripheral: it starts/stops HFXO around radio
    // events. USB's HFXO is requested from the MPSL below instead of here
    // (same as RMK / the nrf-sdc examples, which leave this at Internal).
    config.hfclk_source = HfclkSource::Internal;
    // The 32.768 kHz crystal if this board has one (probed at boot), else
    // the calibrated RC. Must match `ble::lfclk_cfg` (the MPSL restarts the
    // LFCLK with that source).
    let lf = clock::choose();
    config.lfclk_source = match lf {
        hidcast_proto::usb::LfClock::Crystal => LfclkSource::ExternalXtal,
        hidcast_proto::usb::LfClock::Rc => LfclkSource::InternalRC,
    };
    config.gpiote_interrupt_priority = APP_IRQ_PRIORITY;
    config.time_interrupt_priority = APP_IRQ_PRIORITY;
    // Don't touch UICR APPROTECT (embassy's default `Allowed` writes UICR and
    // resets on newer chips). Nothing else sets it either, neither this
    // firmware nor the flasher: the debug port is in whatever state the
    // board shipped in, and readout protection is not something this build
    // provides.
    config.debug = Debug::NotConfigured;
    // Capture why we reset before anything else touches POWER.
    board::init_reset_info();
    // A second press of the reset button inside the update window goes to
    // the bootloader from here; a first press opens the window.
    let update_window = board::update_window::open(board::reset_info());
    let p = embassy_nrf::init(config);

    // MPSL first: it takes over the clocks.
    static MPSL: StaticCell<MultiprotocolServiceLayer<'static>> = StaticCell::new();
    let mpsl_p = mpsl::Peripherals::new(p.RTC0, p.TIMER0, p.TEMP, p.PPI_CH19, p.PPI_CH30, p.PPI_CH31);
    let mpsl: Option<&'static MultiprotocolServiceLayer<'static>> =
        MultiprotocolServiceLayer::new(mpsl_p, Irqs, ble::lfclk_cfg(lf)).ok().map(|m| &*MPSL.init(m));
    if let Some(m) = mpsl {
        ble::stage(1);
        spawner.spawn(ble::mpsl_task(m).unwrap());
    } else {
        ble::stage(0x81);
    }
    #[cfg(feature = "usb-log")]
    spawner.spawn(ble::stage_logger().unwrap());
    // USB needs the 32 MHz crystal running the whole time. The guard lives
    // in this (never-returning) frame, so it is never released.
    let _hfxo = match mpsl {
        Some(m) => ble::request_hfxo(m).await,
        None => {
            ble::start_hfxo_raw();
            None
        }
    };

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
    dlog!("low-frequency clock: {} (crystal check: {:?} ppm)", lf.name(), clock::crystal_ppm());
    let led = led::Led::new(p.PWM0);

    spawner.spawn(cmd::dispatcher().unwrap());
    spawner.spawn(cmd::link_failsafe().unwrap());
    #[cfg(feature = "test-mode")]
    spawner.spawn(test_mode::run().unwrap());
    #[cfg(feature = "test-mode")]
    clockcheck::start(p.TIMER2, p.RTC2);

    interrupt::USBD.set_priority(APP_IRQ_PRIORITY);
    let driver = nrf_usb::Driver::new(p.USBD, Irqs, HardwareVbusDetect::new(Irqs));
    usb::start(&spawner, driver);

    // BLE last, so a BLE start-up failure can't keep USB from enumerating.
    if let Some(m) = mpsl {
        let sdc_p = nrf_sdc::Peripherals::new(
            p.PPI_CH17, p.PPI_CH18, p.PPI_CH20, p.PPI_CH21, p.PPI_CH22, p.PPI_CH23, p.PPI_CH24, p.PPI_CH25, p.PPI_CH26,
            p.PPI_CH27, p.PPI_CH28, p.PPI_CH29,
        );
        if ble::start(&spawner, m, sdc_p, p.RNG).is_err() {
            dlog!("ble: controller start failed; USB only");
        }
    } else {
        dlog!("mpsl: init failed; USB only");
    }

    // Main loop: status LED + watchdog feed.
    led::run(led, wdt_handle, provisioned, update_window).await
}
