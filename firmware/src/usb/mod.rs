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
//! Device class is 0/0/0 (no IADs) in normal builds, the most conservative
//! choice for BIOS USB stacks. Every endpoint polls at 1 ms.

pub mod descriptors;
pub mod hid;
pub mod vendor;

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use embassy_executor::Spawner;
use embassy_nrf::usb::Driver;
use embassy_nrf::usb::vbus_detect::HardwareVbusDetect;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer};
use embassy_usb::class::hid::{self as usb_hid, HidBootProtocol, HidSubclass, HidWriter};
use embassy_usb::msos::{self, windows_version};
use embassy_usb::{Builder, Handler, UsbDevice};
use hidcast_proto::msg::DeviceStatus;
use hidcast_proto::usb as ids;
use static_cell::StaticCell;

use crate::{board, cmd};

pub type UsbDriver = Driver<'static, HardwareVbusDetect>;

/// bRequest Windows uses to fetch the MS OS 2.0 descriptor set (device
/// recipient, wIndex 7). Distinct from our interface-recipient requests.
const MSOS_VENDOR_CODE: u8 = 0x20;
const VENDOR_IFACE: u8 = 3;

const POLL_MS: u8 = 1;
const EP_SIZE: u16 = 8;

static CONFIGURED: AtomicBool = AtomicBool::new(false);
static SUSPENDED: AtomicBool = AtomicBool::new(false);
/// Set once, by the first SET_CONFIGURATION after power-up.
static EVER_CONFIGURED: AtomicBool = AtomicBool::new(false);
/// `Instant::now().as_millis()` at the first configuration after power-up.
/// Deliberately not refreshed on re-enumeration, so a target PC can't reopen
/// the bootloader window by resetting the port.
static CONFIGURED_AT_MS: AtomicU32 = AtomicU32::new(0);

pub(crate) static BOOTLOADER_REQUEST: Signal<CriticalSectionRawMutex, ()> = Signal::new();
/// Signalled whenever [`status`] may have changed (configured, suspended,
/// keyboard protocol). The BLE session forwards it as `DeviceMsg::Status`.
pub static STATUS_CHANGED: Signal<CriticalSectionRawMutex, ()> = Signal::new();

fn now_ms() -> u32 {
    Instant::now().as_millis() as u32
}

/// ENTER_BOOTLOADER is only honoured within ENTER_BOOTLOADER_WINDOW_MS of
/// the first enumeration after power-up (i.e. after plugging in), so
/// software on the target PC can't keep throwing the receiver into its
/// bootloader.
pub fn bootloader_window_open() -> bool {
    if cfg!(feature = "bootloader-anytime") {
        return CONFIGURED.load(Ordering::Relaxed);
    }
    CONFIGURED.load(Ordering::Relaxed)
        && EVER_CONFIGURED.load(Ordering::Relaxed)
        && now_ms().wrapping_sub(CONFIGURED_AT_MS.load(Ordering::Relaxed)) <= ids::ENTER_BOOTLOADER_WINDOW_MS
}

/// USB state for `DeviceMsg::Status`.
pub fn status() -> DeviceStatus {
    DeviceStatus {
        usb_configured: CONFIGURED.load(Ordering::Relaxed),
        boot_protocol: hid::protocol(&hid::KB_PROTOCOL) == crate::report::Protocol::Boot,
        usb_suspended: SUSPENDED.load(Ordering::Relaxed),
    }
}

/// Bus-level events: protocol reset and the release-all failsafes.
struct DeviceHandler;

impl Handler for DeviceHandler {
    fn enabled(&mut self, enabled: bool) {
        if !enabled {
            CONFIGURED.store(false, Ordering::Relaxed);
            cmd::release_all();
            STATUS_CHANGED.signal(());
        }
    }

    fn reset(&mut self) {
        CONFIGURED.store(false, Ordering::Relaxed);
        hid::reset_state();
        cmd::release_all();
        STATUS_CHANGED.signal(());
    }

    fn configured(&mut self, configured: bool) {
        if configured && !EVER_CONFIGURED.swap(true, Ordering::Relaxed) {
            CONFIGURED_AT_MS.store(now_ms(), Ordering::Relaxed);
        }
        CONFIGURED.store(configured, Ordering::Relaxed);
        STATUS_CHANGED.signal(());
        crate::dlog!("usb configured={}", configured);
    }

    fn suspended(&mut self, suspended: bool) {
        SUSPENDED.store(suspended, Ordering::Relaxed);
        STATUS_CHANGED.signal(());
        crate::dlog!("usb suspended={}", suspended);
        if suspended {
            cmd::release_all();
        }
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

/// Build the device and spawn the USB, HID-writer and bootloader tasks.
pub fn start(spawner: &Spawner, driver: UsbDriver) {
    let mut config = embassy_usb::Config::new(ids::VID, ids::PID);
    config.manufacturer = Some(ids::MANUFACTURER);
    config.product = Some(ids::PRODUCT);
    config.serial_number = Some(serial_number());
    config.max_power = 100;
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
    static CONTROL_BUF: StaticCell<[u8; 128]> = StaticCell::new();

    let mut builder = Builder::new(
        driver,
        config,
        CONFIG_DESC.init([0; 256]),
        BOS_DESC.init([0; 64]),
        MSOS_DESC.init([0; 256]),
        CONTROL_BUF.init([0; 128]),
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
    spawner.spawn(hid::kb_writer(kb).unwrap());
    spawner.spawn(hid::mouse_writer(mouse).unwrap());
    spawner.spawn(hid::ctl_writer(ctl).unwrap());
    spawner.spawn(bootloader_task().unwrap());
    #[cfg(feature = "usb-log")]
    spawner.spawn(log_task(logger_class).unwrap());
}

#[embassy_executor::task]
async fn usb_task(mut usb: UsbDevice<'static, UsbDriver>) -> ! {
    usb.run().await
}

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
