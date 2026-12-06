//! The sans-IO session driver: everything the desktop link actor does
//! (`hidcast-link`), minus the I/O and the async runtime.
//!
//! The platform owns Bluetooth and a timer and feeds the driver:
//!
//! ```text
//! platform                                driver
//! connected to the receiver ───────────▶ on_connected(now)
//! RX notification ─────────────────────▶ on_notify(frame, now)
//! every ~10 ms ────────────────────────▶ tick(now)
//! while the stack can take a write ────▶ next_frame(now) → write it (TX, without response)
//! after any of the above ──────────────▶ poll_event() → update the UI / act
//!   Event::CloseConnection ───────────▶ cancel the connection
//! disconnected (any cause) ────────────▶ on_disconnected(now)
//!   Event::Disconnected{reconnect_in_ms} → schedule the next connect (None = stop)
//! the user disconnects, app goes away ─▶ shutdown()
//! the user connects again ─────────────▶ start(), then connect as the first time
//! ```
//!
//! One driver per receiver, kept across reconnects: it counts consecutive
//! rejections and owns the reconnect backoff, so every platform behaves the
//! same. Time is a monotonic millisecond clock chosen by the platform.
//!
//! **Shutdown is sticky.** A new driver is ready for a connection. After
//! [`Driver::shutdown`] it refuses every connection, including one the
//! platform was already setting up and can no longer take back (Bluetooth
//! callbacks arrive late), until [`Driver::start`] says the user wants a
//! session again. Nothing else ends a shutdown.
//!
//! **Pacing.** Input is turned into frames only when [`Driver::next_frame`]
//! is called and the frame budget allows: a token bucket of
//! [`DriverConfig::frame_burst`] frames refilled every
//! [`DriverConfig::frame_interval_ms`]. iOS reports no completion for
//! writes without response, so this budget (plus the platform's
//! "can send" flag) is what keeps a backlog from building. What waits for
//! it is treated like on the desktop link:
//!
//! - Key and button transitions are kept, in the order they were made
//!   across keyboard, media keys and mouse buttons. A touch UI reports a tap
//!   as down and up in one callback, long before the next frame can go out;
//!   it still arrives as a press and a release. Only a full queue
//!   ([`TransitionQueue`]) falls back to the final state of each interface,
//!   which loses taps but never leaves a key held.
//! - Mouse motion and scrolling add up in the accumulator until there's
//!   room.
//!
//! None of it outlives the connection: input made while not connected is
//! not replayed, a new session only asserts what is held at that moment.
//!
//! **Jobs and live input.** A chord, typing or macro job owns the keyboard,
//! consumer and system reports while it runs (see [`Driver::key_down`]).

use std::collections::VecDeque;
use std::fmt;

use hidcast_capture::HidKey;
use hidcast_capture::layout::{Layout, LayoutError, Stroke};
use hidcast_macros::{Macro, MacroError, Step};
use hidcast_proto::crypto::Psk;
use hidcast_proto::frame::{KIND_HANDSHAKE, MAX_FRAME_LEN};
use hidcast_proto::hid::{KeyboardReport, KeyboardState, MouseAccumulator, Transition, TransitionQueue};
use hidcast_proto::msg::{DeviceMsg, DeviceStatus, HEARTBEAT_INTERVAL_MS, HostMsg, NONCE_LEN, RejectReason, TargetOs, feature};
use hidcast_proto::session::{HostEndpoint, SessionError};

// ------------------------------------------------------------ public types ---

#[derive(Clone)]
pub struct DriverConfig {
    pub dev_id: u64,
    pub psk: Psk,
    /// Idle keep-alive interval (default [`HEARTBEAT_INTERVAL_MS`]).
    pub heartbeat_ms: u64,
    /// One frame of budget is added this often (default 8 ms, about two
    /// frames per iOS connection interval).
    pub frame_interval_ms: u64,
    /// Most frames sent back to back after an idle spell (default 2, like the
    /// desktop link's `max_in_flight`).
    pub frame_burst: u64,
    /// Hello → active (default 3 s).
    pub handshake_timeout_ms: u64,
    /// How long a job waits for the receiver's `SyncAck` (default 1 s).
    pub sync_timeout_ms: u64,
    /// Typing: pause after each key press and each release (default 10 ms).
    pub key_delay_ms: u64,
    /// Chords: how long the full chord is held (default 30 ms).
    pub chord_hold_ms: u64,
    /// Reconnect backoff: starts here and doubles up to `backoff_max_ms`.
    pub backoff_min_ms: u64,
    pub backoff_max_ms: u64,
    /// Wait at least this long after `RateLimited` or a fatal-looking reject.
    pub rate_limited_backoff_ms: u64,
    /// Give up after this many consecutive `Reject(UnknownDevice |
    /// NotProvisioned | Version)` (default 3). Rejects are plaintext, so a
    /// single one may be forged.
    pub fatal_rejects: u32,
}

impl DriverConfig {
    pub fn new(dev_id: u64, psk: Psk) -> Self {
        Self {
            dev_id,
            psk,
            heartbeat_ms: HEARTBEAT_INTERVAL_MS as u64,
            frame_interval_ms: 8,
            frame_burst: 2,
            handshake_timeout_ms: 3_000,
            sync_timeout_ms: 1_000,
            key_delay_ms: 10,
            chord_hold_ms: 30,
            backoff_min_ms: 250,
            backoff_max_ms: 5_000,
            rate_limited_backoff_ms: 2_000,
            fatal_rejects: 3,
        }
    }
}

impl fmt::Debug for DriverConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DriverConfig")
            .field("dev_id", &format_args!("{:016x}", self.dev_id))
            .field("frame_interval_ms", &self.frame_interval_ms)
            .field("frame_burst", &self.frame_burst)
            .finish_non_exhaustive()
    }
}

/// Why a connection ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EndReason {
    /// The platform couldn't find or connect to the receiver.
    ConnectFailed(String),
    HandshakeTimeout,
    HandshakeFailed(String),
    Rejected(RejectReason),
    /// The receiver started a new handshake mid-session (it restarted).
    ReceiverRestarted,
    /// The connection dropped.
    LinkLost,
    /// [`Driver::shutdown`].
    Closed,
}

impl EndReason {
    /// Retrying is unlikely to help (wrong receiver, unprovisioned, version).
    pub fn is_fatal(&self) -> bool {
        matches!(
            self,
            EndReason::Rejected(RejectReason::UnknownDevice | RejectReason::NotProvisioned | RejectReason::Version(_))
        )
    }
}

impl fmt::Display for EndReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EndReason::ConnectFailed(e) => write!(f, "couldn't connect: {e}"),
            EndReason::HandshakeTimeout => f.write_str("the receiver didn't answer (wrong key, or busy)"),
            EndReason::HandshakeFailed(e) => write!(f, "handshake failed: {e}"),
            EndReason::Rejected(RejectReason::RateLimited) => f.write_str("the receiver is rate-limiting handshakes"),
            EndReason::Rejected(RejectReason::UnknownDevice) => {
                f.write_str("the receiver holds a different key (was it set up again?)")
            }
            EndReason::Rejected(RejectReason::NotProvisioned) => f.write_str("the receiver isn't set up"),
            EndReason::Rejected(RejectReason::Version(v)) => write!(f, "the receiver speaks protocol v{v}"),
            EndReason::ReceiverRestarted => f.write_str("the receiver restarted"),
            EndReason::LinkLost => f.write_str("connection lost"),
            EndReason::Closed => f.write_str("disconnected"),
        }
    }
}

pub type JobId = u64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobOutcome {
    Done,
    Cancelled,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Handshake complete; input flows.
    Active,
    /// The driver wants this connection closed (handshake failed, rejected,
    /// shutdown). Cancel it, then call [`Driver::on_disconnected`].
    ///
    /// After [`Driver::shutdown`] it also covers whatever was on its way to
    /// a connection: stop a scan, cancel a pending connect and the reconnect
    /// timer. With nothing connected, calling `on_disconnected` is optional.
    CloseConnection,
    /// The connection ended, or an attempt at one failed. Connect again
    /// after `reconnect_in_ms`, or stop trying when it's `None`. `rescan`:
    /// the connection never became active, so forget a cached peripheral
    /// and scan again. The receiver takes a new random address at every
    /// start and regularly while nobody is connected, so a peripheral that
    /// didn't answer may never come back; and after a failed handshake the
    /// right receiver may be a different advertiser than the one tried.
    Disconnected { reason: EndReason, reconnect_in_ms: Option<u64>, rescan: bool },
    /// Keyboard LEDs set by the target ([`hidcast_proto::hid::led`] bits).
    Leds(u8),
    Status(DeviceStatus),
    /// Smoothed RSSI (dBm) the receiver measures on our packets.
    LinkQuality(i8),
    /// The receiver's guess at the target's OS.
    TargetOs(TargetOs),
    /// Whether the receiver can wake the target from sleep
    /// ([`DeviceMsg::CanWake`]; [`Driver::wake`]). Firmware before 0.2.9
    /// never sends it: no event in a session means it can't.
    CanWake(bool),
    /// `done` of `total` (macro steps, or characters for typing).
    JobProgress { job: JobId, done: u32, total: u32 },
    JobDone { job: JobId, outcome: JobOutcome },
}

#[derive(Debug, thiserror::Error)]
pub enum DriverError {
    #[error(transparent)]
    Layout(#[from] LayoutError),
    #[error(transparent)]
    Macro(#[from] MacroError),
    #[error("not connected to the receiver")]
    NotActive,
}

// ------------------------------------------------------------------ driver ---

#[derive(Debug, Clone, PartialEq, Eq)]
enum Phase {
    Disconnected,
    Handshaking { deadline: u64 },
    Active,
    /// We asked the platform to close; waiting for `on_disconnected`.
    Closing,
}

/// Whether the caller wants a session at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Run {
    /// Yes: connections are used and reconnects asked for.
    Started,
    /// [`Driver::shutdown`] was called; the `Disconnected` that tells the
    /// UI is still to come (the connection is being closed).
    Stopping,
    /// Shut down, and the UI has been told.
    Stopped,
}

/// Transitions kept while they wait for frame budget. A tap is two of them,
/// so this is some seconds of fast typing into a stalled connection; beyond
/// that the queue falls back to the final state.
const QUEUE_LEN: usize = 64;

/// Most reports moved from the mouse accumulator into the queue in one go.
/// The accumulator keeps fewer button changes apart than this, so the limit
/// only matters when one of them comes with more motion than a few reports
/// carry; what is left then simply goes out after the queue.
const MOUSE_SEAL_MAX: usize = 32;

pub struct Driver {
    cfg: DriverConfig,
    host: HostEndpoint,
    phase: Phase,
    /// Plaintext handshake frames and replies: sent first, not paced.
    outbox: VecDeque<Vec<u8>>,
    events: VecDeque<Event>,
    /// Transitions waiting for frame budget, oldest first. Only filled
    /// during a session, and emptied when it ends.
    out: TransitionQueue<QUEUE_LEN>,
    release_all: bool,
    identify: bool,
    /// The user is controlling the target from this device (the control
    /// screen is up). Kept across sessions.
    controlling: bool,
    /// What the receiver was last told about that, in this session.
    controlling_told: Option<bool>,
    /// [`feature`] bits the receiver announced in this session (0: older
    /// firmware, which must not be sent the newer messages).
    features: u8,
    /// The receiver said it can wake the target, in this session (firmware
    /// 0.2.9 and later; older firmware can't decode `Wake`).
    can_wake: bool,
    /// A `Wake` is to be sent.
    wake: bool,
    /// What the user holds (interactive input): keys, and the consumer and
    /// system usage (0 = none). Tracked at all
    /// times; sent only during a session and while no job runs.
    keys: KeyboardState,
    consumer: u16,
    system: u8,
    /// Motion, and the button changes made after everything in `out`.
    mouse: MouseAccumulator,
    credit: u64,
    last_refill: u64,
    last_send: u64,
    sync_next: u32,
    /// A `Sync` the front job wants sent.
    sync_request: Option<u32>,
    jobs: VecDeque<Job>,
    job_next: JobId,
    run: Run,
    end_reason: Option<EndReason>,
    was_active: bool,
    rejects: u32,
    backoff: u64,
}

impl Driver {
    pub fn new(cfg: DriverConfig) -> Self {
        Self {
            host: HostEndpoint::new(cfg.dev_id, cfg.psk),
            backoff: cfg.backoff_min_ms,
            cfg,
            phase: Phase::Disconnected,
            outbox: VecDeque::new(),
            events: VecDeque::new(),
            out: TransitionQueue::new(),
            release_all: false,
            identify: false,
            controlling: false,
            controlling_told: None,
            features: 0,
            can_wake: false,
            wake: false,
            keys: KeyboardState::new(),
            consumer: 0,
            system: 0,
            mouse: MouseAccumulator::new(),
            credit: 0,
            last_refill: 0,
            last_send: 0,
            sync_next: 1,
            sync_request: None,
            jobs: VecDeque::new(),
            job_next: 1,
            run: Run::Started,
            end_reason: None,
            was_active: false,
            rejects: 0,
        }
    }

    pub fn config(&self) -> &DriverConfig {
        &self.cfg
    }

    pub fn is_active(&self) -> bool {
        self.phase == Phase::Active
    }

    /// A chord, typing or macro job is running or queued.
    pub fn is_busy(&self) -> bool {
        !self.jobs.is_empty()
    }

    // ---------------------------------------------------- platform events ---

    /// The user wants a session again after [`shutdown`](Self::shutdown):
    /// connections are accepted once more, and the reconnect backoff and the
    /// count of rejections start over. Then connect as for the first time
    /// (the driver doesn't ask for that with an event).
    ///
    /// Not needed for a new driver, and without effect unless the driver is
    /// shut down. In particular it doesn't give a receiver that keeps
    /// rejecting the key (`Disconnected { reconnect_in_ms: None, .. }`)
    /// another three tries.
    ///
    /// Called before the shutdown got as far as closing its connection
    /// (`ReleaseAll` not written yet), it calls the shutdown off and the
    /// session goes on: check [`is_active`](Self::is_active) before
    /// connecting. A connection that is already closing still ends with
    /// `Disconnected { reason: Closed, reconnect_in_ms: None, .. }`.
    pub fn start(&mut self) {
        if self.run == Run::Started {
            return;
        }
        self.run = Run::Started;
        self.rejects = 0;
        self.backoff = self.cfg.backoff_min_ms;
    }

    /// The platform connected to the receiver (services and the RX
    /// subscription are ready). Queues the `Hello`.
    ///
    /// After [`shutdown`](Self::shutdown) nothing is sent: the driver asks
    /// for this connection to be closed again
    /// ([`Event::CloseConnection`]). Only [`start`](Self::start) changes
    /// that.
    pub fn on_connected(&mut self, now: u64) {
        self.outbox.clear();
        self.end_reason = None;
        self.was_active = false;
        // What the last session's receiver understood and was told says
        // nothing about this one.
        self.features = 0;
        self.controlling_told = None;
        self.can_wake = false;
        self.wake = false;
        if self.run != Run::Started {
            // An attempt that was under way when the user shut down, too far
            // along for the platform to cancel. Completing the handshake
            // would occupy the receiver's only connection with nobody
            // watching, and bring the reconnects back.
            self.close(EndReason::Closed);
            return;
        }
        let mut nonce = [0u8; NONCE_LEN];
        if let Err(e) = getrandom::fill(&mut nonce) {
            self.close(EndReason::HandshakeFailed(format!("random number generator: {e}")));
            return;
        }
        let mut out = [0u8; MAX_FRAME_LEN];
        match self.host.start(&nonce, &mut out) {
            Ok(hello) => self.outbox.push_back(hello.to_vec()),
            Err(e) => {
                self.close(EndReason::HandshakeFailed(format!("{e:?}")));
                return;
            }
        }
        self.phase = Phase::Handshaking { deadline: now + self.cfg.handshake_timeout_ms };
        self.credit = self.cfg.frame_interval_ms * self.cfg.frame_burst;
        self.last_refill = now;
        self.last_send = now;
    }

    /// The platform couldn't connect (receiver not found, connect failed or
    /// timed out). The resulting `Disconnected` asks for a rescan: the
    /// receiver changes its address, so a peripheral that can't be reached
    /// is not worth a second try.
    ///
    /// The platform has to put its own time limit on a pending connect,
    /// cancel the attempt when it expires and report it here. The driver
    /// can't: it hears nothing between asking for a reconnect and one of
    /// these calls, and some stacks (CoreBluetooth) never give up on a
    /// connect by themselves.
    pub fn on_connect_failed(&mut self, now: u64, message: &str) {
        self.end_reason = Some(EndReason::ConnectFailed(message.to_string()));
        self.was_active = false;
        self.on_disconnected(now);
    }

    /// The connection is gone, for whatever reason. Emits
    /// [`Event::Disconnected`] with when to try again. The exception is a
    /// driver whose shutdown has been reported already: it stays quiet.
    pub fn on_disconnected(&mut self, _now: u64) {
        let stopped = self.run != Run::Started;
        let reason = self.end_reason.take().unwrap_or(if stopped { EndReason::Closed } else { EndReason::LinkLost });
        let was_active = std::mem::take(&mut self.was_active);
        self.phase = Phase::Disconnected;
        self.outbox.clear();
        self.mouse = MouseAccumulator::new();
        self.fail_jobs("the connection to the receiver was lost");
        // Nothing that was waiting to be sent is replayed in the next
        // session. What the user still holds then is asserted afresh (the
        // receiver released everything when this session died), as on the
        // desktop.
        self.out.reset();
        self.release_all = false;
        self.identify = false;
        self.can_wake = false;
        self.wake = false;
        if self.run == Run::Stopped {
            // The UI already knows the session is closed. This is the end
            // of an attempt that completed or failed after the shutdown.
            return;
        }
        if was_active {
            self.rejects = 0;
            self.backoff = self.cfg.backoff_min_ms;
        }
        // After a session the same peripheral is tried once more without a
        // scan (a short dropout is the common case). If the receiver
        // restarted instead, that try fails and asks for the scan.
        let rescan = !was_active && reason != EndReason::Closed;
        let mut retry = !stopped && reason != EndReason::Closed;
        let fatal = reason.is_fatal();
        if fatal {
            self.rejects += 1;
            if self.rejects >= self.cfg.fatal_rejects.max(1) {
                retry = false;
            }
        }
        let reconnect_in_ms = retry.then(|| {
            let mut wait = self.backoff;
            if fatal || reason == EndReason::Rejected(RejectReason::RateLimited) {
                wait = wait.max(self.cfg.rate_limited_backoff_ms);
            }
            self.backoff = (self.backoff * 2).min(self.cfg.backoff_max_ms);
            wait
        });
        if stopped {
            self.run = Run::Stopped;
        }
        self.events.push_back(Event::Disconnected { reason, reconnect_in_ms, rescan });
    }

    /// One RX notification from the receiver.
    pub fn on_notify(&mut self, frame: &[u8], now: u64) {
        let mut f = frame.to_vec();
        let mut out = [0u8; MAX_FRAME_LEN];
        match self.phase {
            Phase::Handshaking { .. } => match self.host.on_frame(&mut f, &mut out) {
                Ok(p) => {
                    if p.reply_len > 0 {
                        self.outbox.push_back(out[..p.reply_len].to_vec());
                    }
                    if p.became_active {
                        self.became_active(now);
                    }
                }
                Err(SessionError::Rejected(r)) => self.close(EndReason::Rejected(r)),
                Err(e) => self.close(EndReason::HandshakeFailed(format!("{e:?}"))),
            },
            Phase::Active => {
                // Challenge / Reject only ever answer a Hello: one arriving
                // now is forged or stale, and would reset the endpoint.
                if f.first() == Some(&KIND_HANDSHAKE) {
                    log::warn!("ignoring unauthenticated handshake frame during an active session");
                    return;
                }
                match self.host.on_frame(&mut f, &mut out) {
                    Ok(_) if !self.host.is_active() => self.close(EndReason::ReceiverRestarted),
                    Ok(p) => {
                        if let Some(m) = p.msg {
                            self.on_device_msg(m, now);
                        }
                    }
                    Err(SessionError::Rejected(r)) => self.close(EndReason::Rejected(r)),
                    // Corrupt, replayed or out-of-state: drop it, keep going.
                    Err(e) => log::warn!("dropping bad frame from receiver: {e:?}"),
                }
            }
            Phase::Disconnected | Phase::Closing => {}
        }
    }

    /// Call every ~10 ms while connected: timeouts and job timing.
    pub fn tick(&mut self, now: u64) {
        match self.phase {
            Phase::Handshaking { deadline } if now >= deadline => self.close(EndReason::HandshakeTimeout),
            Phase::Active => self.advance_jobs(now),
            _ => {}
        }
    }

    /// The next frame to write (TX characteristic, write without response),
    /// or `None` if nothing is due or the frame budget is spent. Call it in
    /// a loop while the platform can take another write.
    pub fn next_frame(&mut self, now: u64) -> Option<Vec<u8>> {
        if let Some(f) = self.outbox.pop_front() {
            return Some(f);
        }
        if self.phase != Phase::Active {
            return None;
        }
        self.advance_jobs(now);
        let cap = self.cfg.frame_interval_ms * self.cfg.frame_burst.max(1);
        self.credit = (self.credit + now.saturating_sub(self.last_refill)).min(cap);
        self.last_refill = now;
        if self.credit < self.cfg.frame_interval_ms {
            return None;
        }
        let msg = self.pick(now)?;
        let mut out = [0u8; MAX_FRAME_LEN];
        let frame = match self.host.seal(&msg, &mut out) {
            Ok(f) => f.to_vec(),
            Err(e) => {
                self.close(EndReason::HandshakeFailed(format!("seal: {e:?}")));
                return None;
            }
        };
        self.credit -= self.cfg.frame_interval_ms;
        self.last_send = now;
        if self.run != Run::Started && msg == HostMsg::ReleaseAll {
            self.close(EndReason::Closed);
        }
        Some(frame)
    }

    pub fn poll_event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    // ------------------------------------------------------- user input ---

    /// A key the user pressed (interactive input).
    ///
    /// Every press and release reaches the target, in order, however
    /// quickly they follow each other. Two exceptions:
    ///
    /// - With no session, only what is held is tracked, and asserted when a
    ///   session starts. Taps made meanwhile are not replayed.
    /// - While a chord, typing or macro job runs ([`is_busy`](Self::is_busy)),
    ///   the job alone decides what the keyboard, consumer and system
    ///   reports say: otherwise a held modifier would change the typed text,
    ///   a key pressed at the wrong moment would replace one of the job's,
    ///   and the job's releases would let go of keys the user still holds.
    ///   What the user holds is tracked meanwhile and sent when the last job
    ///   finishes, fails or is cancelled. A key pressed and released
    ///   entirely during a job is therefore never sent.
    pub fn key_down(&mut self, k: HidKey) {
        self.key(k, true);
    }

    /// A key the user let go of; see [`key_down`](Self::key_down).
    pub fn key_up(&mut self, k: HidKey) {
        self.key(k, false);
    }

    fn key(&mut self, k: HidKey, down: bool) {
        match k {
            HidKey::Keyboard(u) => {
                if down {
                    self.keys.press(u);
                } else {
                    self.keys.release(u);
                }
            }
            // One usage at a time: a new one replaces the old, and only the
            // release of the current one clears it.
            HidKey::Consumer(u) => {
                if down {
                    self.consumer = u;
                } else if self.consumer == u {
                    self.consumer = 0;
                }
            }
            HidKey::System(u) => {
                if down {
                    self.system = u;
                } else if self.system == u {
                    self.system = 0;
                }
            }
        }
        self.send_live();
    }

    /// The keyboard report for what the user holds.
    fn live_keyboard(&self) -> KeyboardReport {
        self.keys.report()
    }

    /// Bring the target to what the user holds, unless a job owns the
    /// reports or there is no session (then this runs again when the job
    /// ends, or the session starts). A no-op for what the target holds
    /// already.
    fn send_live(&mut self) {
        if self.phase != Phase::Active || !self.jobs.is_empty() {
            return;
        }
        self.submit(Transition::Keyboard(self.live_keyboard()));
        self.submit(Transition::Consumer(self.consumer));
        self.submit(Transition::System(self.system));
    }

    /// Queue a keyboard, consumer or system transition for the target.
    fn submit(&mut self, t: Transition) {
        if !self.out.changes(&t) {
            return;
        }
        // Mouse state normally waits in the accumulator until the queue is
        // empty. A button that changed before this transition has to stay
        // ahead of it, though (a click into a text field and then a letter,
        // a Ctrl+click whose Ctrl comes up right after): those reports join
        // the queue first. Plain motion has no such place and keeps adding
        // up.
        for _ in 0..MOUSE_SEAL_MAX {
            if !self.mouse.has_button_change() {
                break;
            }
            let Some(r) = self.mouse.take() else { break };
            self.out.push(Transition::Mouse(r));
        }
        self.out.push(t);
    }

    /// Tell the target to release everything, ahead of anything else. What
    /// was queued for it is dropped.
    fn release_target(&mut self) {
        self.out.reset();
        self.release_all = true;
    }

    /// Relative pointer motion (target pixels / mickeys).
    pub fn mouse_move(&mut self, dx: i32, dy: i32) {
        if self.is_active() {
            self.mouse.add_motion(dx, dy);
        }
    }

    /// `mask`: [`hidcast_proto::hid::button`] bits. Like keys, every press
    /// and release during a session reaches the target, in order with the
    /// keys around it.
    pub fn mouse_button(&mut self, mask: u8, down: bool) {
        if self.is_active() {
            self.mouse.set_button(mask, down);
            return;
        }
        // No session: clicks made now must not be replayed later. Keep only
        // what is held, to assert once a session is up.
        let held = if down { self.mouse.buttons() | mask } else { self.mouse.buttons() & !mask };
        self.mouse = MouseAccumulator::new();
        self.mouse.set_button(held, true);
    }

    /// Scroll in detents: `wheel` > 0 away from the user, `pan` > 0 right.
    pub fn scroll(&mut self, wheel: i32, pan: i32) {
        if self.is_active() {
            self.mouse.add_scroll(wheel, pan);
        }
    }

    /// Release every key and button on the target (sent ahead of anything
    /// else). Also forgets locally held keys and buttons.
    pub fn release_all(&mut self) {
        self.keys.clear();
        self.consumer = 0;
        self.system = 0;
        self.mouse = MouseAccumulator::new();
        self.release_target();
    }

    /// Blink the receiver's LED.
    pub fn identify(&mut self) {
        self.identify = true;
    }

    /// Say whether the user is controlling the target from this device, so
    /// the receiver's light can show it (blue instead of green). Kept
    /// across reconnects, and only passed on to firmware that understands
    /// it (0.2.8 and later).
    pub fn set_controlling(&mut self, on: bool) {
        self.controlling = on;
    }

    /// Wake the target if it is asleep, as a key on a USB keyboard would;
    /// nothing is typed. Only passed on to a receiver that said it can
    /// ([`Event::CanWake`]): otherwise, and without a session, this does
    /// nothing. The target is awake once an [`Event::Status`] says so.
    pub fn wake(&mut self) {
        // Not kept for later: a wake-up is for the moment it was asked.
        self.wake = self.is_active() && self.can_wake;
    }

    /// The receiver said, in this session, that it can wake the target.
    pub fn can_wake(&self) -> bool {
        self.can_wake
    }

    /// Cancel jobs, send `ReleaseAll`, then ask the platform to close
    /// ([`Event::CloseConnection`]); no reconnect afterwards. Use it when the
    /// app leaves the foreground or the user disconnects.
    ///
    /// It stays in effect until [`start`](Self::start). With no connection
    /// open, `CloseConnection` tells the platform to drop a scan, a pending
    /// connect or the reconnect timer, and `Disconnected { reason: Closed,
    /// reconnect_in_ms: None, .. }` follows at once. Either way the end is
    /// reported once per shutdown: a connection that still comes up
    /// afterwards is closed without another `Disconnected`.
    pub fn shutdown(&mut self) {
        self.cancel_all();
        self.release_all();
        if self.run == Run::Started {
            self.run = Run::Stopping;
        }
        match self.phase {
            Phase::Active => {} // ReleaseAll goes out first, then we close.
            Phase::Handshaking { .. } => self.close(EndReason::Closed),
            // `on_disconnected` is due and reports the end.
            Phase::Closing => {}
            Phase::Disconnected => {
                // Nobody to send the ReleaseAll to, and a later session
                // starts with everything released anyway.
                self.release_all = false;
                if self.run == Run::Stopping {
                    self.run = Run::Stopped;
                    self.events.push_back(Event::CloseConnection);
                    self.events.push_back(Event::Disconnected {
                        reason: EndReason::Closed,
                        reconnect_in_ms: None,
                        rescan: false,
                    });
                }
            }
        }
    }

    // ------------------------------------------------------------- jobs ---

    /// Press `keys` in order (each acknowledged), hold, release.
    pub fn send_chord(&mut self, keys: &[HidKey]) -> Result<JobId, DriverError> {
        self.require_active()?;
        Ok(self.push_job(vec![Src::Chord(keys.to_vec())], 1, false, 0))
    }

    /// Type `text` with the target's `layout`. Nothing is queued if any
    /// character is unsupported. `key_delay_ms`: pause after each press and
    /// release (`None` = [`DriverConfig::key_delay_ms`]).
    pub fn type_text(&mut self, text: &str, layout: Layout, key_delay_ms: Option<u64>) -> Result<JobId, DriverError> {
        let strokes = layout.strokes(text)?;
        self.require_active()?;
        let total = strokes.len() as u32;
        let delay = key_delay_ms.unwrap_or(self.cfg.key_delay_ms);
        Ok(self.push_job(vec![Src::Type { strokes, next: 0, delay }], total, true, 0))
    }

    /// Play a macro (validated against `layout` first). `step_gap_ms`: an
    /// extra pause after each step that isn't a delay.
    pub fn run_macro(&mut self, m: &Macro, layout: Layout, step_gap_ms: u64) -> Result<JobId, DriverError> {
        hidcast_macros::validate(m, layout)?;
        self.require_active()?;
        let mut src = Vec::with_capacity(m.steps.len() * 2);
        for s in &m.steps {
            src.push(match s {
                Step::Chord(k) => Src::Chord(k.clone()),
                Step::Press(k) => Src::Press(k.clone()),
                Step::Release(k) => Src::Release(k.clone()),
                Step::Type(t) => Src::Type { strokes: layout.strokes(t)?, next: 0, delay: self.cfg.key_delay_ms },
                Step::Delay(d) => Src::Delay(d.as_millis() as u64),
            });
        }
        Ok(self.push_job(src, m.steps.len() as u32, false, step_gap_ms))
    }

    /// Stop a running or queued job. A running one releases everything.
    pub fn cancel(&mut self, job: JobId) {
        if self.jobs.front().is_some_and(|j| j.id == job) {
            self.fail_front(JobOutcome::Cancelled);
        } else if let Some(i) = self.jobs.iter().position(|j| j.id == job) {
            self.jobs.remove(i);
            self.events.push_back(Event::JobDone { job, outcome: JobOutcome::Cancelled });
        }
    }

    pub fn cancel_all(&mut self) {
        while let Some(j) = self.jobs.back().map(|j| j.id) {
            self.cancel(j);
        }
    }

    // --------------------------------------------------------- internals ---

    fn require_active(&self) -> Result<(), DriverError> {
        if self.is_active() { Ok(()) } else { Err(DriverError::NotActive) }
    }

    fn close(&mut self, reason: EndReason) {
        if matches!(self.phase, Phase::Closing | Phase::Disconnected) && self.end_reason.is_some() {
            return;
        }
        self.end_reason = Some(reason);
        self.phase = Phase::Closing;
        self.outbox.clear();
        self.events.push_back(Event::CloseConnection);
    }

    fn became_active(&mut self, now: u64) {
        self.phase = Phase::Active;
        self.was_active = true;
        // The target holds nothing yet: assert what the user holds now.
        self.out.reset();
        self.send_live();
        self.last_send = now;
        self.events.push_back(Event::Active);
    }

    fn on_device_msg(&mut self, m: DeviceMsg, now: u64) {
        match m {
            DeviceMsg::Leds(l) => self.events.push_back(Event::Leds(l)),
            DeviceMsg::Status(s) => self.events.push_back(Event::Status(s)),
            DeviceMsg::LinkQuality { rssi } => self.events.push_back(Event::LinkQuality(rssi)),
            DeviceMsg::TargetOs(os) => self.events.push_back(Event::TargetOs(os)),
            DeviceMsg::SyncAck(n) => {
                if let Some(job) = self.jobs.front_mut()
                    && let Wait::Sync { id, .. } = job.wait
                    && seq_le(id, n)
                {
                    job.wait = Wait::None;
                    self.advance_jobs(now);
                }
            }
            DeviceMsg::Features(f) => self.features = f,
            DeviceMsg::CanWake(on) => {
                self.can_wake = on;
                self.wake &= on;
                self.events.push_back(Event::CanWake(on));
            }
            DeviceMsg::EnteringBootloader | DeviceMsg::Confirm => {}
        }
    }

    /// Highest priority first, like the desktop link. Queued transitions go
    /// before a job's `Sync` (which vouches for them) and before the mouse
    /// accumulator (whose state is newer than anything queued).
    fn pick(&mut self, now: u64) -> Option<HostMsg> {
        Some(if self.release_all {
            self.release_all = false;
            HostMsg::ReleaseAll
        } else if let Some(t) = self.out.pop() {
            match t {
                Transition::Keyboard(r) => HostMsg::Keyboard(r),
                Transition::Consumer(u) => HostMsg::Consumer(u),
                Transition::System(u) => HostMsg::System(u),
                Transition::Mouse(m) => HostMsg::Mouse(m),
            }
        } else if let Some(n) = self.sync_request.take() {
            HostMsg::Sync(n)
        } else if self.identify {
            self.identify = false;
            HostMsg::Identify
        } else if self.wake {
            self.wake = false;
            HostMsg::Wake
        } else if self.features & feature::CONTROLLING != 0 && self.controlling_told != Some(self.controlling) {
            self.controlling_told = Some(self.controlling);
            HostMsg::Controlling(self.controlling)
        } else if let Some(m) = self.mouse.take() {
            HostMsg::Mouse(m)
        } else if now >= self.last_send + self.cfg.heartbeat_ms {
            HostMsg::Heartbeat
        } else {
            return None;
        })
    }

    fn push_job(&mut self, src: Vec<Src>, total: u32, per_stroke: bool, gap: u64) -> JobId {
        let id = self.job_next;
        self.job_next += 1;
        let n = src.len();
        let mut q = VecDeque::with_capacity(n * 2);
        for (i, s) in src.into_iter().enumerate() {
            let pause = gap > 0 && i + 1 < n && !matches!(s, Src::Delay(_));
            q.push_back(s);
            if pause {
                q.push_back(Src::Gap(gap));
            }
        }
        self.jobs.push_back(Job {
            id,
            total,
            done: 0,
            started: false,
            per_stroke,
            src: q,
            ops: VecDeque::new(),
            held: Held::default(),
            wait: Wait::None,
            finishing: false,
        });
        id
    }

    fn advance_jobs(&mut self, now: u64) {
        if self.phase != Phase::Active {
            return;
        }
        loop {
            let Some(job) = self.jobs.front_mut() else { return };
            match job.wait {
                Wait::Sync { deadline, .. } => {
                    if now >= deadline {
                        self.fail_front(JobOutcome::Failed("the receiver didn't acknowledge in time".into()));
                        continue;
                    }
                    return;
                }
                Wait::Until(t) if now < t => return,
                _ => job.wait = Wait::None,
            }
            if !job.started {
                job.started = true;
                self.events.push_back(Event::JobProgress { job: job.id, done: 0, total: job.total });
            }
            let Some(op) = job.next_op(self.cfg.chord_hold_ms) else {
                let id = job.id;
                self.jobs.pop_front();
                self.events.push_back(Event::JobDone { job: id, outcome: JobOutcome::Done });
                self.send_live();
                continue;
            };
            match op {
                Op::Kb(r) => self.submit(Transition::Keyboard(r)),
                Op::Consumer(u) => self.submit(Transition::Consumer(u)),
                Op::System(u) => self.submit(Transition::System(u)),
                Op::ReleaseAll => self.release_target(),
                Op::Sync => {
                    let id = self.sync_next;
                    self.sync_next = self.sync_next.wrapping_add(1);
                    self.sync_request = Some(id);
                    job.wait = Wait::Sync { id, deadline: now + self.cfg.sync_timeout_ms };
                }
                Op::Sleep(ms) => job.wait = Wait::Until(now + ms),
                Op::Progress => {
                    job.done += 1;
                    self.events.push_back(Event::JobProgress { job: job.id, done: job.done, total: job.total });
                }
            }
        }
    }

    /// The running job failed or was cancelled: some of its keys may be
    /// down, so the target releases everything; then, unless another job is
    /// waiting, what the user holds is pressed again.
    fn fail_front(&mut self, outcome: JobOutcome) {
        if let Some(j) = self.jobs.pop_front() {
            self.sync_request = None;
            self.release_target();
            self.events.push_back(Event::JobDone { job: j.id, outcome });
            self.send_live();
        }
    }

    /// The connection is gone. Whatever the jobs held goes with it: the
    /// next session asserts only what the user holds.
    fn fail_jobs(&mut self, why: &str) {
        for j in self.jobs.drain(..) {
            self.events.push_back(Event::JobDone { job: j.id, outcome: JobOutcome::Failed(why.to_string()) });
        }
        self.sync_request = None;
    }
}

/// `a` is at or before `b` in wrapping u32 sequence space.
fn seq_le(a: u32, b: u32) -> bool {
    (b.wrapping_sub(a) as i32) >= 0
}

// --------------------------------------------------------------- job model ---

enum Src {
    Chord(Vec<HidKey>),
    Press(Vec<HidKey>),
    Release(Vec<HidKey>),
    Type { strokes: Vec<Stroke>, next: usize, delay: u64 },
    Delay(u64),
    /// The extra pause between macro steps (no progress).
    Gap(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Kb(KeyboardReport),
    Consumer(u16),
    System(u8),
    ReleaseAll,
    /// Ask for a `SyncAck` and wait for it.
    Sync,
    Sleep(u64),
    Progress,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wait {
    None,
    Sync { id: u32, deadline: u64 },
    Until(u64),
}

/// Keys held by macro `press` steps.
#[derive(Default, Clone)]
struct Held {
    kb: KeyboardState,
    consumer: u16,
    system: u8,
}

impl Held {
    fn any(&self) -> bool {
        self.kb.any_pressed() || self.consumer != 0 || self.system != 0
    }

    fn set(&mut self, k: HidKey, down: bool) -> Op {
        match k {
            HidKey::Keyboard(u) => {
                if down {
                    self.kb.press(u);
                } else {
                    self.kb.release(u);
                }
                Op::Kb(self.kb.report())
            }
            HidKey::Consumer(u) => {
                self.consumer = if down { u } else if self.consumer == u { 0 } else { self.consumer };
                Op::Consumer(self.consumer)
            }
            HidKey::System(u) => {
                self.system = if down { u } else if self.system == u { 0 } else { self.system };
                Op::System(self.system)
            }
        }
    }
}

struct Job {
    id: JobId,
    total: u32,
    done: u32,
    started: bool,
    /// Progress counts typed characters (a typing job) rather than steps.
    per_stroke: bool,
    src: VecDeque<Src>,
    ops: VecDeque<Op>,
    held: Held,
    wait: Wait,
    finishing: bool,
}

impl Job {
    fn next_op(&mut self, chord_hold: u64) -> Option<Op> {
        loop {
            if let Some(op) = self.ops.pop_front() {
                return Some(op);
            }
            if !self.expand(chord_hold) {
                return None;
            }
        }
    }

    /// Turn the next piece of source into ops. `false` when there's nothing left.
    fn expand(&mut self, chord_hold: u64) -> bool {
        let ops = &mut self.ops;
        let Some(src) = self.src.front_mut() else {
            if !self.finishing && self.held.any() {
                self.finishing = true;
                self.held = Held::default();
                ops.extend([Op::ReleaseAll, Op::Sync]);
                return true;
            }
            return false;
        };
        let mut pop = true;
        let press = matches!(src, Src::Press(_));
        match src {
            Src::Chord(keys) => {
                let before = self.held.clone();
                let (mut consumer, mut system) = (false, false);
                for &k in keys.iter() {
                    consumer |= matches!(k, HidKey::Consumer(_));
                    system |= matches!(k, HidKey::System(_));
                    ops.extend([self.held.set(k, true), Op::Sync]);
                }
                ops.push_back(Op::Sleep(hidcast_capture::chord_hold_ms(keys, chord_hold)));
                self.held = before;
                ops.push_back(Op::Kb(self.held.kb.report()));
                if consumer {
                    ops.push_back(Op::Consumer(self.held.consumer));
                }
                if system {
                    ops.push_back(Op::System(self.held.system));
                }
                ops.extend([Op::Sync, Op::Progress]);
            }
            Src::Press(keys) | Src::Release(keys) => {
                for &k in keys.iter() {
                    ops.extend([self.held.set(k, press), Op::Sync]);
                }
                ops.push_back(Op::Progress);
            }
            Src::Type { strokes, next, delay } => {
                if let Some(s) = strokes.get(*next) {
                    *next += 1;
                    let down = KeyboardReport { modifiers: s.modifiers, keys: [s.usage, 0, 0, 0, 0, 0] };
                    ops.extend([
                        Op::Kb(down),
                        Op::Sync,
                        Op::Sleep(*delay),
                        Op::Kb(KeyboardReport::EMPTY),
                        Op::Sync,
                        Op::Sleep(*delay),
                    ]);
                    if self.per_stroke {
                        ops.push_back(Op::Progress);
                    }
                    pop = false;
                } else if !self.per_stroke {
                    ops.push_back(Op::Progress);
                }
            }
            Src::Delay(ms) => ops.extend([Op::Sleep(*ms), Op::Progress]),
            Src::Gap(ms) => ops.push_back(Op::Sleep(*ms)),
        }
        if pop {
            self.src.pop_front();
        }
        true
    }
}
