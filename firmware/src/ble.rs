//! BLE peripheral: TrouBLE host on Nordic's SoftDevice Controller.
//!
//! One connection at a time. The custom GATT service carries link frames
//! (`hidcast_proto::frame`): the central writes to TX, we notify on RX. All
//! protocol logic lives in `hidcast_proto::session::DeviceEndpoint`; this
//! module is transport glue plus the receiver-side policy:
//!
//! - decoded HID messages go to `cmd::HID_CMDS`; every valid frame of an
//!   active session feeds the link failsafe; disconnect / session error /
//!   abandoned handshake → `link_lost()` (release all) and a session reset;
//! - handshake rate limiting (5 failures in 60 s → Hellos are answered with
//!   `Reject(RateLimited)` for 30 s) and disconnecting centrals that keep
//!   sending garbage;
//! - keyboard LED and USB status changes are pushed to the host.
//!
//! Advertising: flags + 128-bit service UUID in the advertisement; the
//! manufacturer data (salted PSK tag, re-randomised at boot and every 15 min)
//! and the generic name "HIDCast" in the scan response (both together don't
//! fit in 31 bytes next to the UUID). The random static address is also
//! fresh every boot.

use core::cell::{Cell, RefCell};

use embassy_executor::Spawner;
use embassy_futures::join::join;
use embassy_futures::select::{Either, Either4, select, select4};
use embassy_nrf::Peri;
use embassy_nrf::peripherals::RNG;
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::mutex::Mutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer, with_timeout};
use hidcast_proto::adv;
use hidcast_proto::frame::{KIND_HANDSHAKE, MAX_FRAME_LEN, MIN_ATT_MTU, decode_handshake, encode_handshake};
use hidcast_proto::msg::{DeviceMsg, HandshakeD2H, HostMsg, NONCE_LEN, RejectReason};
use hidcast_proto::session::{DeviceEndpoint, SessionError};
use nrf_sdc::mpsl::{self, MultiprotocolServiceLayer};
use nrf_sdc::{self as sdc, SoftdeviceController};
use static_cell::StaticCell;
use trouble_host::prelude::*;

use crate::cmd::{self, HID_CMDS, HidCommand};
use crate::led::{self, Link};
use crate::rng::{self, HwRng};
use crate::{keypage, usb};

type Ctrl = SoftdeviceController<'static>;
type Pool = DefaultPacketPool;
type Conn = GattConnection<'static, 'static, Pool>;
type BleStack = Stack<'static, Ctrl, Pool>;

/// GAP device name. Deliberately generic: nothing that identifies the site.
const DEVICE_NAME: &str = "HIDCast";

/// Re-randomise the advertising salt this often while advertising.
const SALT_ROTATE: Duration = Duration::from_secs(15 * 60);
const ADV_INTERVAL_MIN: Duration = Duration::from_millis(100);
const ADV_INTERVAL_MAX: Duration = Duration::from_millis(150);

/// Hello → Confirm must complete within this time.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
const FAIL_WINDOW: Duration = Duration::from_secs(60);
const FAIL_LIMIT: usize = 5;
const LOCKOUT: Duration = Duration::from_secs(30);
/// Bad frames on one connection before we drop the central.
const GARBAGE_DISCONNECT: u8 = 4;
/// SyncAck waits at most this long for the HID queues to drain.
const SYNC_DRAIN_MAX: Duration = Duration::from_millis(100);
const IDENTIFY_MS: u32 = 2000;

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

/// MPSL low-frequency clock: the calibrated internal RC by default (not
/// every nice!nano clone fits the 32.768 kHz crystal); feature `lfxo`
/// switches to the crystal. Must match `embassy_nrf::config::lfclk_source`.
pub fn lfclk_cfg() -> mpsl::raw::mpsl_clock_lfclk_cfg_t {
    #[cfg(not(feature = "lfxo"))]
    {
        mpsl::raw::mpsl_clock_lfclk_cfg_t {
            source: mpsl::raw::MPSL_CLOCK_LF_SRC_RC as u8,
            rc_ctiv: mpsl::raw::MPSL_RECOMMENDED_RC_CTIV as u8,
            rc_temp_ctiv: mpsl::raw::MPSL_RECOMMENDED_RC_TEMP_CTIV as u8,
            // nRF52 LFRC is ±500 ppm after calibration (PS 5.4.4.4).
            accuracy_ppm: 500,
            skip_wait_lfclk_started: mpsl::raw::MPSL_DEFAULT_SKIP_WAIT_LFCLK_STARTED != 0,
        }
    }
    #[cfg(feature = "lfxo")]
    {
        mpsl::raw::mpsl_clock_lfclk_cfg_t {
            source: mpsl::raw::MPSL_CLOCK_LF_SRC_XTAL as u8,
            rc_ctiv: 0,
            rc_temp_ctiv: 0,
            accuracy_ppm: 50,
            skip_wait_lfclk_started: false,
        }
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

    // Fresh random static address every boot (two MSBs set).
    let mut addr = [0u8; 6];
    rng::fill(&mut addr).await;
    addr[5] |= 0xC0;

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
        loop {
            led::set_link(Link::Advertising);
            let conn = match advertise(&mut peripheral, server).await {
                Ok(Some(conn)) => conn,
                Ok(None) => continue, // salt rotation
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
            link.borrow_mut().end_session(Instant::now());
        }
    };
    match join(run, app).await {}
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

/// Sliding-window handshake failure counter.
struct RateLimiter {
    fails: [Option<Instant>; FAIL_LIMIT],
    next: usize,
    locked_until: Option<Instant>,
}

impl RateLimiter {
    const fn new() -> Self {
        Self { fails: [None; FAIL_LIMIT], next: 0, locked_until: None }
    }

    fn record_failure(&mut self, now: Instant) {
        self.fails[self.next] = Some(now);
        self.next = (self.next + 1) % FAIL_LIMIT;
        let all_recent = self.fails.iter().all(|f| matches!(f, Some(t) if now.duration_since(*t) <= FAIL_WINDOW));
        if all_recent {
            crate::dlog!("ble: rate limited");
            self.locked_until = Some(now + LOCKOUT);
            self.fails = [None; FAIL_LIMIT];
        }
    }

    fn locked(&mut self, now: Instant) -> bool {
        match self.locked_until {
            Some(t) if now < t => true,
            Some(_) => {
                self.locked_until = None;
                false
            }
            None => false,
        }
    }
}

/// Session state that outlives connections (the rate limiter must survive a
/// reconnecting attacker).
struct LinkState {
    ep: DeviceEndpoint,
    provisioned: bool,
    /// When we sent a Challenge that hasn't been confirmed yet.
    challenge_at: Option<Instant>,
    limiter: RateLimiter,
}

impl LinkState {
    fn new() -> Self {
        let key = keypage::get().as_ref().ok().cloned();
        Self { provisioned: key.is_some(), ep: DeviceEndpoint::new(key), challenge_at: None, limiter: RateLimiter::new() }
    }

    /// Tear down the session: release everything on the target, forget keys,
    /// and count an unfinished handshake as a failure.
    fn end_session(&mut self, now: Instant) {
        cmd::link_lost();
        self.ep.reset();
        if self.challenge_at.take().is_some() {
            self.limiter.record_failure(now);
        }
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
    sync_q: Channel<NoopRawMutex, u32, 8>,
    activated: Signal<NoopRawMutex, ()>,
    garbage: Cell<u8>,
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

    fn garbage(&self) {
        let n = self.garbage.get().saturating_add(1);
        self.garbage.set(n);
        if n >= GARBAGE_DISCONNECT {
            crate::dlog!("ble: too much garbage, disconnecting");
            self.conn.raw().disconnect();
        }
    }
}

async fn serve(stack: &'static BleStack, server: &'static Server<'static>, conn: &Conn, link: &'static RefCell<LinkState>) {
    let ctx = Ctx {
        conn,
        server,
        link,
        tx_lock: Mutex::new(()),
        sync_q: Channel::new(),
        activated: Signal::new(),
        garbage: Cell::new(0),
    };
    select(inbound(&ctx), join(outbound(&ctx), tune_link(stack, conn))).await;
}

/// Ask for a fast, low-latency link. Best effort: the central decides.
async fn tune_link(stack: &'static BleStack, conn: &Conn) {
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
            _ => {}
        }
    }
}

async fn on_frame(ctx: &Ctx<'_>, frame: &mut [u8]) {
    let now = Instant::now();
    let is_hello = frame[0] == KIND_HANDSHAKE;
    let mut nonce = [0u8; NONCE_LEN];
    let mut out = [0u8; MAX_FRAME_LEN];

    if is_hello {
        // A Hello always restarts the handshake: end any current session.
        let (locked, provisioned) = {
            let mut l = ctx.link.borrow_mut();
            l.end_session(now);
            (l.limiter.locked(now), l.provisioned)
        };
        led::set_link(Link::Connected);
        if locked {
            let _g = ctx.tx_lock.lock().await;
            if let Ok(f) = encode_handshake(&HandshakeD2H::Reject(RejectReason::RateLimited), &mut out) {
                let n = f.len();
                ctx.notify(&out[..n]).await;
            }
            ctx.garbage();
            return;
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
            if is_hello {
                let mut l = ctx.link.borrow_mut();
                match decode_handshake::<HandshakeD2H>(&out[..p.reply_len]) {
                    Ok(HandshakeD2H::Challenge { .. }) => l.challenge_at = Some(now),
                    // Wrong dev_id: someone probing with a different key.
                    Ok(HandshakeD2H::Reject(RejectReason::UnknownDevice)) => l.limiter.record_failure(now),
                    _ => {}
                }
            }
            if p.became_active {
                ctx.link.borrow_mut().challenge_at = None;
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
            }
            if let Some(msg) = p.msg {
                handle_msg(ctx, msg).await;
            }
        }
        Err(_e) => {
            drop(_g);
            crate::dlog!("ble: session error {:?}", _e);
            {
                let mut l = ctx.link.borrow_mut();
                let was_active = l.ep.is_active();
                // Counts a failed Confirm (wrong PSK) as a handshake failure.
                l.end_session(now);
                // Forged / replayed / undecodable frames inside a session.
                if was_active && !matches!(_e, SessionError::UnexpectedMessage) {
                    l.limiter.record_failure(now);
                }
            }
            led::set_link(Link::Connected);
            led::auth_failure();
            ctx.garbage();
        }
    }
}

async fn handle_msg(ctx: &Ctx<'_>, msg: HostMsg) {
    match msg {
        HostMsg::Heartbeat | HostMsg::Confirm => {}
        // Never dropped: the host's send() fails without the SyncAck. Back-
        // pressures inbound only if 8 Syncs are already pending.
        HostMsg::Sync(n) => ctx.sync_q.send(n).await,
        HostMsg::Identify => led::identify(IDENTIFY_MS),
        m => {
            if let Some(c) = HidCommand::from_host_msg(&m) {
                HID_CMDS.send(c).await;
            }
        }
    }
}

/// Device → host: LED state, USB status, SyncAck; plus the handshake timeout.
async fn outbound(ctx: &Ctx<'_>) {
    loop {
        let tick = Timer::after_millis(250);
        match select4(usb::hid::KB_LEDS_CHANGED.wait(), usb::STATUS_CHANGED.wait(), ctx.sync_q.receive(), select(ctx.activated.wait(), tick))
            .await
        {
            Either4::First(leds) => ctx.send(DeviceMsg::Leds(leds)).await,
            Either4::Second(()) => ctx.send(DeviceMsg::Status(usb::status())).await,
            Either4::Third(n) => {
                // Best effort: everything received before Sync has left the
                // command channel and the per-interface queues.
                let _ = with_timeout(SYNC_DRAIN_MAX, async {
                    while !cmd::hid_drained() {
                        Timer::after_millis(1).await;
                    }
                })
                .await;
                ctx.send(DeviceMsg::SyncAck(n)).await;
            }
            Either4::Fourth(Either::First(())) => {
                ctx.send(DeviceMsg::Status(usb::status())).await;
                ctx.send(DeviceMsg::Leds(usb::hid::KB_LEDS.load(core::sync::atomic::Ordering::Relaxed))).await;
            }
            Either4::Fourth(Either::Second(())) => {
                let now = Instant::now();
                let mut l = ctx.link.borrow_mut();
                if matches!(l.challenge_at, Some(t) if now.duration_since(t) > HANDSHAKE_TIMEOUT) {
                    crate::dlog!("ble: handshake timed out");
                    l.end_session(now);
                    drop(l);
                    ctx.garbage();
                }
            }
        }
    }
}
