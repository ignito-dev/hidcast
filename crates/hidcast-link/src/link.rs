//! The link actor: connect → handshake → coalescing sender, with heartbeat
//! and auto-reconnect.
//!
//! The actor keeps the *desired* state (latest keyboard snapshot, consumer
//! and system usages) and only turns it into frames when the write queue has
//! room (at most [`LinkConfig::max_in_flight`] frames queued or being
//! written). A burst of updates therefore collapses into the newest snapshot,
//! and mouse motion stays in its accumulator ([`MouseSource`]) until a write
//! slot frees up, so a slow link never builds a backlog of stale motion.
//! Keys and buttons are full state snapshots, so a lost frame heals with the
//! next one. When nothing else is due, a `Heartbeat` goes out every
//! [`LinkConfig::heartbeat`].
//!
//! Frames go to the transport strictly in order through one writer task; the
//! completion of each write is the pacing signal.

use std::fmt;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use hidcast_capture::{HidKey, MouseHandle};
use hidcast_proto::crypto::Psk;
use hidcast_proto::frame::{KIND_HANDSHAKE, MAX_FRAME_LEN};
use hidcast_proto::hid::{KeyboardReport, KeyboardState, MouseAccumulator, MouseReport};
use hidcast_proto::msg::{DeviceMsg, DeviceStatus, HEARTBEAT_INTERVAL_MS, HostMsg, NONCE_LEN, RejectReason, TargetOs};
use hidcast_proto::session::{HostEndpoint, SessionError};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, sleep, sleep_until, timeout};

use hidcast_capture::layout::Layout;
use crate::transport::{Connection, Connector, Transport};
use crate::{LinkError, Result};

// ------------------------------------------------------------ public types ---

/// Where the link pulls coalesced mouse state from when it has room to send.
pub trait MouseSource: Send + Sync + 'static {
    /// One report's worth of pending state, or `None` if nothing is pending.
    fn take(&self) -> Option<MouseReport>;
    fn is_pending(&self) -> bool;
}

impl MouseSource for MouseHandle {
    fn take(&self) -> Option<MouseReport> {
        MouseHandle::take(self)
    }
    fn is_pending(&self) -> bool {
        MouseHandle::is_pending(self)
    }
}

impl MouseSource for Mutex<MouseAccumulator> {
    fn take(&self) -> Option<MouseReport> {
        self.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
    fn is_pending(&self) -> bool {
        self.lock().unwrap_or_else(|e| e.into_inner()).is_pending()
    }
}

#[derive(Clone)]
pub struct LinkConfig {
    pub dev_id: u64,
    pub psk: Psk,
    /// Frames queued or being written at once (default 2).
    pub max_in_flight: usize,
    /// Idle keep-alive interval (default [`HEARTBEAT_INTERVAL_MS`]).
    pub heartbeat: Duration,
    /// Limit for one [`Connector::connect`] call, scan included (default 20 s).
    pub connect_timeout: Duration,
    /// Hello → active (default 3 s).
    pub handshake_timeout: Duration,
    /// Reconnect backoff: starts at `backoff_min`, doubles up to `backoff_max`.
    pub backoff_min: Duration,
    pub backoff_max: Duration,
    /// Wait at least this long after the receiver says `RateLimited`.
    pub rate_limited_backoff: Duration,
    /// Reconnect after a drop (default true). `false` stops after the first
    /// session ends.
    pub reconnect: bool,
    /// How long [`LinkHandle::sync`] waits for `SyncAck` (default 1 s).
    pub sync_timeout: Duration,
    /// `type_text`: pause after each key press and each release (default 10 ms).
    pub key_delay: Duration,
    /// `send_chord`: how long the full chord is held (default 30 ms).
    pub chord_hold: Duration,
    /// Give up after this many consecutive `Reject(UnknownDevice |
    /// NotProvisioned | Version)` (default 3). Rejects are plaintext, so a
    /// single one may be forged by an impostor; each is still reported.
    pub fatal_rejects: u32,
    /// How long [`LinkHandle::enter_bootloader`] waits for the ack (default 3 s).
    pub bootloader_timeout: Duration,
}

impl LinkConfig {
    pub fn new(dev_id: u64, psk: Psk) -> Self {
        Self {
            dev_id,
            psk,
            max_in_flight: 2,
            heartbeat: Duration::from_millis(HEARTBEAT_INTERVAL_MS as u64),
            connect_timeout: Duration::from_secs(20),
            handshake_timeout: Duration::from_secs(3),
            backoff_min: Duration::from_millis(250),
            backoff_max: Duration::from_secs(5),
            rate_limited_backoff: Duration::from_secs(2),
            reconnect: true,
            sync_timeout: Duration::from_secs(1),
            key_delay: Duration::from_millis(10),
            chord_hold: Duration::from_millis(30),
            fatal_rejects: 3,
            bootloader_timeout: Duration::from_secs(3),
        }
    }
}

impl fmt::Debug for LinkConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinkConfig")
            .field("dev_id", &format_args!("{:016x}", self.dev_id))
            .field("max_in_flight", &self.max_in_flight)
            .field("heartbeat", &self.heartbeat)
            .field("reconnect", &self.reconnect)
            .field("key_delay", &self.key_delay)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkEvent {
    /// Trying to (re)connect; `attempt` counts from 1 since the last active session.
    Connecting { attempt: u32 },
    /// Handshake complete; input may flow.
    Active,
    /// The session ended (or a connect attempt failed). The receiver's
    /// failsafe releases everything on its side; release the grab locally.
    Disconnected(DisconnectReason),
    /// Keyboard LEDs set by the target ([`hidcast_proto::hid::led`] bits).
    Leds(u8),
    Status(DeviceStatus),
    SyncAck(u32),
    /// Live link quality: smoothed RSSI in dBm that the receiver measures on
    /// our packets. Only while a session is active; a fresh session starts
    /// without one until the receiver's first report.
    LinkQuality(i8),
    /// The receiver's guess at the target PC's OS
    /// ([`hidcast_proto::os_detect`]): once per session right after
    /// [`LinkEvent::Active`] (possibly `Unknown`), then on every change
    /// (re-enumeration: reboot into BIOS/UEFI, KVM switch, re-plug). Older
    /// firmware never sends it, so "no event this session" means
    /// "detection unsupported" rather than `Unknown`. A hint, not truth:
    /// let the user override it per receiver.
    TargetOs(TargetOs),
    /// Something worth showing the user that didn't end the session.
    Error(String),
    /// The actor exited (shutdown, or a rejection that retrying can't fix).
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DisconnectReason {
    ConnectFailed(String),
    HandshakeTimeout,
    HandshakeFailed(String),
    Rejected(RejectReason),
    /// Notifications ended: the BLE connection dropped.
    LinkLost,
    WriteFailed(String),
    /// [`LinkHandle::shutdown`] (or every handle dropped).
    Shutdown,
}

impl DisconnectReason {
    /// Retrying is unlikely to help (wrong receiver, unprovisioned, version
    /// mismatch). The actor still retries a rejection up to
    /// [`LinkConfig::fatal_rejects`] times in a row, since a plaintext
    /// Reject can be forged; [`LinkEvent::Stopped`] marks when it gave up.
    pub fn is_fatal(&self) -> bool {
        matches!(
            self,
            DisconnectReason::Rejected(
                RejectReason::UnknownDevice | RejectReason::NotProvisioned | RejectReason::Version(_)
            ) | DisconnectReason::Shutdown
        )
    }
}

impl fmt::Display for DisconnectReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DisconnectReason::ConnectFailed(e) => write!(f, "connect failed: {e}"),
            DisconnectReason::HandshakeTimeout => f.write_str("handshake timed out (wrong key, or receiver busy)"),
            DisconnectReason::HandshakeFailed(e) => write!(f, "handshake failed: {e}"),
            DisconnectReason::Rejected(RejectReason::RateLimited) => f.write_str("receiver is rate-limiting handshakes"),
            DisconnectReason::Rejected(RejectReason::UnknownDevice) => {
                f.write_str("receiver holds a different dev_id (reflashed?)")
            }
            DisconnectReason::Rejected(RejectReason::NotProvisioned) => f.write_str("receiver is not provisioned"),
            DisconnectReason::Rejected(RejectReason::Version(v)) => write!(f, "receiver speaks protocol v{v}"),
            DisconnectReason::LinkLost => f.write_str("connection lost"),
            DisconnectReason::WriteFailed(e) => write!(f, "write failed: {e}"),
            DisconnectReason::Shutdown => f.write_str("shut down"),
        }
    }
}

/// Counters for diagnostics and tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinkStats {
    pub frames: u64,
    pub keyboard: u64,
    pub mouse: u64,
    pub heartbeats: u64,
    /// Highest number of frames in flight observed.
    pub max_in_flight: usize,
}

#[derive(Default)]
struct Stats {
    frames: AtomicU64,
    keyboard: AtomicU64,
    mouse: AtomicU64,
    heartbeats: AtomicU64,
    max_in_flight: AtomicUsize,
}

enum Cmd {
    Keyboard(KeyboardReport),
    Consumer(u16),
    System(u8),
    MouseDirty,
    ReleaseAll,
    Identify,
    Sync(oneshot::Sender<Result<u32>>),
    EnterBootloader(oneshot::Sender<Result<()>>),
    Shutdown(oneshot::Sender<()>),
}

// ------------------------------------------------------------------ handle ---

/// Spawns the actor. See the module docs.
pub struct Link;

impl Link {
    /// Spawn the link actor on the current tokio runtime. It starts
    /// connecting immediately and keeps reconnecting until shut down.
    pub fn spawn<C: Connector>(
        connector: C,
        cfg: LinkConfig,
        mouse: Option<Arc<dyn MouseSource>>,
    ) -> (LinkHandle, mpsc::UnboundedReceiver<LinkEvent>) {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let (active_tx, active_rx) = watch::channel(false);
        let stats = Arc::new(Stats::default());
        let cfg = Arc::new(cfg);
        let core = Core {
            cfg: cfg.clone(),
            cmd_rx,
            events: ev_tx,
            active: active_tx,
            mouse,
            stats: stats.clone(),
            want: Desired::default(),
            sync_next: 1,
            sync_unsent: Vec::new(),
            sync_awaiting: Vec::new(),
            boot_unsent: None,
            boot_awaiting: None,
            shutdown: None,
            commands_closed: false,
        };
        tokio::spawn(Actor { connector, core }.run());
        let handle = LinkHandle {
            tx: cmd_tx,
            active: active_rx,
            cfg,
            stats,
            op_lock: Arc::new(tokio::sync::Mutex::new(())),
        };
        (handle, ev_rx)
    }
}

/// Cheap to clone. The `set_*` methods never block (safe from any thread).
#[derive(Clone)]
pub struct LinkHandle {
    tx: mpsc::UnboundedSender<Cmd>,
    active: watch::Receiver<bool>,
    cfg: Arc<LinkConfig>,
    stats: Arc<Stats>,
    op_lock: Arc<tokio::sync::Mutex<()>>,
}

impl LinkHandle {
    fn cmd(&self, c: Cmd) {
        let _ = self.tx.send(c);
    }

    /// New full keyboard state. Only the newest unsent snapshot is sent.
    pub fn set_keyboard(&self, r: KeyboardReport) {
        self.cmd(Cmd::Keyboard(r));
    }
    pub fn set_consumer(&self, usage: u16) {
        self.cmd(Cmd::Consumer(usage));
    }
    pub fn set_system(&self, usage: u8) {
        self.cmd(Cmd::System(usage));
    }
    /// The [`MouseSource`] has new state; the link pulls it when it has room.
    pub fn mouse_dirty(&self) {
        self.cmd(Cmd::MouseDirty);
    }
    /// Release every key and button on the target (sent ahead of anything else).
    pub fn release_all(&self) {
        self.cmd(Cmd::ReleaseAll);
    }
    /// Blink the receiver's LED.
    pub fn identify(&self) {
        self.cmd(Cmd::Identify);
    }

    pub fn is_active(&self) -> bool {
        *self.active.borrow()
    }

    pub fn stats(&self) -> LinkStats {
        let s = &self.stats;
        LinkStats {
            frames: s.frames.load(Ordering::Relaxed),
            keyboard: s.keyboard.load(Ordering::Relaxed),
            mouse: s.mouse.load(Ordering::Relaxed),
            heartbeats: s.heartbeats.load(Ordering::Relaxed),
            max_in_flight: s.max_in_flight.load(Ordering::Relaxed),
        }
    }

    pub fn config(&self) -> &LinkConfig {
        &self.cfg
    }

    /// Wait until the session is active.
    pub async fn wait_active(&self, within: Duration) -> Result<()> {
        let mut rx = self.active.clone();
        match timeout(within, rx.wait_for(|a| *a)).await {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(_)) => Err(LinkError::Stopped),
            Err(_) => Err(LinkError::Timeout("waiting for the link to become active")),
        }
    }

    /// Ask the receiver to acknowledge once every earlier report reached USB.
    pub async fn sync(&self) -> Result<u32> {
        let (tx, rx) = oneshot::channel();
        self.tx.send(Cmd::Sync(tx)).map_err(|_| LinkError::Stopped)?;
        match timeout(self.cfg.sync_timeout, rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err(LinkError::Stopped),
            Err(_) => Err(LinkError::Timeout("receiver did not acknowledge Sync")),
        }
    }

    async fn snapshot(&self, r: KeyboardReport) -> Result<()> {
        self.set_keyboard(r);
        self.sync().await.map(|_| ())
    }

    /// Press `keys` in order (each press acknowledged), hold the chord for
    /// [`LinkConfig::chord_hold`], then release everything.
    pub async fn send_chord(&self, keys: &[HidKey]) -> Result<()> {
        let _g = self.op_lock.lock().await;
        if !self.is_active() {
            return Err(LinkError::NotActive);
        }
        let r = self.chord_inner(keys).await;
        if r.is_err() {
            self.release_all();
        }
        r
    }

    async fn chord_inner(&self, keys: &[HidKey]) -> Result<()> {
        let mut kb = KeyboardState::new();
        let (mut consumer, mut system) = (false, false);
        for k in keys {
            match *k {
                HidKey::Keyboard(u) => {
                    kb.press(u);
                    self.set_keyboard(kb.report());
                }
                HidKey::Consumer(u) => {
                    consumer = true;
                    self.set_consumer(u);
                }
                HidKey::System(u) => {
                    system = true;
                    self.set_system(u);
                }
            }
            self.sync().await?;
        }
        let hold = hidcast_capture::chord_hold_ms(keys, self.cfg.chord_hold.as_millis() as u64);
        sleep(Duration::from_millis(hold)).await;
        self.set_keyboard(KeyboardReport::EMPTY);
        if consumer {
            self.set_consumer(0);
        }
        if system {
            self.set_system(0);
        }
        self.sync().await.map(|_| ())
    }

    /// Type `text` using the target's keyboard `layout`. The whole string is
    /// checked first; nothing is typed if any character is unsupported.
    /// Every key goes down and back up (so repeated characters register),
    /// each step acknowledged by the receiver and followed by
    /// [`LinkConfig::key_delay`].
    pub async fn type_text(&self, text: &str, layout: Layout) -> Result<()> {
        self.type_text_paced(text, layout, self.cfg.key_delay).await
    }

    /// [`type_text`](Self::type_text) with `key_delay` after each key press
    /// and release instead of [`LinkConfig::key_delay`] (slow HMIs, or fast
    /// for long text).
    pub async fn type_text_paced(&self, text: &str, layout: Layout, key_delay: Duration) -> Result<()> {
        let strokes = layout.strokes(text)?;
        let _g = self.op_lock.lock().await;
        if !self.is_active() {
            return Err(LinkError::NotActive);
        }
        for s in strokes {
            let down = KeyboardReport { modifiers: s.modifiers, keys: [s.usage, 0, 0, 0, 0, 0] };
            if let Err(e) = self.snapshot(down).await {
                self.release_all();
                return Err(e);
            }
            sleep(key_delay).await;
            if let Err(e) = self.snapshot(KeyboardReport::EMPTY).await {
                self.release_all();
                return Err(e);
            }
            sleep(key_delay).await;
        }
        Ok(())
    }

    /// Ask the receiver to reboot into its bootloader (UF2 drive / Nordic
    /// DFU) for a firmware update: the sealed `EnterBootloader`, the only
    /// way in on release firmware. Resolves once the receiver acknowledges
    /// (it resets right after, so the link then drops; call
    /// [`shutdown`](Self::shutdown) rather than letting it reconnect).
    ///
    /// The bootloader mounts on whatever computer the dongle is plugged
    /// into and exposes its flash, key page included. Only call this when
    /// the dongle is plugged into *this* computer.
    pub async fn enter_bootloader(&self) -> Result<()> {
        let _g = self.op_lock.lock().await;
        if !self.is_active() {
            return Err(LinkError::NotActive);
        }
        let (tx, rx) = oneshot::channel();
        self.tx.send(Cmd::EnterBootloader(tx)).map_err(|_| LinkError::Stopped)?;
        match timeout(self.cfg.bootloader_timeout, rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err(LinkError::Stopped),
            Err(_) => Err(LinkError::Timeout("receiver did not acknowledge EnterBootloader")),
        }
    }

    /// Send `ReleaseAll`, disconnect and stop the actor. Waits up to 2 s.
    pub async fn shutdown(&self) {
        let (tx, rx) = oneshot::channel();
        if self.tx.send(Cmd::Shutdown(tx)).is_ok() {
            let _ = timeout(Duration::from_secs(2), rx).await;
        }
    }
}

// ------------------------------------------------------------------- actor ---

#[derive(Default)]
struct Desired {
    kb: KeyboardReport,
    consumer: u16,
    system: u8,
    kb_dirty: bool,
    consumer_dirty: bool,
    system_dirty: bool,
    release_all: bool,
    identify: bool,
}

struct Actor<C> {
    connector: C,
    core: Core,
}

struct Core {
    cfg: Arc<LinkConfig>,
    cmd_rx: mpsc::UnboundedReceiver<Cmd>,
    events: mpsc::UnboundedSender<LinkEvent>,
    active: watch::Sender<bool>,
    mouse: Option<Arc<dyn MouseSource>>,
    stats: Arc<Stats>,
    want: Desired,
    sync_next: u32,
    sync_unsent: Vec<oneshot::Sender<Result<u32>>>,
    sync_awaiting: Vec<(u32, oneshot::Sender<Result<u32>>)>,
    boot_unsent: Option<oneshot::Sender<Result<()>>>,
    boot_awaiting: Option<oneshot::Sender<Result<()>>>,
    shutdown: Option<oneshot::Sender<()>>,
    commands_closed: bool,
}

fn fresh_nonce() -> Result<[u8; NONCE_LEN]> {
    let mut n = [0u8; NONCE_LEN];
    getrandom::fill(&mut n).map_err(|e| LinkError::Rng(e.to_string()))?;
    Ok(n)
}

/// `a` is at or before `b` in wrapping u32 sequence space.
fn seq_le(a: u32, b: u32) -> bool {
    (b.wrapping_sub(a) as i32) >= 0
}

impl<C: Connector> Actor<C> {
    async fn run(mut self) {
        let mut attempt = 0u32;
        let mut backoff = self.core.cfg.backoff_min;
        // Consecutive "fatal" rejections since the last active session.
        let mut rejects = 0u32;
        loop {
            if self.core.stopping() {
                break;
            }
            attempt += 1;
            self.core.emit(LinkEvent::Connecting { attempt });
            let (reason, was_active) = self.session().await;
            if !was_active && !matches!(reason, DisconnectReason::ConnectFailed(_) | DisconnectReason::Shutdown) {
                // Maybe we talked to the wrong peripheral: rescan next time.
                self.connector.session_failed();
            }
            let c = &mut self.core;
            let _ = c.active.send(false);
            c.fail_syncs();
            log::info!("link session ended: {reason}");
            c.emit(LinkEvent::Disconnected(reason.clone()));
            if was_active {
                rejects = 0;
            }
            if reason == DisconnectReason::Shutdown {
                break;
            }
            let fatal = reason.is_fatal();
            if fatal {
                rejects += 1;
                let give_up = rejects >= c.cfg.fatal_rejects.max(1);
                let tail = if give_up {
                    String::new()
                } else {
                    format!(" (attempt {rejects} of {}; retrying in case it was forged)", c.cfg.fatal_rejects)
                };
                c.emit(LinkEvent::Error(format!("{reason}{tail}")));
                if give_up {
                    break;
                }
            }
            if !c.cfg.reconnect || c.stopping() {
                break;
            }
            if was_active {
                attempt = 0;
                backoff = c.cfg.backoff_min;
            }
            let mut wait = backoff;
            if fatal || reason == DisconnectReason::Rejected(RejectReason::RateLimited) {
                wait = wait.max(c.cfg.rate_limited_backoff);
            }
            c.idle_for(wait).await;
            backoff = (backoff * 2).min(c.cfg.backoff_max);
        }
        let c = &mut self.core;
        let _ = c.active.send(false);
        c.emit(LinkEvent::Stopped);
        if let Some(s) = c.shutdown.take() {
            let _ = s.send(());
        }
    }

    /// One connection: connect, handshake, run. Returns why it ended and
    /// whether it reached the active state.
    async fn session(&mut self) -> (DisconnectReason, bool) {
        let core = &mut self.core;
        let connect = timeout(core.cfg.connect_timeout, self.connector.connect());
        tokio::pin!(connect);
        let conn = loop {
            tokio::select! {
                r = &mut connect => match r {
                    Ok(Ok(c)) => break c,
                    Ok(Err(e)) => return (DisconnectReason::ConnectFailed(e.to_string()), false),
                    Err(_) => return (DisconnectReason::ConnectFailed("timed out".into()), false),
                },
                c = core.cmd_rx.recv() => {
                    core.apply_offline(c);
                    if core.stopping() {
                        return (DisconnectReason::Shutdown, false);
                    }
                }
            }
        };
        let Connection { transport, mut notifications } = conn;
        let mut host = HostEndpoint::new(core.cfg.dev_id, core.cfg.psk);
        let r = match core.handshake(&mut host, &*transport, &mut notifications).await {
            Ok(()) => {
                let _ = core.active.send(true);
                core.emit(LinkEvent::Active);
                (core.active_loop(&mut host, transport.clone(), &mut notifications).await, true)
            }
            Err(reason) => (reason, false),
        };
        transport.disconnect().await;
        r
    }
}

impl Core {
    fn emit(&self, e: LinkEvent) {
        let _ = self.events.send(e);
    }

    fn stopping(&self) -> bool {
        self.shutdown.is_some() || self.commands_closed
    }

    /// Between sessions: keep absorbing commands until `d` passes.
    async fn idle_for(&mut self, d: Duration) {
        let until = Instant::now() + d;
        while !self.stopping() {
            tokio::select! {
                c = self.cmd_rx.recv() => self.apply_offline(c),
                _ = sleep_until(until) => break,
            }
        }
    }

    fn apply_offline(&mut self, c: Option<Cmd>) {
        match c {
            None => self.commands_closed = true,
            Some(Cmd::Sync(tx)) => {
                let _ = tx.send(Err(LinkError::NotActive));
            }
            Some(Cmd::EnterBootloader(tx)) => {
                let _ = tx.send(Err(LinkError::NotActive));
            }
            Some(Cmd::MouseDirty) => self.discard_mouse(),
            Some(c) => self.apply(c),
        }
    }

    fn discard_mouse(&self) {
        if let Some(m) = &self.mouse {
            // Bounded: each take drains up to one report's range.
            for _ in 0..64 {
                if m.take().is_none() {
                    break;
                }
            }
        }
    }

    fn apply(&mut self, c: Cmd) {
        let w = &mut self.want;
        match c {
            Cmd::Keyboard(r) => {
                w.kb = r;
                w.kb_dirty = true;
            }
            Cmd::Consumer(u) => {
                w.consumer = u;
                w.consumer_dirty = true;
            }
            Cmd::System(u) => {
                w.system = u;
                w.system_dirty = true;
            }
            Cmd::ReleaseAll => {
                w.kb = KeyboardReport::EMPTY;
                w.consumer = 0;
                w.system = 0;
                w.kb_dirty = false;
                w.consumer_dirty = false;
                w.system_dirty = false;
                w.release_all = true;
            }
            Cmd::Identify => w.identify = true,
            Cmd::MouseDirty => {} // pulled in pump()
            Cmd::Sync(tx) => self.sync_unsent.push(tx),
            Cmd::EnterBootloader(tx) => {
                if let Some(old) = self.boot_unsent.replace(tx) {
                    let _ = old.send(Err(LinkError::Stopped));
                }
            }
            Cmd::Shutdown(tx) => self.shutdown = Some(tx),
        }
    }

    fn fail_syncs(&mut self) {
        for tx in self.sync_unsent.drain(..) {
            let _ = tx.send(Err(LinkError::NotActive));
        }
        for (_, tx) in self.sync_awaiting.drain(..) {
            let _ = tx.send(Err(LinkError::NotActive));
        }
        for tx in [self.boot_unsent.take(), self.boot_awaiting.take()].into_iter().flatten() {
            let _ = tx.send(Err(LinkError::NotActive));
        }
    }

    /// Hello → Challenge → Confirm ⇄ Confirm.
    async fn handshake(
        &mut self,
        host: &mut HostEndpoint,
        transport: &dyn Transport,
        notifications: &mut futures::stream::BoxStream<'static, Vec<u8>>,
    ) -> Result<(), DisconnectReason> {
        let nonce = fresh_nonce().map_err(|e| DisconnectReason::HandshakeFailed(e.to_string()))?;
        let mut out = [0u8; MAX_FRAME_LEN];
        let hello = host.start(&nonce, &mut out).map_err(|e| DisconnectReason::HandshakeFailed(format!("{e:?}")))?;
        transport.send(hello).await.map_err(|e| DisconnectReason::WriteFailed(e.to_string()))?;
        let deadline = Instant::now() + self.cfg.handshake_timeout;
        loop {
            tokio::select! {
                f = notifications.next() => {
                    let Some(mut f) = f else { return Err(DisconnectReason::LinkLost) };
                    match host.on_frame(&mut f, &mut out) {
                        Ok(p) => {
                            if p.reply_len > 0 {
                                transport.send(&out[..p.reply_len]).await
                                    .map_err(|e| DisconnectReason::WriteFailed(e.to_string()))?;
                            }
                            if p.became_active {
                                return Ok(());
                            }
                        }
                        Err(SessionError::Rejected(r)) => return Err(DisconnectReason::Rejected(r)),
                        Err(e) => return Err(DisconnectReason::HandshakeFailed(format!("{e:?}"))),
                    }
                }
                _ = sleep_until(deadline) => return Err(DisconnectReason::HandshakeTimeout),
                c = self.cmd_rx.recv() => {
                    self.apply_offline(c);
                    if self.stopping() {
                        return Err(DisconnectReason::Shutdown);
                    }
                }
            }
        }
    }

    async fn active_loop(
        &mut self,
        host: &mut HostEndpoint,
        transport: Arc<dyn Transport>,
        notifications: &mut futures::stream::BoxStream<'static, Vec<u8>>,
    ) -> DisconnectReason {
        // Re-assert held state after a reconnect (the receiver released
        // everything when the old session died).
        let w = &mut self.want;
        w.kb_dirty = !w.kb.is_empty();
        w.consumer_dirty = w.consumer != 0;
        w.system_dirty = w.system != 0;
        w.release_all = false;

        let (wtx, mut wrx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (dtx, mut drx) = mpsc::unbounded_channel::<Result<()>>();
        let writer = {
            let t = transport.clone();
            tokio::spawn(async move {
                while let Some(f) = wrx.recv().await {
                    let r = t.send(&f).await;
                    let failed = r.is_err();
                    if dtx.send(r).is_err() || failed {
                        break;
                    }
                }
            })
        };
        let mut tx = Sender { wtx, in_flight: 0, last_send: Instant::now() };

        let reason = loop {
            if let Err(r) = self.pump(host, &mut tx) {
                break r;
            }
            if self.stopping() {
                break self.graceful_stop(host, &mut tx, &mut drx).await;
            }
            let room = tx.in_flight < self.cfg.max_in_flight;
            let hb_at = tx.last_send + self.cfg.heartbeat;
            tokio::select! {
                biased;
                d = drx.recv() => match d {
                    Some(Ok(())) => tx.in_flight = tx.in_flight.saturating_sub(1),
                    Some(Err(e)) => break DisconnectReason::WriteFailed(e.to_string()),
                    None => break DisconnectReason::WriteFailed("writer stopped".into()),
                },
                c = self.cmd_rx.recv() => {
                    match c {
                        None => self.commands_closed = true,
                        Some(c) => {
                            self.apply(c);
                            while let Ok(c) = self.cmd_rx.try_recv() {
                                self.apply(c);
                            }
                        }
                    }
                }
                f = notifications.next() => {
                    let Some(mut f) = f else { break DisconnectReason::LinkLost };
                    if let Err(r) = self.on_device_frame(host, &mut f) {
                        break r;
                    }
                }
                _ = sleep_until(hb_at), if room => {}
            }
        };
        writer.abort();
        reason
    }

    /// Queue frames while there is room, highest priority first.
    fn pump(&mut self, host: &mut HostEndpoint, tx: &mut Sender) -> Result<(), DisconnectReason> {
        while tx.in_flight < self.cfg.max_in_flight {
            let w = &mut self.want;
            let msg = if w.release_all {
                w.release_all = false;
                HostMsg::ReleaseAll
            } else if let Some(b) = self.boot_unsent.take() {
                if let Some(old) = self.boot_awaiting.replace(b) {
                    let _ = old.send(Err(LinkError::Stopped));
                }
                HostMsg::EnterBootloader
            } else if w.kb_dirty {
                w.kb_dirty = false;
                self.stats.keyboard.fetch_add(1, Ordering::Relaxed);
                HostMsg::Keyboard(w.kb)
            } else if w.consumer_dirty {
                w.consumer_dirty = false;
                HostMsg::Consumer(w.consumer)
            } else if w.system_dirty {
                w.system_dirty = false;
                HostMsg::System(w.system)
            } else if !self.sync_unsent.is_empty() {
                let n = self.sync_next;
                self.sync_next = self.sync_next.wrapping_add(1);
                for s in self.sync_unsent.drain(..) {
                    self.sync_awaiting.push((n, s));
                }
                HostMsg::Sync(n)
            } else if w.identify {
                w.identify = false;
                HostMsg::Identify
            } else if let Some(m) = self.mouse.as_ref().and_then(|m| m.take()) {
                self.stats.mouse.fetch_add(1, Ordering::Relaxed);
                HostMsg::Mouse(m)
            } else if Instant::now() >= tx.last_send + self.cfg.heartbeat {
                self.stats.heartbeats.fetch_add(1, Ordering::Relaxed);
                HostMsg::Heartbeat
            } else {
                break;
            };
            self.send_msg(host, tx, &msg)?;
        }
        Ok(())
    }

    fn send_msg(&self, host: &mut HostEndpoint, tx: &mut Sender, msg: &HostMsg) -> Result<(), DisconnectReason> {
        let mut out = [0u8; MAX_FRAME_LEN];
        let f = host.seal(msg, &mut out).map_err(|e| DisconnectReason::HandshakeFailed(format!("seal: {e:?}")))?;
        tx.wtx.send(f.to_vec()).map_err(|_| DisconnectReason::WriteFailed("writer stopped".into()))?;
        tx.in_flight += 1;
        tx.last_send = Instant::now();
        self.stats.frames.fetch_add(1, Ordering::Relaxed);
        self.stats.max_in_flight.fetch_max(tx.in_flight, Ordering::Relaxed);
        Ok(())
    }

    fn on_device_frame(&mut self, host: &mut HostEndpoint, f: &mut [u8]) -> Result<(), DisconnectReason> {
        // The receiver sends plaintext handshake frames (Challenge / Reject)
        // only in answer to a Hello, never in an active session, so one
        // arriving now is forged or stale. Drop it before the endpoint sees
        // it (it would reset the session).
        if f.first() == Some(&KIND_HANDSHAKE) {
            log::warn!("ignoring unauthenticated handshake frame during an active session");
            return Ok(());
        }
        let mut out = [0u8; MAX_FRAME_LEN];
        match host.on_frame(f, &mut out) {
            Ok(p) => {
                if !host.is_active() {
                    return Err(DisconnectReason::HandshakeFailed("receiver restarted the handshake".into()));
                }
                match p.msg {
                    Some(DeviceMsg::Leds(l)) => self.emit(LinkEvent::Leds(l)),
                    Some(DeviceMsg::Status(s)) => self.emit(LinkEvent::Status(s)),
                    Some(DeviceMsg::LinkQuality { rssi }) => self.emit(LinkEvent::LinkQuality(rssi)),
                    Some(DeviceMsg::TargetOs(os)) => self.emit(LinkEvent::TargetOs(os)),
                    Some(DeviceMsg::SyncAck(n)) => {
                        let (done, keep): (Vec<_>, Vec<_>) =
                            self.sync_awaiting.drain(..).partition(|(id, _)| seq_le(*id, n));
                        self.sync_awaiting = keep;
                        for (_, tx) in done {
                            let _ = tx.send(Ok(n));
                        }
                        self.emit(LinkEvent::SyncAck(n));
                    }
                    Some(DeviceMsg::EnteringBootloader) => {
                        log::info!("receiver is rebooting into its bootloader");
                        if let Some(tx) = self.boot_awaiting.take() {
                            let _ = tx.send(Ok(()));
                        }
                    }
                    Some(DeviceMsg::Confirm) | None => {}
                }
                Ok(())
            }
            Err(SessionError::Rejected(r)) => Err(DisconnectReason::Rejected(r)),
            Err(e) => {
                // Corrupt / replayed / out-of-state frame: drop it, keep going.
                log::warn!("dropping bad frame from receiver: {e:?}");
                Ok(())
            }
        }
    }

    async fn graceful_stop(
        &mut self,
        host: &mut HostEndpoint,
        tx: &mut Sender,
        drx: &mut mpsc::UnboundedReceiver<Result<()>>,
    ) -> DisconnectReason {
        // ReleaseAll goes behind whatever is already queued (order is kept).
        if self.send_msg(host, tx, &HostMsg::ReleaseAll).is_ok() {
            let _ = timeout(Duration::from_millis(500), async {
                while tx.in_flight > 0 {
                    match drx.recv().await {
                        Some(Ok(())) => tx.in_flight -= 1,
                        _ => break,
                    }
                }
            })
            .await;
        }
        DisconnectReason::Shutdown
    }
}

struct Sender {
    wtx: mpsc::UnboundedSender<Vec<u8>>,
    in_flight: usize,
    last_send: Instant,
}
