//! BLE peripheral: TrouBLE host on Nordic's SoftDevice Controller.
//!
//! One connection at a time. The custom GATT service carries link frames
//! (`hidcast_proto::frame`): the central writes to TX, we notify on RX. All
//! protocol logic lives in `hidcast_proto::session::DeviceEndpoint`; this
//! module is transport glue plus the receiver-side policy:
//!
//! - decoded HID messages go to `cmd::submit`, tagged with the release epoch
//!   current when their frame was authenticated; every valid frame of an
//!   active session feeds the link failsafe; disconnect / session error /
//!   abandoned handshake → `link_lost()` (synchronous release all, which also
//!   voids anything still queued) and a session reset;
//! - connection hygiene (only one central can be connected, so a squatter
//!   must not keep it): a central must complete the handshake within
//!   `HANDSHAKE_TIMEOUT` of connecting (or of a re-Hello), may try at most
//!   `HELLOS_PER_CONN` handshakes per connection, and is dropped after
//!   `GARBAGE_DISCONNECT` bad frames. Advertising resumes right after;
//! - a short global backoff (`AUTH_BACKOFF`) only after real authentication
//!   failures (bad Confirm / bad MAC), never for wrong-dev_id Hellos, so an
//!   attacker can't lock the owner out for long;
//! - the sealed `EnterBootloader` (the only way into the bootloader in
//!   release builds);
//! - keyboard LED and USB status changes are pushed to the host, and so is
//!   the link quality: the RSSI of the host's packets (HCI Read RSSI),
//!   smoothed and reported on change (see `link_quality`).
//!
//! Advertising: flags + 128-bit service UUID in the advertisement; the
//! manufacturer data (salted PSK tag) and the generic name "HIDCast" in the
//! scan response (both together don't fit in 31 bytes next to the UUID).
//! The salt is fresh for every advertising run and both it and the random
//! static address are re-randomised at boot and every `SALT_ROTATE` while
//! advertising (never during a connection), so the receiver can't be tracked
//! across rotations.

use core::cell::{Cell, RefCell};

use embassy_executor::Spawner;
use embassy_futures::join::join;
use embassy_futures::select::{Either, Either4, select, select3, select4};
use embassy_nrf::Peri;
use embassy_nrf::peripherals::RNG;
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer, with_timeout};
use hidcast_proto::adv;
use hidcast_proto::crypto::CryptoError;
use hidcast_proto::frame::{FrameError, KIND_HANDSHAKE, MAX_FRAME_LEN, MIN_ATT_MTU, encode_handshake};
use hidcast_proto::msg::{
    DeviceMsg, HandshakeD2H, HostMsg, LINK_QUALITY_DELTA_DB, LINK_QUALITY_REFRESH_MS, LINK_QUALITY_SAMPLE_MS, NONCE_LEN,
    RejectReason, feature,
};
use hidcast_proto::session::{DeviceEndpoint, SessionError};
use nrf_sdc::mpsl::{self, MultiprotocolServiceLayer};
use nrf_sdc::{self as sdc, SoftdeviceController};
use static_cell::StaticCell;
use trouble_host::prelude::*;

use crate::cmd::{self, HidCommand};
use crate::led::{self, Link};
use crate::rng::{self, HwRng};
use crate::{board, keypage, usb};

type Ctrl = SoftdeviceController<'static>;
type Pool = DefaultPacketPool;
type Conn = GattConnection<'static, 'static, Pool>;
type BleStack = Stack<'static, Ctrl, Pool>;

/// GAP device name. Deliberately generic: nothing that identifies the site.
const DEVICE_NAME: &str = "HIDCast";

/// Re-randomise the advertising salt and address this often while advertising.
const SALT_ROTATE: Duration = Duration::from_secs(15 * 60);
const ADV_INTERVAL_MIN: Duration = Duration::from_millis(100);
const ADV_INTERVAL_MAX: Duration = Duration::from_millis(150);

/// Connect (or re-Hello) → active session must complete within this time,
/// or the central is disconnected.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
/// Handshake attempts (Hellos) allowed per connection.
const HELLOS_PER_CONN: u8 = 3;
/// After a real authentication failure, Hellos are answered with
/// `Reject(RateLimited)` for this long (all connections).
const AUTH_BACKOFF: Duration = Duration::from_secs(1);
/// Bad frames on one connection before we drop the central.
const GARBAGE_DISCONNECT: u8 = 4;
/// After asking the controller to disconnect, give up waiting for the
/// Disconnected event after this long and go back to advertising.
const CLOSE_GRACE: Duration = Duration::from_secs(1);
/// EnterBootloader: time for the ack notification (and the all-up report)
/// to go out before the reset.
const BOOTLOADER_ACK_DELAY: Duration = Duration::from_millis(300);
/// EnterBootloader: wait at most this long for the all-up reports to be
/// handed to USB (a target that is not polling never takes them).
const RELEASE_DRAIN_MAX: Duration = Duration::from_millis(100);
const IDENTIFY_MS: u32 = 2000;
/// Connection RSSI sampling and reporting (see `link_quality`).
const LQ_SAMPLE: Duration = Duration::from_millis(LINK_QUALITY_SAMPLE_MS as u64);
const LQ_REFRESH: Duration = Duration::from_millis(LINK_QUALITY_REFRESH_MS as u64);
/// HCI Read RSSI: "RSSI is not available".
const RSSI_UNAVAILABLE: i8 = 127;

/// LL data PDU payload (and L2CAP MTU): ATT MTU 247 + 4-byte L2CAP header.
const LL_PAYLOAD: u16 = 251;
/// 251-byte PDU on 1M PHY: (251 + 14) * 8 µs.
const LL_TIME_US: u16 = 2120;
const SDC_TX_BUFFERS: u8 = 3;
const SDC_RX_BUFFERS: u8 = 3;

/// `sdc.h`: SDC_MEM_PER_PERIPHERAL_LINK + SDC_MEM_PERIPHERAL_LINKS_SHARED +
/// SDC_MEM_PER_ADV_SET(31) + SDC_MEM_FAL(8), rounded up to 8.
const fn sdc_mem_size() -> usize {
    const fn buf(size: usize, count: usize) -> usize {
        count * (size + 15) - (27 + 15)
    }
    let link = 923 + buf(LL_PAYLOAD as usize, SDC_TX_BUFFERS as usize) + buf(LL_PAYLOAD as usize, SDC_RX_BUFFERS as usize);
    let total = link + 17 + (5184 + 31 * 18) / 10 + (4 + 8 * 8);
    (total + 7) & !7
}
/// Slack on top of the documented formula: the SDC only *warns* when the
/// buffer is too big, but refuses to start when it is too small.
const SDC_MEM: usize = sdc_mem_size() + 1024;

const _: () = assert!(LL_PAYLOAD as usize == Pool::MTU, "SDC buffers must match the host packet pool");
const _: () = assert!(Pool::MTU - 4 >= MIN_ATT_MTU as usize);

// -------------------------------------------------------------- GATT server

#[gatt_server]
struct Server {
    link: LinkService,
}

#[gatt_service(uuid = adv::SERVICE_UUID)]
struct LinkService {
    /// Host → device frames.
    #[characteristic(uuid = adv::TX_CHAR_UUID, write, write_without_response)]
    tx: heapless::Vec<u8, MAX_FRAME_LEN>,
    /// Device → host frames.
    #[characteristic(uuid = adv::RX_CHAR_UUID, notify)]
    rx: heapless::Vec<u8, MAX_FRAME_LEN>,
}

// --------------------------------------------------------------- bring-up

/// MPSL low-frequency clock, as chosen by [`crate::clock::choose`]: the
/// 32.768 kHz crystal when the board has one, else the calibrated internal
/// RC. Must match `embassy_nrf::config::lfclk_source`.
pub fn lfclk_cfg(lf: hidcast_proto::usb::LfClock) -> mpsl::raw::mpsl_clock_lfclk_cfg_t {
    match lf {
        hidcast_proto::usb::LfClock::Rc => mpsl::raw::mpsl_clock_lfclk_cfg_t {
            source: mpsl::raw::MPSL_CLOCK_LF_SRC_RC as u8,
            rc_ctiv: mpsl::raw::MPSL_RECOMMENDED_RC_CTIV as u8,
            rc_temp_ctiv: mpsl::raw::MPSL_RECOMMENDED_RC_TEMP_CTIV as u8,
            // nRF52 LFRC is ±500 ppm after calibration (PS 5.4.4.4).
            accuracy_ppm: 500,
            skip_wait_lfclk_started: mpsl::raw::MPSL_DEFAULT_SKIP_WAIT_LFCLK_STARTED != 0,
        },
        hidcast_proto::usb::LfClock::Crystal => mpsl::raw::mpsl_clock_lfclk_cfg_t {
            source: mpsl::raw::MPSL_CLOCK_LF_SRC_XTAL as u8,
            rc_ctiv: 0,
            rc_temp_ctiv: 0,
            accuracy_ppm: 50,
            skip_wait_lfclk_started: false,
        },
    }
}

#[embassy_executor::task]
pub async fn mpsl_task(mpsl: &'static MultiprotocolServiceLayer<'static>) -> ! {
    mpsl.run().await
}

/// Ask the MPSL to keep the 32 MHz crystal running permanently (USB needs
/// it). The MPSL owns the CLOCK peripheral, so starting HFXO behind its back
/// would get it stopped again after the next radio event.
pub async fn request_hfxo(mpsl: &'static MultiprotocolServiceLayer<'static>) -> Option<mpsl::Hfclk> {
    let guard = mpsl.request_hfclk().await.ok()?;
    // HFXO start-up is ~0.4 ms typ.; don't hang USB if the callback never comes.
    let _ = with_timeout(Duration::from_millis(100), mpsl::Hfclk::wait()).await;
    Some(guard)
}

/// Fallback when the MPSL failed to initialise: start HFXO directly so USB
/// still works (BLE is off in that case).
pub fn start_hfxo_raw() {
    let r = embassy_nrf::pac::CLOCK;
    r.events_hfclkstarted().write_value(0);
    r.tasks_hfclkstart().write_value(1);
    while r.events_hfclkstarted().read() == 0 {}
}

/// Build the SoftDevice Controller and spawn the BLE task. Errors are
/// non-fatal: the receiver keeps working as a USB device.
pub fn start(
    spawner: &Spawner,
    mpsl: &'static MultiprotocolServiceLayer<'static>,
    sdc_p: sdc::Peripherals<'static>,
    rng_p: Peri<'static, RNG>,
) -> Result<(), ()> {
    static RNG_CELL: StaticCell<HwRng> = StaticCell::new();
    static MEM: StaticCell<sdc::Mem<SDC_MEM>> = StaticCell::new();
    let rng = RNG_CELL.init(HwRng::new(rng_p));

    // Each step tagged so a failure is visible in the `usb-log` stage logger.
    fn fail<E: core::fmt::Debug>(code: u8) -> impl FnOnce(E) {
        move |_e| {
            crate::dlog!("sdc: builder step 0x{:02x} failed: {:?}", code, _e);
            stage(code);
        }
    }
    let builder = sdc::Builder::new().map_err(fail(0x90))?;
    // No central_count(): the peripheral-only SDC library rejects that config
    // type outright (verified on hardware: step 0x91 failed).
    let builder = builder.peripheral_count(1).map_err(fail(0x92))?;
    let builder = builder.support_adv().support_peripheral().support_dle_peripheral().support_le_2m_phy();
    let builder = builder.support_phy_update_peripheral();
    let builder =
        builder.buffer_cfg(LL_PAYLOAD, LL_PAYLOAD, SDC_TX_BUFFERS, SDC_RX_BUFFERS).map_err(fail(0x93))?;
    if let Err(_e) = builder.required_memory() {
        crate::dlog!("sdc: required_memory failed: {:?}", _e);
    }
    if let Ok(need) = builder.required_memory() {
        crate::dlog!("sdc: needs {} bytes, have {}", need, SDC_MEM);
        if need > SDC_MEM {
            stage(0x82);
            return Err(());
        }
    }
    let sdc = builder.build(sdc_p, rng, mpsl, MEM.init(sdc::Mem::new())).map_err(|_e| {
        crate::dlog!("sdc: build failed {:?}", _e);
        stage(0x83);
    })?;
    stage(2);
    spawner.spawn(ble_task(sdc).map_err(|_| ())?);
    Ok(())
}

/// Bring-up diagnostics: how far BLE start-up got (logged periodically in `usb-log` builds).
/// 1 mpsl ok, 2 sdc built, 3 task started, 4 gatt ok, 5 advertise called, 6 advertising,
/// 7 connected; 0x8x = failure at that step.
pub static STAGE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
pub fn stage(v: u8) {
    STAGE.store(v, core::sync::atomic::Ordering::Relaxed);
}

#[cfg(feature = "usb-log")]
#[embassy_executor::task]
pub async fn stage_logger() -> ! {
    let mut n = 0u32;
    loop {
        Timer::after_secs(2).await;
        n += 1;
        crate::dlog!("[{}] ble stage 0x{:02x}", n, STAGE.load(core::sync::atomic::Ordering::Relaxed));
    }
}

#[embassy_executor::task]
async fn ble_task(sdc: Ctrl) -> ! {
    stage(3);
    static RESOURCES: StaticCell<HostResources<Pool, 1, 2>> = StaticCell::new();
    static STACK: StaticCell<BleStack> = StaticCell::new();
    static SERVER: StaticCell<Server<'static>> = StaticCell::new();
    static LINK: StaticCell<RefCell<LinkState>> = StaticCell::new();

    // Fresh random static address every boot.
    let addr = random_static_addr().await;

    let stack: &'static BleStack = STACK.init(
        trouble_host::new(sdc, RESOURCES.init(HostResources::new())).set_random_address(Address::random(addr)).build(),
    );
    let mut runner = stack.runner();
    let mut peripheral = stack.peripheral();

    let server: &'static Server<'static> = match Server::new_default(DEVICE_NAME) {
        Ok(s) => {
            stage(4);
            SERVER.init(s)
        }
        Err(_) => loop {
            stage(0x84);
            crate::dlog!("ble: GATT table build failed");
            Timer::after_secs(3600).await;
        },
    };
    let link: &'static RefCell<LinkState> = LINK.init(RefCell::new(LinkState::new()));

    let run = async {
        loop {
            if let Err(_e) = runner.run().await {
                crate::dlog!("ble: runner error {:?}", _e);
                Timer::after_millis(100).await;
            }
        }
    };
    let app = async {
        let mut rotate_addr = false;
        loop {
            if core::mem::take(&mut rotate_addr) {
                rotate_address(stack).await;
            }
            led::set_link(Link::Advertising);
            let conn = match advertise(&mut peripheral, server).await {
                Ok(Some(conn)) => conn,
                Ok(None) => {
                    // Rotation due: new address now, new salt in advertise().
                    rotate_addr = true;
                    continue;
                }
                Err(()) => {
                    led::set_link(Link::Idle);
                    Timer::after_secs(1).await;
                    continue;
                }
            };
            crate::dlog!("ble: connected");
            stage(7);
            led::set_link(Link::Connected);
            serve(stack, server, &conn, link).await;
            crate::dlog!("ble: disconnected");
            link.borrow_mut().end_session();
        }
    };
    match join(run, app).await {}
}

/// Random static address: 48 random bits with the two MSBs set (Core 5.4
/// Vol 6 Part B §1.3.2.1).
async fn random_static_addr() -> [u8; 6] {
    let mut addr = [0u8; 6];
    rng::fill(&mut addr).await;
    addr[5] |= 0xC0;
    addr
}

/// Switch to a fresh random static address. Only while not advertising and
/// not connected: the controller refuses (Command Disallowed) while the
/// previous advertising set is still being stopped, so retry briefly; on
/// failure the old address stays.
async fn rotate_address(stack: &'static BleStack) {
    use bt_hci::cmd::le::LeSetRandomAddr;
    use bt_hci::param::BdAddr;
    let addr = random_static_addr().await;
    for _ in 0..20 {
        if stack.command(LeSetRandomAddr::new(BdAddr::new(addr))).await.is_ok() {
            crate::dlog!("ble: address rotated");
            return;
        }
        Timer::after_millis(25).await;
    }
    crate::dlog!("ble: address rotation failed; keeping the old one");
}

/// Advertise until a central connects (`Some`) or the salt is due for
/// rotation (`None`).
async fn advertise(
    peripheral: &mut Peripheral<'static, Ctrl, Pool>,
    server: &'static Server<'static>,
) -> Result<Option<Conn>, ()> {
    stage(5);
    let mut salt = [0u8; adv::SALT_LEN];
    rng::fill(&mut salt).await;
    let mfg = match keypage::get() {
        Ok(k) => adv::encode_mfg_data(&k.psk, &salt),
        Err(_) => adv::encode_unprovisioned_mfg_data(),
    };
    let uuid = adv::SERVICE_UUID.to_le_bytes();

    let mut adv_data = [0u8; 31];
    let adv_len = AdStructure::encode_slice(
        &[AdStructure::Flags(LE_GENERAL_DISCOVERABLE | BR_EDR_NOT_SUPPORTED), AdStructure::CompleteServiceUuids128(&[uuid])],
        &mut adv_data,
    )
    .map_err(|_| ())?;
    let mut scan_data = [0u8; 31];
    let scan_len = AdStructure::encode_slice(
        &[
            AdStructure::ManufacturerSpecificData { company_identifier: adv::COMPANY_ID, payload: &mfg },
            AdStructure::CompleteLocalName(DEVICE_NAME.as_bytes()),
        ],
        &mut scan_data,
    )
    .map_err(|_| ())?;

    let params =
        AdvertisementParameters { interval_min: ADV_INTERVAL_MIN, interval_max: ADV_INTERVAL_MAX, ..Default::default() };
    let advertiser = peripheral
        .advertise(
            &params,
            Advertisement::ConnectableScannableUndirected {
                adv_data: &adv_data[..adv_len],
                scan_data: &scan_data[..scan_len],
            },
        )
        .await
        .map_err(|_e| {
            crate::dlog!("ble: advertise failed {:?}", _e);
            stage(0x86);
        })?;
    stage(6);
    // Dropping the advertiser on timeout stops advertising.
    match select(advertiser.accept(), Timer::after(SALT_ROTATE)).await {
        Either::First(Ok(conn)) => conn.with_attribute_server(server).map(Some).map_err(|_| ()),
        Either::First(Err(_e)) => {
            crate::dlog!("ble: accept failed {:?}", _e);
            stage(0x87);
            Err(())
        }
        Either::Second(()) => Ok(None),
    }
}

// ------------------------------------------------------------ link policy

/// Session state that outlives connections.
struct LinkState {
    ep: DeviceEndpoint,
    provisioned: bool,
    /// Hellos are refused until then (set by real authentication failures).
    backoff_until: Option<Instant>,
}

impl LinkState {
    fn new() -> Self {
        let key = keypage::get().as_ref().ok().cloned();
        Self { provisioned: key.is_some(), ep: DeviceEndpoint::new(key), backoff_until: None }
    }

    /// Tear down the session: release everything on the target (right now,
    /// voiding anything still queued) and forget the session keys.
    fn end_session(&mut self) {
        cmd::link_lost();
        self.ep.reset();
    }

    fn backing_off(&mut self, now: Instant) -> bool {
        match self.backoff_until {
            Some(t) if now < t => true,
            Some(_) => {
                self.backoff_until = None;
                false
            }
            None => false,
        }
    }

    /// A Confirm or in-session frame failed authentication.
    fn auth_failed(&mut self, now: Instant) {
        crate::dlog!("ble: authentication failure; backing off");
        self.backoff_until = Some(now + AUTH_BACKOFF);
    }
}

/// Per-connection context shared by the inbound and outbound halves.
struct Ctx<'a> {
    conn: &'a Conn,
    server: &'static Server<'static>,
    link: &'static RefCell<LinkState>,
    /// Held from sealing a frame until its notification is queued, so frames
    /// leave in counter order (the host rejects non-increasing counters).
    tx_lock: Mutex<NoopRawMutex, ()>,
    activated: Signal<NoopRawMutex, ()>,
    /// A session became active: restart link-quality reporting.
    lq_restart: Signal<NoopRawMutex, ()>,
    garbage: Cell<u8>,
    /// Handshake attempts on this connection.
    hellos: Cell<u8>,
    /// The session must be active by then (None while it is).
    deadline: Cell<Option<Instant>>,
    /// When we asked the controller to disconnect.
    closing: Cell<Option<Instant>>,
}

impl Ctx<'_> {
    async fn notify(&self, frame: &[u8]) {
        let _ = self.server.link.rx.notify_raw(self.conn, frame, false).await;
    }

    async fn send(&self, msg: DeviceMsg) {
        let _g = self.tx_lock.lock().await;
        let mut out = [0u8; MAX_FRAME_LEN];
        let n = match self.link.borrow_mut().ep.seal(&msg, &mut out) {
            Ok(f) => f.len(),
            Err(_) => return, // not active
        };
        self.notify(&out[..n]).await;
    }

    async fn send_handshake(&self, msg: &HandshakeD2H) {
        let _g = self.tx_lock.lock().await;
        let mut out = [0u8; MAX_FRAME_LEN];
        if let Ok(f) = encode_handshake(msg, &mut out) {
            let n = f.len();
            self.notify(&out[..n]).await;
        }
    }

    /// Drop the central (idempotent). `serve` returns once the controller
    /// reports the disconnect, or after `CLOSE_GRACE` at the latest.
    fn close(&self) {
        if self.closing.get().is_none() {
            self.closing.set(Some(Instant::now()));
            self.conn.raw().disconnect();
        }
    }

    fn garbage(&self) {
        let n = self.garbage.get().saturating_add(1);
        self.garbage.set(n);
        if n >= GARBAGE_DISCONNECT {
            crate::dlog!("ble: too much garbage, disconnecting");
            self.close();
        }
    }
}

async fn serve(stack: &'static BleStack, server: &'static Server<'static>, conn: &Conn, link: &'static RefCell<LinkState>) {
    let ctx = Ctx {
        conn,
        server,
        link,
        tx_lock: Mutex::new(()),
        activated: Signal::new(),
        lq_restart: Signal::new(),
        garbage: Cell::new(0),
        hellos: Cell::new(0),
        // Counted from the connection, so a central that never writes is
        // dropped too.
        deadline: Cell::new(Some(Instant::now() + HANDSHAKE_TIMEOUT)),
        closing: Cell::new(None),
    };
    select3(inbound(&ctx), join(outbound(&ctx), tune_link(stack, conn)), link_quality(stack, &ctx)).await;
}

/// Smoothed connection RSSI: an EMA with α = 1/4, kept in quarter-dB.
#[derive(Default)]
struct RssiFilter {
    q4: Option<i16>,
}

impl RssiFilter {
    fn update(&mut self, rssi: i8) -> i8 {
        let x = i16::from(rssi) * 4;
        let q4 = match self.q4 {
            None => x,
            Some(q) => q + (x - q) / 4,
        };
        self.q4 = Some(q4);
        // Round to the nearest dB (q4 / 4, half away from zero).
        let r = if q4 < 0 { (q4 - 2) / 4 } else { (q4 + 2) / 4 };
        r.clamp(i16::from(i8::MIN), i16::from(i8::MAX)) as i8
    }
}

/// While a session is active, read the connection RSSI (HCI LE Read RSSI,
/// one short command to the controller) every `LQ_SAMPLE`, smooth it, and
/// report `LinkQuality` on the session's first sample, on a change of
/// `LINK_QUALITY_DELTA_DB`, and at least every `LQ_REFRESH`. A new session
/// starts over. Never returns.
async fn link_quality(stack: &'static BleStack, ctx: &Ctx<'_>) {
    let mut filter = RssiFilter::default();
    let mut last: Option<(i8, Instant)> = None;
    loop {
        if let Either::Second(()) = select(Timer::after(LQ_SAMPLE), ctx.lq_restart.wait()).await {
            filter = RssiFilter::default();
            last = None;
            // Let the host's first sealed frames through before sampling.
            Timer::after_millis(200).await;
        }
        if !ctx.link.borrow().ep.is_active() || ctx.closing.get().is_some() {
            filter = RssiFilter::default();
            last = None;
            continue;
        }
        let rssi = match ctx.conn.raw().rssi(stack).await {
            Ok(r) if r != RSSI_UNAVAILABLE => r,
            _ => continue,
        };
        let smooth = filter.update(rssi);
        let now = Instant::now();
        let due = match last {
            None => true,
            Some((v, t)) => {
                smooth.abs_diff(v) >= LINK_QUALITY_DELTA_DB || now.saturating_duration_since(t) >= LQ_REFRESH
            }
        };
        if due {
            crate::dlog!("ble: rssi {} (smoothed {})", rssi, smooth);
            ctx.send(DeviceMsg::LinkQuality { rssi: smooth }).await;
            last = Some((smooth, now));
        }
    }
}

/// Dev log: the connection parameters in effect. The central chooses them,
/// and a phone doesn't show them, so this is where they can be read.
fn log_conn_params(_when: &str, _interval: Duration, _latency: u16, _timeout: Duration) {
    crate::dlog!(
        "ble: conn params {}: interval {} us, latency {}, supervision timeout {} ms",
        _when,
        _interval.as_micros(),
        _latency,
        _timeout.as_millis()
    );
}

/// Ask for a fast, low-latency link. Best effort: the central decides.
async fn tune_link(stack: &'static BleStack, conn: &Conn) {
    let p = conn.raw().params();
    log_conn_params("at connect", p.conn_interval, p.peripheral_latency, p.supervision_timeout);
    Timer::after_millis(50).await;
    let _ = conn.raw().update_data_length(stack, LL_PAYLOAD, LL_TIME_US).await;
    let params = RequestedConnParams {
        min_connection_interval: Duration::from_micros(7_500),
        max_connection_interval: Duration::from_millis(15),
        max_latency: 0,
        supervision_timeout: Duration::from_secs(2),
        ..Default::default()
    };
    let _ = conn.raw().update_connection_params(stack, &params).await;
    Timer::after_secs(1).await;
    crate::dlog!("ble: att mtu {}", conn.raw().att_mtu());
    let p = conn.raw().params();
    log_conn_params("after 1 s", p.conn_interval, p.peripheral_latency, p.supervision_timeout);
}

/// GATT events: TX writes carry frames.
async fn inbound(ctx: &Ctx<'_>) {
    let tx_handle = ctx.server.link.tx.handle;
    loop {
        match ctx.conn.next().await {
            GattConnectionEvent::Disconnected { .. } => return,
            GattConnectionEvent::Gatt { event: GattEvent::Write(w) } if w.handle() == tx_handle => {
                let mut frame = [0u8; MAX_FRAME_LEN];
                let len = w.with_data(|offset, d| {
                    (offset == 0 && !d.is_empty() && d.len() <= MAX_FRAME_LEN).then(|| {
                        frame[..d.len()].copy_from_slice(d);
                        d.len()
                    })
                });
                // Write Request → Write Response; Write Command → nothing.
                let reply =
                    if len.is_some() { w.accept_unprocessed() } else { w.reject(AttErrorCode::INVALID_ATTRIBUTE_VALUE_LENGTH) };
                if let Ok(r) = reply {
                    r.send().await;
                }
                match len {
                    Some(n) => on_frame(ctx, &mut frame[..n]).await,
                    None => ctx.garbage(),
                }
            }
            GattConnectionEvent::Gatt { event } => {
                if let Ok(r) = event.accept() {
                    r.send().await;
                }
            }
            GattConnectionEvent::ConnectionParamsUpdated { conn_interval, peripheral_latency, supervision_timeout } => {
                log_conn_params("updated", conn_interval, peripheral_latency, supervision_timeout);
            }
            _ => {}
        }
    }
}

async fn on_frame(ctx: &Ctx<'_>, frame: &mut [u8]) {
    let is_hello = frame[0] == KIND_HANDSHAKE;
    let mut nonce = [0u8; NONCE_LEN];
    let mut out = [0u8; MAX_FRAME_LEN];

    if is_hello {
        // A Hello always restarts the handshake: end any current session.
        let (backoff, provisioned) = {
            let mut l = ctx.link.borrow_mut();
            l.end_session();
            (l.backing_off(Instant::now()), l.provisioned)
        };
        led::set_link(Link::Connected);
        let n = ctx.hellos.get().saturating_add(1);
        ctx.hellos.set(n);
        if backoff || n > HELLOS_PER_CONN {
            crate::dlog!("ble: refusing Hello (backoff {}, attempt {})", backoff, n);
            ctx.send_handshake(&HandshakeD2H::Reject(RejectReason::RateLimited)).await;
            ctx.close();
            return;
        }
        // A re-Hello after an active session gets a fresh deadline; the
        // attempt limit above bounds how often that can happen.
        if ctx.deadline.get().is_none() {
            ctx.deadline.set(Some(Instant::now() + HANDSHAKE_TIMEOUT));
        }
        // Only a provisioned receiver can answer with a Challenge, which is
        // the only path that consumes the nonce (rejections never do).
        if provisioned {
            rng::fill(&mut nonce).await;
        }
    }

    let _g = ctx.tx_lock.lock().await;
    // `nonce` is fresh hardware randomness for every Hello; DeviceEndpoint
    // ignores it for every other frame kind.
    let res = ctx.link.borrow_mut().ep.on_frame(frame, &nonce, &mut out);
    match res {
        Ok(p) => {
            // The epoch this frame was accepted in: if the link is lost or
            // the watchdog fires before its command is queued, it's dropped.
            let epoch = cmd::epoch();
            if p.became_active {
                ctx.deadline.set(None);
                ctx.garbage.set(0);
                led::set_link(Link::SessionActive);
                crate::dlog!("ble: session active");
            }
            if ctx.link.borrow().ep.is_active() {
                cmd::link_feed();
            }
            if p.reply_len > 0 {
                ctx.notify(&out[..p.reply_len]).await;
            }
            drop(_g);
            if p.became_active {
                ctx.activated.signal(());
                ctx.lq_restart.signal(());
            }
            if let Some(msg) = p.msg {
                handle_msg(ctx, msg, epoch).await;
            }
        }
        Err(e) => {
            drop(_g);
            crate::dlog!("ble: session error {:?}", e);
            {
                let mut l = ctx.link.borrow_mut();
                l.end_session();
                // Only real authentication failures (a Confirm or in-session
                // frame with a bad MAC) back off; replays, garbage and
                // out-of-state frames just count as garbage.
                if matches!(e, SessionError::Frame(FrameError::Crypto(CryptoError::Auth))) {
                    l.auth_failed(Instant::now());
                }
            }
            // The session is gone; the central must start over within the
            // usual time.
            if ctx.deadline.get().is_none() {
                ctx.deadline.set(Some(Instant::now() + HANDSHAKE_TIMEOUT));
            }
            led::set_link(Link::Connected);
            led::auth_failure();
            ctx.garbage();
        }
    }
}

async fn handle_msg(ctx: &Ctx<'_>, msg: HostMsg, epoch: u32) {
    match msg {
        HostMsg::Heartbeat | HostMsg::Confirm => {}
        // Through the command path like the reports, so it stays in order
        // with them. `outbound` sends the SyncAck when (and if) the reports
        // before it have reached the target.
        HostMsg::Sync(n) => cmd::submit_sync(epoch, n).await,
        HostMsg::Identify => led::identify(IDENTIFY_MS),
        HostMsg::Controlling(on) => led::set_controlled(on),
        HostMsg::Wake => usb::wake_target(),
        HostMsg::EnterBootloader => enter_bootloader(ctx).await,
        m => {
            if let Some(c) = HidCommand::from_host_msg(&m) {
                // Keys only: a mouse in motion would flicker without end.
                if matches!(c, HidCommand::Keyboard(_) | HidCommand::Consumer(_) | HidCommand::System(_)) {
                    led::key_activity();
                }
                // A key or button going down wakes a sleeping target, as on
                // a USB keyboard. The press itself is dropped with every
                // other report for a suspended target. Not for mouse
                // movement: a nudge of the mouse should not wake a computer.
                if match c {
                    HidCommand::Keyboard(r) => !r.is_empty(),
                    HidCommand::Consumer(u) => u != 0,
                    HidCommand::System(u) => u != 0,
                    HidCommand::Mouse(m) => m.buttons != 0,
                    HidCommand::ReleaseAll => false,
                } {
                    usb::wake_target();
                }
                cmd::submit(epoch, c).await;
            }
        }
    }
}

/// Sealed `EnterBootloader` from an authenticated host: ack, release
/// everything, drop the link, reset into the bootloader. Never returns.
async fn enter_bootloader(ctx: &Ctx<'_>) -> ! {
    crate::dlog!("ble: EnterBootloader");
    ctx.send(DeviceMsg::EnteringBootloader).await;
    ctx.link.borrow_mut().end_session();
    // Let the all-up reports reach USB and the ack go out over the air.
    let _ = with_timeout(RELEASE_DRAIN_MAX, async {
        while !cmd::hid_drained() {
            Timer::after_millis(1).await;
        }
    })
    .await;
    Timer::after(BOOTLOADER_ACK_DELAY).await;
    ctx.conn.raw().disconnect();
    Timer::after_millis(100).await;
    board::reset_to_bootloader()
}

/// Device → host: LED state, USB status, target OS, SyncAck; plus the handshake
/// deadline and the disconnect grace period. Returns when the connection
/// should be abandoned.
async fn outbound(ctx: &Ctx<'_>) {
    loop {
        let tick = Timer::after_millis(250);
        let usb_changed = select(usb::STATUS_CHANGED.wait(), usb::os::OS_CHANGED.wait());
        match select4(usb::hid::KB_LEDS_CHANGED.wait(), usb_changed, cmd::next_sync_ack(), select(ctx.activated.wait(), tick))
            .await
        {
            Either4::First(leds) => ctx.send(DeviceMsg::Leds(leds)).await,
            Either4::Second(Either::First(())) => {
                ctx.send(DeviceMsg::Status(usb::status())).await;
                ctx.send(DeviceMsg::CanWake(usb::can_wake())).await;
            }
            Either4::Second(Either::Second(os)) => ctx.send(DeviceMsg::TargetOs(os)).await,
            // The reports before Sync(n) have reached the target. A Sync
            // whose reports did not make it never shows up here: the host
            // gets no answer and fails the step on its own timeout. Waiting
            // for it does not hold up this loop.
            Either4::Third(n) => ctx.send(DeviceMsg::SyncAck(n)).await,
            Either4::Fourth(Either::First(())) => {
                // First, so the app knows what it may send before it does.
                ctx.send(DeviceMsg::Features(feature::CONTROLLING)).await;
                ctx.send(DeviceMsg::Status(usb::status())).await;
                ctx.send(DeviceMsg::CanWake(usb::can_wake())).await;
                ctx.send(DeviceMsg::TargetOs(usb::os::target_os())).await;
                ctx.send(DeviceMsg::Leds(usb::hid::KB_LEDS.load(core::sync::atomic::Ordering::Relaxed))).await;
            }
            Either4::Fourth(Either::Second(())) => {
                // `now` is taken here, after the await: never older than the
                // stored instants (saturating math anyway).
                let now = Instant::now();
                if let Some(t) = ctx.closing.get() {
                    if now.saturating_duration_since(t) > CLOSE_GRACE {
                        crate::dlog!("ble: no disconnect event; abandoning the connection");
                        return;
                    }
                } else if matches!(ctx.deadline.get(), Some(t) if now >= t) {
                    crate::dlog!("ble: no session within the handshake timeout; disconnecting");
                    ctx.link.borrow_mut().end_session();
                    ctx.close();
                }
            }
        }
    }
}
