//! Target OS detection (PLAN.md §6a): fingerprint the enumeration, classify
//! with `hidcast_proto::os_detect`, report the settled result.
//!
//! embassy-usb answers GET_DESCRIPTOR, GET_STATUS and the MS OS 2.0
//! descriptor-set request itself, before any `Handler` sees them, so the
//! hook sits one layer down: [`SniffDriver`] wraps the nRF `Driver` and its
//! `ControlPipe::setup()` copies every SETUP packet into the fingerprint
//! before handing it on unchanged. Endpoints and the bus pass straight
//! through, so enumeration (and BIOS compatibility) is untouched.
//!
//! Bus resets come from `usb::DeviceHandler::reset` ([`bus_reset`]).

use core::cell::RefCell;
use core::sync::atomic::{AtomicU8, Ordering};

use embassy_futures::select::{Either, select};
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Timer};
use embassy_usb::driver::{self, EndpointAddress, EndpointAllocError, EndpointError, EndpointType};
use hidcast_proto::os_detect::{self, OsFingerprint, TargetOs};
use hidcast_proto::usb::MSOS_VENDOR_CODE;

/// The guess must hold this long before it is reported (QMK's default
/// `OS_DETECTION_DEBOUNCE`), so a re-enumeration doesn't flash "Unknown"
/// and intermediate guesses never reach the host.
const SETTLE: Duration = Duration::from_millis(250);

static FINGERPRINT: Mutex<CriticalSectionRawMutex, RefCell<OsFingerprint>> =
    Mutex::new(RefCell::new(OsFingerprint::new()));
/// Something was fed into the fingerprint (restarts the settle timer).
static TOUCHED: Signal<CriticalSectionRawMutex, ()> = Signal::new();
static SETTLED: AtomicU8 = AtomicU8::new(TargetOs::Unknown as u8);
/// The settled guess changed. The BLE session forwards it as
/// `DeviceMsg::TargetOs`.
pub static OS_CHANGED: Signal<CriticalSectionRawMutex, TargetOs> = Signal::new();

/// The settled guess.
pub fn target_os() -> TargetOs {
    let v = SETTLED.load(Ordering::Relaxed);
    TargetOs::ALL.get(v as usize).copied().unwrap_or_default()
}

/// The raw fingerprint of the current enumeration.
#[cfg_attr(not(feature = "test-mode"), allow(dead_code))]
pub fn fingerprint() -> OsFingerprint {
    FINGERPRINT.lock(|f| f.borrow().clone())
}

fn observe(setup: &[u8; 8]) {
    FINGERPRINT.lock(|f| f.borrow_mut().observe(setup, MSOS_VENDOR_CODE));
    TOUCHED.signal(());
}

/// USB bus reset (see `OsFingerprint::bus_reset`).
pub fn bus_reset() {
    FINGERPRINT.lock(|f| f.borrow_mut().bus_reset());
    TOUCHED.signal(());
}

/// VBUS gone: whatever comes next is a new host.
pub fn power_removed() {
    FINGERPRINT.lock(|f| *f.borrow_mut() = OsFingerprint::new());
    TOUCHED.signal(());
}

/// Debounces the classification into [`SETTLED`] / [`OS_CHANGED`].
#[embassy_executor::task]
pub async fn settle_task() -> ! {
    loop {
        TOUCHED.wait().await;
        while let Either::First(()) = select(TOUCHED.wait(), Timer::after(SETTLE)).await {}
        let fp = fingerprint();
        let os = os_detect::classify(&fp);
        log_fingerprint(&fp, os);
        if os != target_os() {
            SETTLED.store(os as u8, Ordering::Relaxed);
            OS_CHANGED.signal(os);
        }
    }
}

/// `usb-log` builds: dump the fingerprint each time it settles, to collect
/// signatures and tune the classifier.
#[cfg(feature = "usb-log")]
fn log_fingerprint(fp: &OsFingerprint, os: TargetOs) {
    log::info!(
        "os: {:?} (qmk {:?}) resets={} setups={} str n={} 02={} 04={} ff={} last={:#x} msos2={} msos1={} bos={} dev={}x first={:?} cfg={}x first={:?} qual={} rep={}x first={:?} status={} addr={} idle={} configured={} boot={} report={}",
        os,
        fp.qmk_guess(),
        fp.resets,
        fp.setups,
        fp.str_reqs,
        fp.str_02,
        fp.str_04,
        fp.str_ff,
        fp.str_last_len,
        fp.msos2,
        fp.msos1,
        fp.bos_reqs,
        fp.dev_desc_reqs,
        fp.first_dev_desc_len,
        fp.config_reqs,
        fp.first_config_len,
        fp.qualifier_reqs,
        fp.report_desc_reqs,
        fp.first_report_desc_len,
        fp.get_status,
        fp.set_address,
        fp.set_idle,
        fp.configured,
        fp.boot_protocol,
        fp.report_protocol,
    );
    // bmRequestType bRequest wValue wLength, one per setup ("ff ff" = reset).
    for (i, chunk) in fp.first.chunks(6).enumerate() {
        let mut line: heapless::String<128> = heapless::String::new();
        for r in chunk {
            let _ = core::fmt::write(
                &mut line,
                format_args!("{:02x} {:02x} {:04x} {:04x} | ", r.request_type, r.request, r.value, r.length),
            );
        }
        log::info!("os: setup[{}..] {}", i * 6, line.as_str());
    }
}

#[cfg(not(feature = "usb-log"))]
fn log_fingerprint(_: &OsFingerprint, _: TargetOs) {}

// ------------------------------------------------------ driver wrapper ---

/// A USB `Driver` whose control pipe reports every SETUP packet to the OS
/// fingerprint. Everything else is the wrapped driver's.
pub struct SniffDriver<D>(pub D);

pub struct SniffControlPipe<C>(C);

impl<'d, D: driver::Driver<'d>> driver::Driver<'d> for SniffDriver<D> {
    type EndpointOut = D::EndpointOut;
    type EndpointIn = D::EndpointIn;
    type ControlPipe = SniffControlPipe<D::ControlPipe>;
    type Bus = D::Bus;

    fn alloc_endpoint_out(
        &mut self,
        ep_type: EndpointType,
        ep_addr: Option<EndpointAddress>,
        max_packet_size: u16,
        interval_ms: u8,
    ) -> Result<Self::EndpointOut, EndpointAllocError> {
        self.0.alloc_endpoint_out(ep_type, ep_addr, max_packet_size, interval_ms)
    }

    fn alloc_endpoint_in(
        &mut self,
        ep_type: EndpointType,
        ep_addr: Option<EndpointAddress>,
        max_packet_size: u16,
        interval_ms: u8,
    ) -> Result<Self::EndpointIn, EndpointAllocError> {
        self.0.alloc_endpoint_in(ep_type, ep_addr, max_packet_size, interval_ms)
    }

    fn start(self, control_max_packet_size: u16) -> (Self::Bus, Self::ControlPipe) {
        let (bus, control) = self.0.start(control_max_packet_size);
        (bus, SniffControlPipe(control))
    }
}

impl<C: driver::ControlPipe> driver::ControlPipe for SniffControlPipe<C> {
    fn max_packet_size(&self) -> usize {
        self.0.max_packet_size()
    }

    async fn setup(&mut self) -> [u8; 8] {
        let s = self.0.setup().await;
        observe(&s);
        s
    }

    async fn data_out(&mut self, buf: &mut [u8], first: bool, last: bool) -> Result<usize, EndpointError> {
        self.0.data_out(buf, first, last).await
    }

    async fn data_in(&mut self, data: &[u8], first: bool, last: bool) -> Result<(), EndpointError> {
        self.0.data_in(data, first, last).await
    }

    async fn accept(&mut self) {
        self.0.accept().await
    }

    async fn reject(&mut self) {
        self.0.reject().await
    }

    async fn accept_set_address(&mut self, addr: u8) {
        self.0.accept_set_address(addr).await
    }
}
