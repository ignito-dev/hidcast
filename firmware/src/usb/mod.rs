//! USB composite device.
//!
//! | If | Class                     | Notes                                      |
//! |----|---------------------------|--------------------------------------------|
//! | 0  | HID boot keyboard (1/1)   | 8-byte report, LEDs via SET_REPORT         |
//! | 1  | HID boot mouse (1/2)      | boot: 3 bytes; report: i16 X/Y, wheel, pan |
//! | 2  | HID consumer + system     | report IDs 1 and 2                         |
//! | 3  | vendor 0xFF               | management, WinUSB via MS OS 2.0           |
//! | 4-5| CDC-ACM (feature usb-log) | debug log, off by default                  |
//!
//! Every SETUP packet also feeds the target-OS fingerprint ([`os`]).
//!
//! Device class is 0/0/0 (no IADs) in normal builds, the most conservative
//! choice for BIOS USB stacks. Every endpoint polls at 1 ms.

pub mod descriptors;
pub mod hid;
pub mod os;
pub mod vendor;

use core::sync::atomic::{AtomicBool, Ordering};

use embassy_executor::Spawner;
use embassy_futures::select::{Either, select};
use embassy_nrf::usb::Driver;
use embassy_nrf::usb::vbus_detect::HardwareVbusDetect;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::Duration;
#[cfg(feature = "bootloader-anytime")]
use embassy_time::Timer;
use embassy_usb::class::hid::{self as usb_hid, HidBootProtocol, HidSubclass, HidWriter};
use embassy_usb::msos::{self, windows_version};
use embassy_usb::{Builder, Handler, UsbDevice};
use hidcast_proto::msg::DeviceStatus;
use hidcast_proto::usb as ids;
use static_cell::StaticCell;

use crate::{board, cmd};

/// The nRF driver, wrapped so [`os`] sees every SETUP packet.
pub type UsbDriver = os::SniffDriver<Driver<'static, HardwareVbusDetect>>;

use ids::MSOS_VENDOR_CODE;
const VENDOR_IFACE: u8 = 3;

const POLL_MS: u8 = 1;
const EP_SIZE: u16 = 8;

static CONFIGURED: AtomicBool = AtomicBool::new(false);
static SUSPENDED: AtomicBool = AtomicBool::new(false);
/// The target allows this device to wake it (SET_FEATURE remote wake-up,
/// which a computer sends shortly before it suspends the bus).
static WAKE_ARMED: AtomicBool = AtomicBool::new(false);
/// Ask [`usb_task`] to wake the target.
static WAKE_REQUEST: Signal<CriticalSectionRawMutex, ()> = Signal::new();
/// Longest wait for the peripheral to be ready to signal a wake-up. It
/// takes a few milliseconds; the limit keeps the USB task from waiting for
/// good on a bus that went away meanwhile.
const WAKE_SIGNAL_TIMEOUT: Duration = Duration::from_millis(250);

/// Dev builds: the vendor ENTER_BOOTLOADER request (see vendor.rs).
#[cfg(feature = "bootloader-anytime")]
pub(crate) static BOOTLOADER_REQUEST: Signal<CriticalSectionRawMutex, ()> = Signal::new();
/// Signalled whenever [`status`] may have changed (configured, suspended,
/// keyboard protocol). The BLE session forwards it as `DeviceMsg::Status`.
pub static STATUS_CHANGED: Signal<CriticalSectionRawMutex, ()> = Signal::new();

#[cfg_attr(not(feature = "bootloader-anytime"), allow(dead_code))]
pub fn configured() -> bool {
    CONFIGURED.load(Ordering::Relaxed)
}

/// USB state for `DeviceMsg::Status`.
pub fn status() -> DeviceStatus {
    DeviceStatus {
        usb_configured: CONFIGURED.load(Ordering::Relaxed),
        boot_protocol: hid::protocol(&hid::KB_PROTOCOL) == crate::report::Protocol::Boot,
        usb_suspended: SUSPENDED.load(Ordering::Relaxed),
    }
}

/// Whether a key press would wake the target now, if it is asleep
/// (`DeviceMsg::CanWake`).
pub fn can_wake() -> bool {
    WAKE_ARMED.load(Ordering::Relaxed)
}

/// Wake the target if it is asleep and allows it, as a key on a USB
/// keyboard does (remote wake-up). Does nothing otherwise. What was sent to
/// do this is not typed: reports for a suspended target are dropped.
pub fn wake_target() {
    if SUSPENDED.load(Ordering::Relaxed) && WAKE_ARMED.load(Ordering::Relaxed) {
        WAKE_REQUEST.signal(());
    }
}

/// The bus state changed. The target only takes reports while the device is
/// configured and not suspended; the command path releases everything when
/// that stops being the case and drops reports until it is the case again
/// (kept, they would all be typed in at once when the machine wakes up or
/// finishes enumerating).
fn bus_changed() {
    cmd::set_listening(CONFIGURED.load(Ordering::Relaxed) && !SUSPENDED.load(Ordering::Relaxed));
    STATUS_CHANGED.signal(());
}

/// Bus-level events: protocol reset and the release-all failsafes.
struct DeviceHandler;

impl Handler for DeviceHandler {
    fn enabled(&mut self, enabled: bool) {
        if !enabled {
            CONFIGURED.store(false, Ordering::Relaxed);
            // Unplugged, not asleep. Whatever comes next starts with a reset.
            SUSPENDED.store(false, Ordering::Relaxed);
            WAKE_ARMED.store(false, Ordering::Relaxed);
            os::power_removed();
            bus_changed();
        }
    }

    fn reset(&mut self) {
        CONFIGURED.store(false, Ordering::Relaxed);
        // A reset also ends a suspend, and embassy-usb reports that through
        // this callback only (no `suspended(false)`): a machine that wakes
        // its ports with a reset must not leave us "suspended" for good.
        SUSPENDED.store(false, Ordering::Relaxed);
        // A reset also takes back the permission to wake (USB 2.0, 9.1.1.6),
        // again without a callback of its own.
        WAKE_ARMED.store(false, Ordering::Relaxed);
        os::bus_reset();
        hid::reset_state();
        bus_changed();
    }

    fn configured(&mut self, configured: bool) {
        CONFIGURED.store(configured, Ordering::Relaxed);
        crate::dlog!("usb configured={}", configured);
        bus_changed();
    }

    fn suspended(&mut self, suspended: bool) {
        SUSPENDED.store(suspended, Ordering::Relaxed);
        crate::dlog!("usb suspended={}", suspended);
        bus_changed();
    }

    fn remote_wakeup_enabled(&mut self, enabled: bool) {
        WAKE_ARMED.store(enabled, Ordering::Relaxed);
        crate::dlog!("usb remote wake-up allowed={}", enabled);
        STATUS_CHANGED.signal(());
    }
}

fn serial_number() -> &'static str {
    static BUF: StaticCell<[u8; 16]> = StaticCell::new();
    let buf = BUF.init([0; 16]);
    let id = board::device_id();
    for (i, b) in buf.iter_mut().enumerate() {
        let nib = ((id >> (60 - 4 * i)) & 0xF) as u8;
        *b = if nib < 10 { b'0' + nib } else { b'A' + nib - 10 };
    }
    core::str::from_utf8(buf).unwrap_or("0")
}

fn hid_config(
    descriptor: &'static [u8],
    handler: &'static mut dyn usb_hid::RequestHandler,
    subclass: HidSubclass,
    protocol: HidBootProtocol,
) -> usb_hid::Config<'static> {
    usb_hid::Config {
        report_descriptor: descriptor,
        request_handler: Some(handler),
        poll_ms: POLL_MS,
        max_packet_size: EP_SIZE,
        hid_subclass: subclass,
        hid_boot_protocol: protocol,
    }
}

/// Build the device and spawn the USB and HID-writer tasks (plus, in dev
/// builds, the USB bootloader-request task).
pub fn start(spawner: &Spawner, driver: Driver<'static, HardwareVbusDetect>) {
    let driver = os::SniffDriver(driver);
    let mut config = embassy_usb::Config::new(ids::VID, ids::PID);
    config.manufacturer = Some(ids::MANUFACTURER);
    config.product = Some(ids::PRODUCT);
    config.serial_number = Some(serial_number());
    config.max_power = 100;
    // A key press wakes a sleeping target, as with any USB keyboard
    // (`wake_target`). The target decides whether it allows that.
    config.supports_remote_wakeup = true;
    config.max_packet_size_0 = 64;
    let (major, minor, _) = vendor::FW_VERSION;
    config.device_release = ((major as u16) << 8) | minor as u16;
    #[cfg(not(feature = "usb-log"))]
    {
        config.device_class = 0x00;
        config.device_sub_class = 0x00;
        config.device_protocol = 0x00;
        config.composite_with_iads = false;
    }
    #[cfg(feature = "usb-log")]
    {
        // CDC-ACM needs an IAD; keep the IAD-compatible device class.
        config.device_class = 0xEF;
        config.device_sub_class = 0x02;
        config.device_protocol = 0x01;
        config.composite_with_iads = true;
    }

    static CONFIG_DESC: StaticCell<[u8; 256]> = StaticCell::new();
    static BOS_DESC: StaticCell<[u8; 64]> = StaticCell::new();
    static MSOS_DESC: StaticCell<[u8; 256]> = StaticCell::new();
    // Also holds vendor IN replies (GET_OS_FINGERPRINT: up to 256 bytes).
    static CONTROL_BUF: StaticCell<[u8; 256]> = StaticCell::new();

    let mut builder = Builder::new(
        driver,
        config,
        CONFIG_DESC.init([0; 256]),
        BOS_DESC.init([0; 64]),
        MSOS_DESC.init([0; 256]),
        CONTROL_BUF.init([0; 256]),
    );

    // MS OS 2.0 descriptor set header; the WinUSB function subset is added
    // on the vendor interface below.
    builder.msos_descriptor(windows_version::WIN8_1, MSOS_VENDOR_CODE);

    static DEVICE_HANDLER: StaticCell<DeviceHandler> = StaticCell::new();
    builder.handler(DEVICE_HANDLER.init(DeviceHandler));

    // Interface 0: boot keyboard.
    static KB_STATE: StaticCell<usb_hid::State<'static>> = StaticCell::new();
    static KB_HANDLER: StaticCell<hid::KbHandler> = StaticCell::new();
    let kb = HidWriter::<_, { hid::KB_REPORT_LEN }>::new(
        &mut builder,
        KB_STATE.init(usb_hid::State::new()),
        hid_config(descriptors::KEYBOARD, KB_HANDLER.init(hid::KbHandler), HidSubclass::Boot, HidBootProtocol::Keyboard),
    );

    // Interface 1: boot mouse.
    static MOUSE_STATE: StaticCell<usb_hid::State<'static>> = StaticCell::new();
    static MOUSE_HANDLER: StaticCell<hid::MouseHandler> = StaticCell::new();
    let mouse = HidWriter::<_, { hid::MOUSE_MAX_LEN }>::new(
        &mut builder,
        MOUSE_STATE.init(usb_hid::State::new()),
        hid_config(descriptors::MOUSE, MOUSE_HANDLER.init(hid::MouseHandler), HidSubclass::Boot, HidBootProtocol::Mouse),
    );

    // Interface 2: consumer + system control.
    static CTL_STATE: StaticCell<usb_hid::State<'static>> = StaticCell::new();
    static CTL_HANDLER: StaticCell<hid::CtlHandler> = StaticCell::new();
    let ctl = HidWriter::<_, { hid::CTL_MAX_LEN }>::new(
        &mut builder,
        CTL_STATE.init(usb_hid::State::new()),
        hid_config(descriptors::CONSUMER_SYSTEM, CTL_HANDLER.init(hid::CtlHandler), HidSubclass::No, HidBootProtocol::None),
    );

    // Interface 3: vendor management interface (control transfers only).
    {
        let mut func = builder.function(0xFF, 0x00, 0x00);
        func.msos_feature(msos::CompatibleIdFeatureDescriptor::new("WINUSB", ""));
        func.msos_feature(msos::RegistryPropertyFeatureDescriptor::new(
            "DeviceInterfaceGUIDs",
            msos::PropertyData::RegMultiSz(&[ids::WINUSB_GUID]),
        ));
        let mut iface = func.interface();
        assert_eq!(iface.interface_number().0, VENDOR_IFACE);
        let _alt = iface.alt_setting(0xFF, 0x00, 0x00, None);
    }
    static VENDOR_HANDLER: StaticCell<vendor::VendorHandler> = StaticCell::new();
    builder.handler(VENDOR_HANDLER.init(vendor::VendorHandler::new(VENDOR_IFACE)));

    #[cfg(feature = "usb-log")]
    let logger_class = {
        use embassy_usb::class::cdc_acm::{CdcAcmClass, State};
        static CDC_STATE: StaticCell<State<'static>> = StaticCell::new();
        CdcAcmClass::new(&mut builder, CDC_STATE.init(State::new()), 64)
    };

    let usb = builder.build();

    spawner.spawn(usb_task(usb).unwrap());
    spawner.spawn(os::settle_task().unwrap());
    spawner.spawn(hid::kb_writer(kb).unwrap());
    spawner.spawn(hid::mouse_writer(mouse).unwrap());
    spawner.spawn(hid::ctl_writer(ctl).unwrap());
    #[cfg(feature = "bootloader-anytime")]
    spawner.spawn(bootloader_task().unwrap());
    #[cfg(feature = "usb-log")]
    spawner.spawn(log_task(logger_class).unwrap());
}

#[embassy_executor::task]
async fn usb_task(mut usb: UsbDevice<'static, UsbDriver>) -> ! {
    // `UsbDevice::run`, plus the wake-up request while the bus is suspended.
    loop {
        usb.run_until_suspend().await;
        // A request left over from an earlier suspend is not for this one.
        WAKE_REQUEST.reset();
        // `wait_resume` is cancel-safe (embassy-usb), so it may lose the
        // select to a request.
        if let Either::Second(()) = select(usb.wait_resume(), WAKE_REQUEST.wait()).await {
            // An error means the bus is not suspended any more, or the
            // target took its permission back: nothing to do. Past the time
            // limit the bus is left as it is, still suspended. Either way
            // the loop goes back to waiting for a resume or the next
            // request (`run_until_suspend` returns at once while suspended).
            let r = embassy_time::with_timeout(WAKE_SIGNAL_TIMEOUT, usb.remote_wakeup()).await;
            crate::dlog!("usb wake-up requested: {}", matches!(r, Ok(Ok(()))));
        }
    }
}

#[cfg(feature = "bootloader-anytime")]
#[embassy_executor::task]
async fn bootloader_task() -> ! {
    BOOTLOADER_REQUEST.wait().await;
    // Let the control transfer's status stage complete first.
    Timer::after(Duration::from_millis(50)).await;
    board::reset_to_bootloader()
}

#[cfg(feature = "usb-log")]
#[embassy_executor::task]
async fn log_task(class: embassy_usb::class::cdc_acm::CdcAcmClass<'static, UsbDriver>) -> ! {
    embassy_usb_logger::with_class!(1024, log::LevelFilter::Info, class).await
}
