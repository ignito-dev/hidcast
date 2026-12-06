//! OS-independent input routing: hotkey detection, grab state, command layer,
//! stuck-key prevention and mouse coalescing.
//!
//! The [`Router`] implements [`EventSink`], so a capture backend calls it
//! synchronously from its OS hook and gets back a [`Verdict`]. Everything the
//! link layer needs comes out of a non-blocking channel as [`Output`]s. Mouse
//! motion is *not* queued per event: it accumulates in a shared
//! [`MouseAccumulator`] and a single [`Output::MouseDirty`] tells the link to
//! pull from [`MouseHandle::take`] when it can send.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};
use hidcast_proto::hid::{usage, KeyboardReport, KeyboardState, MouseAccumulator, MouseReport};

use crate::hotkey::HotkeyConfig;
use crate::keymap::{HidKey, OsKey};
use crate::{EventSink, RawEvent, Verdict};

/// One "notch" of a wheel in [`RawEvent::Scroll`] units.
pub const SCROLL_UNITS_PER_DETENT: i32 = 120;

/// Soft actions requested from the command layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Press these keys in order, then release them all (e.g. Ctrl+Alt+Del).
    SendChord(Vec<HidKey>),
    /// Run user macro 1–9.
    RunMacro(u8),
    /// The hotkey prefix was pressed: cancel a running macro, if any.
    Cancel,
}

/// Why the grab ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReleaseReason {
    /// Hotkey pressed twice (prefix + hotkey).
    Hotkey,
    /// Prefix + Esc.
    Escape,
    /// Prefix with no follow-up key in time.
    CommandTimeout,
    /// Link reported down for longer than [`RouterConfig::link_down_release`].
    LinkDown,
    /// Grab lasted longer than [`RouterConfig::max_grab`].
    MaxDuration,
    /// [`Router::force_release`] (session lock, sleep, app error, …).
    Forced,
    /// The backend lost its hook / tap.
    CaptureLost,
    /// The hotkey was pressed again while waiting for keys to be released
    /// before grabbing (Linux).
    PendingCancelled,
    /// Keys or buttons stayed down for [`RouterConfig::pending_grab_timeout`]
    /// after the hotkey, so the grab never started (Linux).
    PendingTimeout,
    /// The backend could not take the input devices over
    /// ([`EventSink::on_grab_failed`]).
    GrabFailed,
    /// Both Shift keys held for [`RouterConfig::both_shifts_release`]
    /// (a second way to return control, whatever the hotkey is).
    BothShifts,
}

/// Everything the link layer / app needs to act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Output {
    /// Grab started: input now goes to the target. Call `set_grab(true)`.
    Engaged,
    /// Grab ended. Always preceded by `ReleaseAll` if anything could have
    /// been sent. Call `set_grab(false)`.
    Released(ReleaseReason),
    /// New full keyboard snapshot for the target.
    Keyboard(KeyboardReport),
    /// Mouse state is pending in the shared accumulator; pull it with
    /// [`MouseHandle::take`]. Sent at most once until the accumulator drains.
    MouseDirty,
    /// Consumer usage now held (0 = none).
    Consumer(u16),
    /// System Control usage now held (0 = none).
    System(u8),
    /// Release everything on the target.
    ReleaseAll,
    Command(Command),
    /// Command layer entered (`true`) or left without releasing (`false`).
    CommandLayer(bool),
}

/// Router state, for UI display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Released,
    /// Hotkey seen, waiting for every key/button to be released before
    /// grabbing (only with [`RouterConfig::defer_grab_until_idle`]). Input
    /// still goes to the local OS and nothing is sent to the target. Ends
    /// in `Grabbed`, or in `Released` by the hotkey again or after
    /// [`RouterConfig::pending_grab_timeout`].
    PendingGrab,
    Grabbed,
    /// Hotkey prefix pressed while grabbed; next key is a command.
    Command,
}

/// How long both Shift keys are held to return control (the default).
pub const BOTH_SHIFTS_HOLD: Duration = Duration::from_millis(500);

#[derive(Clone, Debug)]
pub struct RouterConfig {
    pub hotkey: HotkeyConfig,
    /// How long the command layer waits for its key (default 1.5 s).
    pub command_timeout: Duration,
    /// Release if the link is reported down this long while grabbed
    /// (default 2 s). Only active once [`Router::set_link_up`] was called.
    pub link_down_release: Duration,
    /// Only grab once no keys/buttons are physically held (needed for
    /// evdev's EVIOCGRAB, which would otherwise leave keys stuck locally).
    pub defer_grab_until_idle: bool,
    /// How long a deferred grab waits for the keys and buttons to be
    /// released before it gives up (default 5 s). Without a limit, a key
    /// whose release was never seen would leave the router waiting for
    /// good, with every later hotkey press only cancelling and re-arming it.
    pub pending_grab_timeout: Duration,
    /// Hard cap on a single grab; `None` = unlimited. Used by the demo.
    pub max_grab: Option<Duration>,
    /// Double-tap hotkey: each press must be shorter than this (so holding
    /// AltGr to type never triggers). Default 250 ms.
    pub tap_max_hold: Duration,
    /// While grabbed (or in the command layer), holding both Shift keys
    /// this long releases the grab, whatever the hotkey. Default
    /// [`BOTH_SHIFTS_HOLD`]; `None` = off. The hold keeps two Shift presses
    /// that overlap while typing from ending control.
    pub both_shifts_release: Option<Duration>,
}

impl Default for RouterConfig {
    fn default() -> Self {
        Self {
            hotkey: HotkeyConfig::default(),
            command_timeout: Duration::from_millis(1500),
            link_down_release: Duration::from_secs(2),
            defer_grab_until_idle: cfg!(target_os = "linux"),
            pending_grab_timeout: Duration::from_secs(5),
            max_grab: None,
            tap_max_hold: Duration::from_millis(250),
            both_shifts_release: Some(BOTH_SHIFTS_HOLD),
        }
    }
}

struct MouseShared {
    acc: Mutex<MouseAccumulator>,
    notified: AtomicBool,
}

/// Link-side access to the coalesced mouse state.
#[derive(Clone)]
pub struct MouseHandle(Arc<MouseShared>);

impl MouseHandle {
    /// Take one report's worth of pending mouse state. Call until `None`
    /// whenever the link can send; a fresh [`Output::MouseDirty`] arrives
    /// once new state accumulates after the accumulator drained.
    pub fn take(&self) -> Option<MouseReport> {
        let mut acc = lock(&self.0.acc);
        let r = acc.take();
        if !acc.is_pending() {
            self.0.notified.store(false, Ordering::Release);
        }
        r
    }

    pub fn is_pending(&self) -> bool {
        lock(&self.0.acc).is_pending()
    }

    /// A button change is pending, not just motion (see
    /// [`MouseAccumulator::has_button_change`]): the link sends it ahead of
    /// a key pressed after it, where motion alone can wait.
    pub fn has_button_change(&self) -> bool {
        lock(&self.0.acc).has_button_change()
    }

    /// Currently held buttons.
    pub fn buttons(&self) -> u8 {
        lock(&self.0.acc).buttons()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic elsewhere must never wedge an OS hook.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct Inner {
    cfg: RouterConfig,
    mode: Mode,
    command_since: Instant,
    grabbed_since: Option<Instant>,
    /// When the deferred grab started waiting for keys to be released.
    pending_since: Option<Instant>,
    /// Keys whose key-down was passed to the local OS.
    local_keys: BTreeMap<OsKey, Option<HidKey>>,
    /// Keys whose key-down was swallowed (key-up must be swallowed too).
    swallowed_keys: BTreeMap<OsKey, Option<HidKey>>,
    local_buttons: u8,
    swallowed_buttons: u8,
    remote: KeyboardState,
    consumer_held: u16,
    system_held: u8,
    scroll_rem: (i32, i32),
    /// (up, since) once the app reports link state.
    link: Option<(bool, Instant)>,
    tap: Tap,
    /// When both Shift keys became held while grabbed.
    both_shifts_since: Option<Instant>,
    /// `false`: the hotkey and [`Router`]-initiated grabs are refused (see
    /// [`Router::set_engage_allowed`]).
    engage_allowed: bool,
}

/// Double-tap detector state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tap {
    Idle,
    FirstDown { at: Instant },
    FirstUp { first_down: Instant },
    SecondDown { at: Instant },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TapSignal {
    None,
    /// Second press of a candidate double tap began.
    SecondDown,
    /// Double tap completed (on the second release).
    Triggered,
    /// A second press was in progress but the double tap failed.
    Aborted,
}

/// See the module docs. Create with [`Router::new`], hand a clone of the
/// `Arc` to the backend as its sink.
pub struct Router {
    inner: Mutex<Inner>,
    tx: Sender<Output>,
    mouse: Arc<MouseShared>,
    grabbed: AtomicBool,
}

impl Router {
    pub fn new(cfg: RouterConfig) -> (Arc<Self>, Receiver<Output>) {
        let (tx, rx) = crossbeam_channel::unbounded();
        let now = Instant::now();
        let r = Router {
            inner: Mutex::new(Inner {
                cfg,
                mode: Mode::Released,
                command_since: now,
                grabbed_since: None,
                pending_since: None,
                local_keys: BTreeMap::new(),
                swallowed_keys: BTreeMap::new(),
                local_buttons: 0,
                swallowed_buttons: 0,
                remote: KeyboardState::new(),
                consumer_held: 0,
                system_held: 0,
                scroll_rem: (0, 0),
                link: None,
                tap: Tap::Idle,
                both_shifts_since: None,
                engage_allowed: true,
            }),
            tx,
            mouse: Arc::new(MouseShared { acc: Mutex::new(MouseAccumulator::new()), notified: AtomicBool::new(false) }),
            grabbed: AtomicBool::new(false),
        };
        (Arc::new(r), rx)
    }

    pub fn mouse(&self) -> MouseHandle {
        MouseHandle(self.mouse.clone())
    }

    pub fn mode(&self) -> Mode {
        lock(&self.inner).mode
    }

    pub fn is_grabbed(&self) -> bool {
        self.grabbed.load(Ordering::Acquire)
    }

    /// Allow or refuse starting a grab. While refused, the hotkey is not
    /// swallowed (its keys reach the local OS as ordinary keys) and does
    /// nothing; a pending grab (Linux, waiting for keys to be released) is
    /// cancelled. An existing grab is **not** ended: call
    /// [`Router::force_release`] for that. The app uses this when taking
    /// control would loop (the receiver is plugged into this computer), and
    /// while this computer is locked, switched to another session or going
    /// to sleep: a backend that reads the devices directly still sees the
    /// hotkey then.
    pub fn set_engage_allowed(&self, allowed: bool) {
        let mut g = lock(&self.inner);
        g.engage_allowed = allowed;
        if !allowed && g.mode == Mode::PendingGrab {
            Cx { inner: &mut g, router: self }.release(ReleaseReason::PendingCancelled);
        }
    }

    pub fn engage_allowed(&self) -> bool {
        lock(&self.inner).engage_allowed
    }

    pub fn set_hotkey(&self, hotkey: HotkeyConfig) {
        lock(&self.inner).cfg.hotkey = hotkey;
    }

    /// Turn the both-Shifts release on (with this hold) or off.
    pub fn set_both_shifts_release(&self, hold: Option<Duration>) {
        let mut g = lock(&self.inner);
        g.cfg.both_shifts_release = hold;
        g.both_shifts_since = None;
    }

    /// Process one event at time `now` (tests; backends use `on_event`).
    pub fn handle_at(&self, ev: RawEvent, now: Instant) -> Verdict {
        let mut g = lock(&self.inner);
        let mut cx = Cx { inner: &mut g, router: self };
        cx.check_timeouts(now);
        cx.event(ev, now)
    }

    /// Drive timeouts (command layer, pending grab, link watchdog, max
    /// grab). Call every ~50 ms from any thread.
    pub fn tick(&self, now: Instant) {
        let mut g = lock(&self.inner);
        Cx { inner: &mut g, router: self }.check_timeouts(now);
    }

    /// Report link state. Once called, a link that stays down for
    /// [`RouterConfig::link_down_release`] while grabbed releases the grab.
    pub fn set_link_up(&self, up: bool) {
        self.set_link_up_at(up, Instant::now());
    }

    pub fn set_link_up_at(&self, up: bool, now: Instant) {
        let mut g = lock(&self.inner);
        match g.link {
            Some((cur, _)) if cur == up => {}
            _ => g.link = Some((up, now)),
        }
        Cx { inner: &mut g, router: self }.check_timeouts(now);
    }

    /// Release the grab immediately (session lock, sleep, errors): the
    /// target gets `ReleaseAll`, the backend is told to ungrab, and a
    /// pending grab is dropped. Nothing is remembered, so control only
    /// starts again when the user asks for it.
    pub fn force_release(&self) {
        self.release_with(ReleaseReason::Forced);
    }

    fn release_with(&self, reason: ReleaseReason) {
        let mut g = lock(&self.inner);
        Cx { inner: &mut g, router: self }.release(reason);
    }

    fn emit(&self, o: Output) {
        let _ = self.tx.send(o);
    }

    fn with_mouse(&self, f: impl FnOnce(&mut MouseAccumulator)) {
        let mut acc = lock(&self.mouse.acc);
        f(&mut acc);
        if acc.is_pending() && !self.mouse.notified.swap(true, Ordering::AcqRel) {
            self.emit(Output::MouseDirty);
        }
    }
}

impl EventSink for Router {
    fn on_event(&self, ev: RawEvent) -> Verdict {
        self.handle_at(ev, Instant::now())
    }

    fn wants_grab(&self) -> bool {
        self.is_grabbed()
    }

    fn on_capture_lost(&self) {
        self.release_with(ReleaseReason::CaptureLost);
    }

    fn on_grab_failed(&self) {
        self.release_with(ReleaseReason::GrabFailed);
    }
}

struct Cx<'a> {
    inner: &'a mut Inner,
    router: &'a Router,
}

const KEY_L: u8 = 0x0F;
const KEY_BACKSPACE: u8 = 0x2A;
const KEY_1: u8 = 0x1E;
const KEY_9: u8 = 0x26;
const KP_1: u8 = 0x59;
const KP_9: u8 = 0x61;
const KP_DOT: u8 = 0x63;

impl Cx<'_> {
    fn emit(&self, o: Output) {
        self.router.emit(o);
    }

    fn grabbed(&self) -> bool {
        matches!(self.inner.mode, Mode::Grabbed | Mode::Command)
    }

    fn phys_mods(&self) -> u8 {
        self.inner
            .local_keys
            .values()
            .chain(self.inner.swallowed_keys.values())
            .flatten()
            .fold(0, |m, k| m | k.modifier_bit())
    }

    fn all_idle(&self) -> bool {
        let i = &*self.inner;
        i.local_keys.is_empty() && i.swallowed_keys.is_empty() && i.local_buttons == 0 && i.swallowed_buttons == 0
    }

    /// Feed a fresh (non-repeat) key transition or a button press to the
    /// double-tap detector. `tap_key` is whether it is the hotkey's key.
    fn tap_track(&mut self, tap_key: bool, down: bool, now: Instant) -> TapSignal {
        let Some((_, window_ms)) = self.inner.cfg.hotkey.tap_key() else {
            return TapSignal::None;
        };
        let window = Duration::from_millis(window_ms as u64);
        let max_hold = self.inner.cfg.tap_max_hold;
        let prev = self.inner.tap;
        let (next, sig) = match (tap_key, down, prev) {
            (true, true, Tap::FirstUp { first_down }) if now.saturating_duration_since(first_down) <= window => {
                (Tap::SecondDown { at: now }, TapSignal::SecondDown)
            }
            (true, true, Tap::SecondDown { .. }) => (Tap::Idle, TapSignal::Aborted),
            (true, true, _) => (Tap::FirstDown { at: now }, TapSignal::None),
            (true, false, Tap::FirstDown { at }) if now.saturating_duration_since(at) < max_hold => {
                (Tap::FirstUp { first_down: at }, TapSignal::None)
            }
            (true, false, Tap::SecondDown { at }) if now.saturating_duration_since(at) < max_hold => {
                (Tap::Idle, TapSignal::Triggered)
            }
            (true, false, Tap::SecondDown { .. }) => (Tap::Idle, TapSignal::Aborted),
            (true, false, _) => (Tap::Idle, TapSignal::None),
            // Releases of other keys don't interrupt a tap sequence.
            (false, false, t) => (t, TapSignal::None),
            // Any other key or button press breaks it.
            (false, true, Tap::SecondDown { .. }) => (Tap::Idle, TapSignal::Aborted),
            (false, true, _) => (Tap::Idle, TapSignal::None),
        };
        self.inner.tap = next;
        sig
    }

    fn check_timeouts(&mut self, now: Instant) {
        if self.inner.mode == Mode::Command
            && now.saturating_duration_since(self.inner.command_since) >= self.inner.cfg.command_timeout
        {
            self.release(ReleaseReason::CommandTimeout);
            return;
        }
        if self.inner.mode == Mode::PendingGrab
            && let Some(t) = self.inner.pending_since
            && now.saturating_duration_since(t) >= self.inner.cfg.pending_grab_timeout
        {
            self.release(ReleaseReason::PendingTimeout);
            return;
        }
        if !self.grabbed() {
            return;
        }
        if let Some(t) = self.inner.both_shifts_since
            && let Some(hold) = self.inner.cfg.both_shifts_release
            && now.saturating_duration_since(t) >= hold
        {
            self.release(ReleaseReason::BothShifts);
            return;
        }
        let since = self.inner.grabbed_since.unwrap_or(now);
        if let Some(max) = self.inner.cfg.max_grab
            && now.saturating_duration_since(since) >= max {
                self.release(ReleaseReason::MaxDuration);
                return;
            }
        if let Some((false, down_since)) = self.inner.link {
            let from = down_since.max(since);
            if now.saturating_duration_since(from) >= self.inner.cfg.link_down_release {
                self.release(ReleaseReason::LinkDown);
            }
        }
    }

    fn event(&mut self, ev: RawEvent, now: Instant) -> Verdict {
        match ev {
            RawEvent::Key { code, down, repeat } => self.key(code, down, repeat, now),
            RawEvent::MouseMove { dx, dy } => {
                if !self.grabbed() {
                    return Verdict::Pass;
                }
                if dx != 0 || dy != 0 {
                    self.router.with_mouse(|m| m.add_motion(dx, dy));
                }
                Verdict::Swallow
            }
            RawEvent::MouseButton { button, down } => self.button(button, down, now),
            RawEvent::Scroll { v120, h120 } => {
                if !self.grabbed() {
                    return Verdict::Pass;
                }
                let (rv, rh) = &mut self.inner.scroll_rem;
                *rv += v120;
                *rh += h120;
                let dv = *rv / SCROLL_UNITS_PER_DETENT;
                let dh = *rh / SCROLL_UNITS_PER_DETENT;
                *rv -= dv * SCROLL_UNITS_PER_DETENT;
                *rh -= dh * SCROLL_UNITS_PER_DETENT;
                if dv != 0 || dh != 0 {
                    self.router.with_mouse(|m| m.add_scroll(dv, dh));
                }
                Verdict::Swallow
            }
        }
    }

    fn button(&mut self, button: u8, down: bool, now: Instant) -> Verdict {
        if down {
            self.tap_track(false, true, now);
            if self.grabbed() {
                self.inner.swallowed_buttons |= button;
                self.router.with_mouse(|m| m.set_button(button, true));
                Verdict::Swallow
            } else {
                self.inner.local_buttons |= button;
                Verdict::Pass
            }
        } else if self.inner.swallowed_buttons & button != 0 {
            self.inner.swallowed_buttons &= !button;
            if self.grabbed() {
                self.router.with_mouse(|m| m.set_button(button, false));
            }
            self.maybe_finish_pending(now);
            Verdict::Swallow
        } else if self.inner.local_buttons & button != 0 {
            self.inner.local_buttons &= !button;
            self.maybe_finish_pending(now);
            Verdict::Pass
        } else if self.grabbed() {
            Verdict::Swallow
        } else {
            Verdict::Pass
        }
    }

    fn key(&mut self, code: OsKey, down: bool, repeat: bool, now: Instant) -> Verdict {
        let v = self.key_inner(code, down, repeat, now);
        self.update_both_shifts(now);
        v
    }

    /// Start or stop the both-Shifts timer (fires in `check_timeouts`).
    fn update_both_shifts(&mut self, now: Instant) {
        use hidcast_proto::hid::modifier::{LEFT_SHIFT, RIGHT_SHIFT};
        const BOTH: u8 = LEFT_SHIFT | RIGHT_SHIFT;
        if self.inner.cfg.both_shifts_release.is_some() && self.grabbed() && self.phys_mods() & BOTH == BOTH {
            self.inner.both_shifts_since.get_or_insert(now);
        } else {
            self.inner.both_shifts_since = None;
        }
    }

    fn key_inner(&mut self, code: OsKey, down: bool, repeat: bool, now: Instant) -> Verdict {
        let swallow_if_grabbed = if self.grabbed() { Verdict::Swallow } else { Verdict::Pass };
        // Windows' AltGr fake LCtrl: invisible to hotkeys and the target.
        if code.is_altgr_fake_ctrl() {
            return swallow_if_grabbed;
        }
        let hid = code.to_hid();
        let is_tap_key = hid.is_some() && self.inner.cfg.hotkey.tap_key().map(|(k, _)| k) == hid;

        if !down {
            let held_here = self.inner.swallowed_keys.contains_key(&code) || self.inner.local_keys.contains_key(&code);
            let sig = if held_here { self.tap_track(is_tap_key, false, now) } else { TapSignal::None };
            if let Some(h) = self.inner.swallowed_keys.remove(&code) {
                if self.grabbed() {
                    self.forward_up(h);
                }
                self.on_tap_release(sig, now);
                self.maybe_finish_pending(now);
                return Verdict::Swallow;
            }
            if self.inner.local_keys.remove(&code).is_some() {
                self.on_tap_release(sig, now);
                self.maybe_finish_pending(now);
                return Verdict::Pass;
            }
            return swallow_if_grabbed;
        }

        // Key down. Autorepeat: anything already down, or flagged by the OS.
        if self.inner.swallowed_keys.contains_key(&code) {
            return Verdict::Swallow;
        }
        if self.inner.local_keys.contains_key(&code) || repeat {
            return swallow_if_grabbed;
        }

        let tap = self.tap_track(is_tap_key, true, now);
        let held = self.phys_mods();
        let is_chord = hid.is_some_and(|h| self.inner.cfg.hotkey.chord_matches(h, held));
        match self.inner.mode {
            Mode::Released => {
                // Swallow the second tap's press (and so its release); the
                // grab starts on that release.
                if self.inner.engage_allowed && (is_chord || tap == TapSignal::SecondDown) {
                    self.inner.swallowed_keys.insert(code, hid);
                    if is_chord {
                        self.engage(now);
                    }
                    Verdict::Swallow
                } else {
                    self.inner.local_keys.insert(code, hid);
                    Verdict::Pass
                }
            }
            Mode::PendingGrab => {
                // Not grabbed yet: the OS sees it (evdev non-exclusive).
                self.inner.local_keys.insert(code, hid);
                if is_chord {
                    self.release(ReleaseReason::PendingCancelled);
                }
                Verdict::Pass
            }
            Mode::Grabbed => {
                self.inner.swallowed_keys.insert(code, hid);
                if is_chord {
                    self.enter_command(now);
                } else if let Some(h) = hid {
                    // Double-tap presses are forwarded like any key.
                    self.forward_down(h);
                }
                Verdict::Swallow
            }
            Mode::Command => {
                self.inner.swallowed_keys.insert(code, hid);
                self.command_key(hid);
                Verdict::Swallow
            }
        }
    }

    /// Act on a double-tap completing (called after the key-up was handled).
    fn on_tap_release(&mut self, sig: TapSignal, now: Instant) {
        if sig != TapSignal::Triggered {
            return;
        }
        match self.inner.mode {
            Mode::Released => self.engage(now),
            Mode::PendingGrab => self.release(ReleaseReason::PendingCancelled),
            Mode::Grabbed => self.enter_command(now),
            Mode::Command => self.release(ReleaseReason::Hotkey),
        }
    }

    fn command_key(&mut self, hid: Option<HidKey>) {
        let Some(h) = hid else {
            return self.leave_command();
        };
        if self.inner.cfg.hotkey.tap_key().is_some_and(|(k, _)| k == h) {
            return; // first tap of a double tap; release happens on its completion
        }
        if self.inner.cfg.hotkey.chord_final_key(h) {
            return self.release(ReleaseReason::Hotkey);
        }
        if h.is_modifier() {
            return; // adjusting modifiers, or the first tap of a double tap
        }
        let HidKey::Keyboard(u) = h else {
            return self.leave_command();
        };
        let cmd = match u {
            usage::ESCAPE => return self.release(ReleaseReason::Escape),
            usage::DELETE | KEY_BACKSPACE | KP_DOT => Command::SendChord(vec![
                HidKey::Keyboard(usage::LEFT_CTRL),
                HidKey::Keyboard(usage::LEFT_ALT),
                HidKey::Keyboard(usage::DELETE),
            ]),
            KEY_L => Command::SendChord(vec![HidKey::Keyboard(usage::LEFT_GUI), HidKey::Keyboard(KEY_L)]),
            KEY_1..=KEY_9 => Command::RunMacro(u - KEY_1 + 1),
            KP_1..=KP_9 => Command::RunMacro(u - KP_1 + 1),
            _ => return self.leave_command(),
        };
        self.emit(Output::Command(cmd));
        self.leave_command();
    }

    fn leave_command(&mut self) {
        if self.inner.mode == Mode::Command {
            self.inner.mode = Mode::Grabbed;
            self.emit(Output::CommandLayer(false));
        }
    }

    fn enter_command(&mut self, now: Instant) {
        // Chord modifiers may have reached the target already: clear them.
        self.clear_remote_keys();
        self.emit(Output::Keyboard(KeyboardReport::EMPTY));
        self.inner.mode = Mode::Command;
        self.inner.command_since = now;
        self.emit(Output::Command(Command::Cancel));
        self.emit(Output::CommandLayer(true));
    }

    fn clear_remote_keys(&mut self) {
        self.inner.remote.clear();
        if self.inner.consumer_held != 0 {
            self.inner.consumer_held = 0;
            self.emit(Output::Consumer(0));
        }
        if self.inner.system_held != 0 {
            self.inner.system_held = 0;
            self.emit(Output::System(0));
        }
    }

    fn forward_down(&mut self, h: HidKey) {
        match h {
            HidKey::Keyboard(u) => {
                if self.inner.remote.press(u) {
                    self.emit(Output::Keyboard(self.inner.remote.report()));
                }
            }
            HidKey::Consumer(u) => {
                self.inner.consumer_held = u;
                self.emit(Output::Consumer(u));
            }
            HidKey::System(u) => {
                self.inner.system_held = u;
                self.emit(Output::System(u));
            }
        }
    }

    fn forward_up(&mut self, h: Option<HidKey>) {
        match h {
            Some(HidKey::Keyboard(u)) => {
                if self.inner.remote.release(u) {
                    self.emit(Output::Keyboard(self.inner.remote.report()));
                }
            }
            Some(HidKey::Consumer(u)) if self.inner.consumer_held == u => {
                self.inner.consumer_held = 0;
                self.emit(Output::Consumer(0));
            }
            Some(HidKey::System(u)) if self.inner.system_held == u => {
                self.inner.system_held = 0;
                self.emit(Output::System(0));
            }
            _ => {}
        }
    }

    fn engage(&mut self, now: Instant) {
        if !self.inner.engage_allowed {
            return;
        }
        if self.inner.cfg.defer_grab_until_idle && !self.all_idle() {
            self.inner.mode = Mode::PendingGrab;
            self.inner.pending_since = Some(now);
            return;
        }
        self.start_grab(now);
    }

    fn start_grab(&mut self, now: Instant) {
        self.inner.remote.clear();
        self.inner.consumer_held = 0;
        self.inner.system_held = 0;
        self.inner.scroll_rem = (0, 0);
        lock(&self.router.mouse.acc).reset();
        self.inner.mode = Mode::Grabbed;
        self.inner.grabbed_since = Some(now);
        self.inner.pending_since = None;
        self.router.grabbed.store(true, Ordering::Release);
        self.emit(Output::Engaged);
        self.inner.both_shifts_since = None;
        self.update_both_shifts(now);
    }

    fn maybe_finish_pending(&mut self, now: Instant) {
        if self.inner.mode == Mode::PendingGrab && self.all_idle() {
            self.start_grab(now);
        }
    }

    fn release(&mut self, reason: ReleaseReason) {
        match self.inner.mode {
            Mode::Released => return,
            Mode::PendingGrab => {}
            Mode::Grabbed | Mode::Command => self.emit(Output::ReleaseAll),
        }
        self.inner.mode = Mode::Released;
        self.inner.grabbed_since = None;
        self.inner.pending_since = None;
        self.inner.both_shifts_since = None;
        self.router.grabbed.store(false, Ordering::Release);
        self.inner.remote.clear();
        self.inner.consumer_held = 0;
        self.inner.system_held = 0;
        self.inner.scroll_rem = (0, 0);
        lock(&self.router.mouse.acc).reset();
        // swallowed_keys / swallowed_buttons stay so their key-ups are
        // swallowed too: the local OS never saw the key-downs.
        self.emit(Output::Released(reason));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hidcast_proto::hid::{button, modifier};

    const CTRL: u8 = usage::LEFT_CTRL;
    const RCTRL: u8 = usage::RIGHT_CTRL;
    const SHIFT: u8 = usage::LEFT_SHIFT;
    const F12: u8 = usage::F12;
    const A: u8 = 0x04;
    const B: u8 = 0x05;
    use Verdict::{Pass, Swallow};

    struct T {
        r: Arc<Router>,
        rx: Receiver<Output>,
        now: Instant,
    }

    fn k(u: u8) -> OsKey {
        OsKey::Hid(HidKey::Keyboard(u))
    }

    impl T {
        /// Chord hotkey Ctrl+Shift+F12 (most tests).
        fn new() -> Self {
            Self::with(RouterConfig {
                defer_grab_until_idle: false,
                hotkey: HotkeyConfig::parse("Ctrl+Shift+F12").unwrap(),
                ..Default::default()
            })
        }
        /// Default hotkey: double-tap Right Alt. Both Shifts: a 3 s hold,
        /// so the tests of that can tell "not yet" from "now".
        fn tap() -> Self {
            Self::with(RouterConfig { defer_grab_until_idle: false, both_shifts_release: Some(Duration::from_secs(3)), ..Default::default() })
        }
        fn at(&mut self, ms: u64) -> &mut Self {
            self.now += Duration::from_millis(ms);
            self
        }
        /// Press and release `u`, holding it `hold` ms. Returns (down, up) verdicts.
        fn press(&mut self, u: u8, hold: u64) -> (Verdict, Verdict) {
            let d = self.down(u);
            self.now += Duration::from_millis(hold);
            (d, self.up(u))
        }
        fn with(cfg: RouterConfig) -> Self {
            let (r, rx) = Router::new(cfg);
            T { r, rx, now: Instant::now() }
        }
        fn ev(&self, e: RawEvent) -> Verdict {
            self.r.handle_at(e, self.now)
        }
        fn down(&self, u: u8) -> Verdict {
            self.ev(RawEvent::Key { code: k(u), down: true, repeat: false })
        }
        fn up(&self, u: u8) -> Verdict {
            self.ev(RawEvent::Key { code: k(u), down: false, repeat: false })
        }
        fn os(&self, code: OsKey, down: bool) -> Verdict {
            self.ev(RawEvent::Key { code, down, repeat: false })
        }
        fn advance(&mut self, ms: u64) {
            self.now += Duration::from_millis(ms);
            self.r.tick(self.now);
        }
        fn out(&self) -> Vec<Output> {
            self.rx.try_iter().collect()
        }
        /// Ctrl+Shift+F12 down then all up; returns verdicts of the 3 downs.
        fn hotkey(&self) -> [Verdict; 3] {
            [self.down(CTRL), self.down(SHIFT), self.down(F12)]
        }
        fn hotkey_up(&self) -> [Verdict; 3] {
            [self.up(F12), self.up(SHIFT), self.up(CTRL)]
        }
        fn engage(&self) {
            self.hotkey();
            self.hotkey_up();
            assert!(self.r.is_grabbed());
            self.out();
        }
    }

    fn kb(mods: u8, keys: &[u8]) -> Output {
        let mut k = [0u8; 6];
        k[..keys.len()].copy_from_slice(keys);
        Output::Keyboard(KeyboardReport { modifiers: mods, keys: k })
    }

    #[test]
    fn released_passes_everything() {
        let t = T::new();
        assert_eq!(t.down(A), Pass);
        assert_eq!(t.up(A), Pass);
        assert_eq!(t.ev(RawEvent::MouseMove { dx: 5, dy: 5 }), Pass);
        assert_eq!(t.ev(RawEvent::Scroll { v120: 120, h120: 0 }), Pass);
        assert_eq!(t.ev(RawEvent::MouseButton { button: button::LEFT, down: true }), Pass);
        assert_eq!(t.ev(RawEvent::MouseButton { button: button::LEFT, down: false }), Pass);
        assert!(t.out().is_empty());
        assert_eq!(t.r.mode(), Mode::Released);
    }

    #[test]
    fn chord_engages_either_modifier_order() {
        for order in [[CTRL, SHIFT], [SHIFT, CTRL]] {
            let t = T::new();
            assert_eq!(t.down(order[0]), Pass);
            assert_eq!(t.down(order[1]), Pass);
            assert_eq!(t.down(F12), Swallow);
            assert_eq!(t.out(), vec![Output::Engaged]);
            assert!(t.r.is_grabbed());
            // Modifiers were down locally before engaging: their ups pass.
            assert_eq!(t.up(order[0]), Pass);
            assert_eq!(t.up(order[1]), Pass);
            // Final key was swallowed: its up is swallowed.
            assert_eq!(t.up(F12), Swallow);
            assert!(t.out().is_empty(), "nothing reaches the target");
        }
    }

    #[test]
    fn right_side_modifiers_match_default() {
        let t = T::new();
        t.down(RCTRL);
        t.down(usage::RIGHT_SHIFT);
        assert_eq!(t.down(F12), Swallow);
        assert!(t.r.is_grabbed());
    }

    #[test]
    fn wrong_or_extra_modifiers_dont_match() {
        let t = T::new();
        t.down(CTRL);
        assert_eq!(t.down(F12), Pass);
        t.up(F12);
        t.down(SHIFT);
        t.down(usage::LEFT_ALT);
        assert_eq!(t.down(F12), Pass);
        assert!(!t.r.is_grabbed());
    }

    #[test]
    fn final_key_before_modifiers_doesnt_match() {
        let t = T::new();
        t.down(F12);
        t.down(CTRL);
        t.down(SHIFT);
        assert!(!t.r.is_grabbed());
    }

    #[test]
    fn grabbed_forwards_keys_and_drops_autorepeat() {
        let t = T::new();
        t.engage();
        assert_eq!(t.down(A), Swallow);
        assert_eq!(t.out(), vec![kb(0, &[A])]);
        // OS autorepeat: flagged, or just a second key-down.
        assert_eq!(t.ev(RawEvent::Key { code: k(A), down: true, repeat: true }), Swallow);
        assert_eq!(t.down(A), Swallow);
        assert!(t.out().is_empty());
        assert_eq!(t.down(SHIFT), Swallow);
        assert_eq!(t.out(), vec![kb(modifier::LEFT_SHIFT, &[A])]);
        assert_eq!(t.up(A), Swallow);
        assert_eq!(t.up(SHIFT), Swallow);
        assert_eq!(t.out(), vec![kb(modifier::LEFT_SHIFT, &[]), kb(0, &[])]);
    }

    #[test]
    fn released_autorepeat_passes() {
        let t = T::new();
        t.down(A);
        assert_eq!(t.ev(RawEvent::Key { code: k(A), down: true, repeat: true }), Pass);
    }

    #[test]
    fn rollover() {
        let t = T::new();
        t.engage();
        for u in 0x04..0x0B {
            t.down(u);
        }
        let outs = t.out();
        assert_eq!(outs.len(), 7);
        assert_eq!(outs[5], kb(0, &[4, 5, 6, 7, 8, 9]));
        assert_eq!(outs[6], Output::Keyboard(KeyboardReport { modifiers: 0, keys: [usage::ERROR_ROLLOVER; 6] }));
        t.up(0x04);
        assert_eq!(t.out(), vec![kb(0, &[5, 6, 7, 8, 9, 10])]);
    }

    #[test]
    fn hotkey_while_grabbed_clears_forwarded_modifiers() {
        let t = T::new();
        t.engage();
        t.down(CTRL);
        t.down(SHIFT);
        assert_eq!(t.out(), vec![kb(modifier::LEFT_CTRL, &[]), kb(modifier::LEFT_CTRL | modifier::LEFT_SHIFT, &[])]);
        assert_eq!(t.down(F12), Swallow);
        assert_eq!(
            t.out(),
            vec![
                Output::Keyboard(KeyboardReport::EMPTY),
                Output::Command(Command::Cancel),
                Output::CommandLayer(true)
            ]
        );
        assert_eq!(t.r.mode(), Mode::Command);
        // Releasing the chord sends nothing (target already clear).
        t.hotkey_up();
        assert!(t.out().is_empty());
    }

    fn enter_command(t: &T) {
        t.hotkey();
        t.out();
        assert_eq!(t.r.mode(), Mode::Command);
    }

    #[test]
    fn command_del_sends_ctrl_alt_del() {
        let t = T::new();
        t.engage();
        enter_command(&t);
        assert_eq!(t.down(usage::DELETE), Swallow);
        assert_eq!(
            t.out(),
            vec![
                Output::Command(Command::SendChord(vec![
                    HidKey::Keyboard(CTRL),
                    HidKey::Keyboard(usage::LEFT_ALT),
                    HidKey::Keyboard(usage::DELETE)
                ])),
                Output::CommandLayer(false)
            ]
        );
        assert_eq!(t.r.mode(), Mode::Grabbed);
        assert_eq!(t.up(usage::DELETE), Swallow);
        t.hotkey_up();
        assert!(t.out().is_empty());
        // Back to normal forwarding.
        t.down(B);
        assert_eq!(t.out(), vec![kb(0, &[B])]);
    }

    #[test]
    fn command_l_sends_gui_l() {
        let t = T::new();
        t.engage();
        enter_command(&t);
        t.down(0x0F);
        assert_eq!(
            t.out()[0],
            Output::Command(Command::SendChord(vec![HidKey::Keyboard(usage::LEFT_GUI), HidKey::Keyboard(0x0F)]))
        );
    }

    #[test]
    fn command_digits_run_macros() {
        let t = T::new();
        t.engage();
        for (u, n) in [(0x1E, 1), (0x26, 9), (0x5D, 5)] {
            enter_command(&t);
            t.down(u);
            t.up(u);
            assert_eq!(t.out()[0], Output::Command(Command::RunMacro(n)));
            t.hotkey_up();
        }
        assert_eq!(t.r.mode(), Mode::Grabbed);
    }

    #[test]
    fn command_esc_releases() {
        let t = T::new();
        t.engage();
        t.down(A);
        t.out();
        enter_command(&t);
        assert_eq!(t.down(usage::ESCAPE), Swallow);
        assert_eq!(t.out(), vec![Output::ReleaseAll, Output::Released(ReleaseReason::Escape)]);
        assert!(!t.r.is_grabbed());
        // Every key-down was swallowed, so every key-up is swallowed too.
        assert_eq!(t.up(usage::ESCAPE), Swallow);
        assert_eq!(t.up(A), Swallow);
        assert_eq!(t.hotkey_up(), [Swallow; 3]);
        assert!(t.out().is_empty());
        // And now we're plain released again.
        assert_eq!(t.down(A), Pass);
        assert_eq!(t.up(A), Pass);
    }

    #[test]
    fn command_hotkey_again_releases() {
        let t = T::new();
        t.engage();
        enter_command(&t);
        t.up(F12);
        assert_eq!(t.down(F12), Swallow);
        assert_eq!(t.out(), vec![Output::ReleaseAll, Output::Released(ReleaseReason::Hotkey)]);
    }

    #[test]
    fn command_modifier_keeps_waiting_other_key_leaves() {
        let t = T::new();
        t.engage();
        enter_command(&t);
        t.down(usage::LEFT_ALT);
        assert_eq!(t.r.mode(), Mode::Command);
        t.down(B);
        assert_eq!(t.r.mode(), Mode::Grabbed);
        assert_eq!(t.out(), vec![Output::CommandLayer(false)]);
    }

    #[test]
    fn command_timeout_releases() {
        let mut t = T::new();
        t.engage();
        enter_command(&t);
        t.advance(1400);
        assert_eq!(t.r.mode(), Mode::Command);
        t.advance(200);
        assert_eq!(t.out(), vec![Output::ReleaseAll, Output::Released(ReleaseReason::CommandTimeout)]);
        assert_eq!(t.r.mode(), Mode::Released);
    }

    #[test]
    fn release_with_keys_held_leaves_nothing_stuck() {
        let t = T::new();
        t.engage();
        t.down(A);
        t.down(SHIFT);
        t.ev(RawEvent::MouseButton { button: button::LEFT, down: true });
        t.out();
        t.r.force_release();
        assert_eq!(t.out(), vec![Output::ReleaseAll, Output::Released(ReleaseReason::Forced)]);
        assert_eq!(t.r.mouse().buttons(), 0);
        assert!(t.r.mouse().take().is_none());
        // Local OS never saw the downs: swallow the ups, emit nothing.
        assert_eq!(t.up(A), Swallow);
        assert_eq!(t.up(SHIFT), Swallow);
        assert_eq!(t.ev(RawEvent::MouseButton { button: button::LEFT, down: false }), Swallow);
        assert!(t.out().is_empty());
        // Re-engage: remote starts clean.
        t.engage();
        t.down(B);
        assert_eq!(t.out(), vec![kb(0, &[B])]);
    }

    #[test]
    fn key_down_locally_before_engage_passes_its_up() {
        let t = T::new();
        assert_eq!(t.down(A), Pass);
        t.ev(RawEvent::MouseButton { button: button::RIGHT, down: true });
        t.hotkey();
        assert!(t.r.is_grabbed());
        t.out();
        // Repeats of the locally-held key are swallowed while grabbed...
        assert_eq!(t.ev(RawEvent::Key { code: k(A), down: true, repeat: true }), Swallow);
        // ...but its key-up goes to the local OS, and nothing to the target.
        assert_eq!(t.up(A), Pass);
        assert_eq!(t.ev(RawEvent::MouseButton { button: button::RIGHT, down: false }), Pass);
        assert!(t.out().is_empty());
        assert!(!t.r.mouse().is_pending());
    }

    #[test]
    fn unknown_up_while_grabbed_is_swallowed() {
        let t = T::new();
        t.engage();
        assert_eq!(t.up(B), Swallow);
        assert_eq!(t.ev(RawEvent::MouseButton { button: button::MIDDLE, down: false }), Swallow);
        assert!(t.out().is_empty());
    }

    #[test]
    fn altgr_fake_ctrl_is_ignored() {
        let t = T::new();
        // Fake LCtrl + Shift + F12 must not engage.
        t.os(OsKey::Win(0x21D), true);
        t.down(SHIFT);
        assert_eq!(t.down(F12), Pass);
        assert!(!t.r.is_grabbed());
        t.up(F12);
        t.up(SHIFT);
        t.os(OsKey::Win(0x21D), false);
        // Real chord via Windows scancodes.
        t.os(OsKey::Win(0x1D), true);
        t.os(OsKey::Win(0x2A), true);
        assert_eq!(t.os(OsKey::Win(0x58), true), Swallow);
        t.out();
        // While grabbed: AltGr sends RAlt only.
        assert_eq!(t.os(OsKey::Win(0x21D), true), Swallow);
        assert_eq!(t.os(OsKey::Win(0xE038), true), Swallow);
        assert_eq!(t.out(), vec![kb(modifier::RIGHT_ALT, &[])]);
    }

    #[test]
    fn mouse_coalesces_with_single_notification() {
        let t = T::new();
        t.engage();
        let m = t.r.mouse();
        for _ in 0..10 {
            assert_eq!(t.ev(RawEvent::MouseMove { dx: 3, dy: -2 }), Swallow);
        }
        assert_eq!(t.out(), vec![Output::MouseDirty]);
        let r = m.take().unwrap();
        assert_eq!((r.dx, r.dy), (30, -20));
        assert!(m.take().is_none());
        t.ev(RawEvent::MouseMove { dx: 1, dy: 0 });
        assert_eq!(t.out(), vec![Output::MouseDirty]);
    }

    #[test]
    fn button_tracking() {
        let t = T::new();
        t.engage();
        let m = t.r.mouse();
        t.ev(RawEvent::MouseButton { button: button::LEFT, down: true });
        t.ev(RawEvent::MouseButton { button: button::BACK, down: true });
        assert_eq!(m.take().unwrap().buttons, button::LEFT | button::BACK);
        t.ev(RawEvent::MouseButton { button: button::LEFT, down: false });
        assert_eq!(m.take().unwrap().buttons, button::BACK);
        assert!(m.take().is_none());
    }

    #[test]
    fn scroll_accumulates_to_detents_with_remainder() {
        let t = T::new();
        t.engage();
        let m = t.r.mouse();
        // Trackpad-ish: 50 + 50 = 100 → no detent yet.
        t.ev(RawEvent::Scroll { v120: 50, h120: -30 });
        t.ev(RawEvent::Scroll { v120: 50, h120: -30 });
        assert!(m.take().is_none());
        // +50 → 150 → 1 detent, remainder 30.
        t.ev(RawEvent::Scroll { v120: 50, h120: -100 });
        let r = m.take().unwrap();
        assert_eq!((r.wheel, r.pan), (1, -1));
        // 30 + 90 = 120 → exactly one more.
        t.ev(RawEvent::Scroll { v120: 90, h120: 0 });
        assert_eq!(m.take().unwrap().wheel, 1);
        // Big wheel jump: 3 notches at once.
        t.ev(RawEvent::Scroll { v120: -360, h120: 0 });
        assert_eq!(m.take().unwrap().wheel, -3);
        // Direction change keeps a signed remainder.
        t.ev(RawEvent::Scroll { v120: -60, h120: 0 });
        t.ev(RawEvent::Scroll { v120: 60, h120: 0 });
        assert!(m.take().is_none());
    }

    #[test]
    fn consumer_and_system_keys() {
        let t = T::new();
        t.engage();
        t.os(OsKey::Win(0xE030), true);
        t.os(OsKey::Win(0xE030), false);
        assert_eq!(t.out(), vec![Output::Consumer(0xE9), Output::Consumer(0)]);
        t.os(OsKey::Evdev(142), true);
        t.os(OsKey::Evdev(142), false);
        assert_eq!(t.out(), vec![Output::System(0x82), Output::System(0)]);
    }

    #[test]
    fn link_down_watchdog() {
        let mut t = T::new();
        t.engage();
        // Not armed until the app reports link state.
        t.advance(5000);
        assert!(t.r.is_grabbed());
        t.r.set_link_up_at(true, t.now);
        t.advance(1000);
        t.r.set_link_up_at(false, t.now);
        t.advance(1900);
        assert!(t.r.is_grabbed());
        t.r.set_link_up_at(true, t.now); // recovered
        t.advance(3000);
        assert!(t.r.is_grabbed());
        t.r.set_link_up_at(false, t.now);
        t.advance(2100);
        assert!(!t.r.is_grabbed());
        assert_eq!(t.out(), vec![Output::ReleaseAll, Output::Released(ReleaseReason::LinkDown)]);
    }

    #[test]
    fn link_down_before_engage_gets_grace_period() {
        let mut t = T::new();
        t.r.set_link_up_at(false, t.now);
        t.advance(10_000);
        t.engage();
        t.advance(1000);
        assert!(t.r.is_grabbed());
        t.advance(1100);
        assert!(!t.r.is_grabbed());
    }

    #[test]
    fn max_grab_duration() {
        let mut t = T::with(RouterConfig {
            defer_grab_until_idle: false,
            max_grab: Some(Duration::from_secs(10)),
            hotkey: HotkeyConfig::parse("Ctrl+Shift+F12").unwrap(),
            ..Default::default()
        });
        t.engage();
        t.advance(9_000);
        assert!(t.r.is_grabbed());
        // Enforced on the next input event even without tick().
        t.now += Duration::from_secs(2);
        assert_eq!(t.down(A), Pass);
        assert!(!t.r.is_grabbed());
        assert_eq!(t.out(), vec![Output::ReleaseAll, Output::Released(ReleaseReason::MaxDuration)]);
    }

    #[test]
    fn deferred_grab_waits_for_idle() {
        let t = T::with(RouterConfig { defer_grab_until_idle: true, hotkey: HotkeyConfig::parse("Ctrl+Shift+F12").unwrap(), ..Default::default() });
        t.hotkey();
        assert_eq!(t.r.mode(), Mode::PendingGrab);
        assert!(!t.r.wants_grab());
        assert!(t.out().is_empty());
        t.up(CTRL);
        t.up(F12);
        assert_eq!(t.r.mode(), Mode::PendingGrab);
        t.up(SHIFT);
        assert_eq!(t.r.mode(), Mode::Grabbed);
        assert!(t.r.wants_grab());
        assert_eq!(t.out(), vec![Output::Engaged]);
        t.down(A);
        assert_eq!(t.out(), vec![kb(0, &[A])]);
    }

    #[test]
    fn deferred_grab_hotkey_again_cancels() {
        let t = T::with(RouterConfig { defer_grab_until_idle: true, hotkey: HotkeyConfig::parse("Ctrl+Shift+F12").unwrap(), ..Default::default() });
        t.hotkey();
        t.up(F12);
        t.down(F12);
        assert_eq!(t.r.mode(), Mode::Released);
        assert_eq!(t.out(), vec![Output::Released(ReleaseReason::PendingCancelled)]);
    }

    fn deferred() -> T {
        T::with(RouterConfig { defer_grab_until_idle: true, hotkey: HotkeyConfig::parse("Ctrl+Shift+F12").unwrap(), ..Default::default() })
    }

    #[test]
    fn pending_grab_keeps_input_local() {
        let t = deferred();
        t.hotkey();
        t.up(F12);
        t.up(CTRL);
        assert_eq!(t.r.mode(), Mode::PendingGrab, "Shift is still down");
        // Not captured yet: the local OS gets everything, the target nothing.
        assert_eq!(t.down(A), Pass);
        assert_eq!(t.up(A), Pass);
        assert_eq!(t.ev(RawEvent::MouseButton { button: button::LEFT, down: true }), Pass);
        assert_eq!(t.ev(RawEvent::MouseButton { button: button::LEFT, down: false }), Pass);
        assert_eq!(t.ev(RawEvent::MouseMove { dx: 5, dy: 5 }), Pass);
        assert_eq!(t.ev(RawEvent::Scroll { v120: 120, h120: 0 }), Pass);
        assert!(t.out().is_empty());
        assert!(!t.r.is_grabbed());
        assert!(!t.r.wants_grab());
        assert!(!t.r.mouse().is_pending());
    }

    #[test]
    fn pending_grab_times_out() {
        let mut t = deferred();
        t.down(A); // held, and its release never arrives
        t.hotkey();
        t.hotkey_up();
        assert_eq!(t.r.mode(), Mode::PendingGrab);
        t.advance(4900);
        assert_eq!(t.r.mode(), Mode::PendingGrab);
        assert!(t.out().is_empty());
        t.advance(100);
        assert_eq!(t.r.mode(), Mode::Released);
        // Nothing was sent to the target, so there is nothing to release there.
        assert_eq!(t.out(), vec![Output::Released(ReleaseReason::PendingTimeout)]);
        assert!(!t.r.wants_grab());
        // The key is still held as far as the router knows: asking again
        // waits again, with a fresh time limit.
        t.hotkey();
        t.hotkey_up();
        assert_eq!(t.r.mode(), Mode::PendingGrab);
        t.advance(4900);
        assert_eq!(t.r.mode(), Mode::PendingGrab);
        // Its release (or the backend releasing it for a device that went
        // away) starts the grab.
        assert_eq!(t.up(A), Pass);
        assert_eq!(t.r.mode(), Mode::Grabbed);
        assert_eq!(t.out(), vec![Output::Engaged]);
        // The limit is for waiting only: the grab itself has none.
        t.advance(60_000);
        assert_eq!(t.r.mode(), Mode::Grabbed);
    }

    #[test]
    fn pending_grab_timeout_fires_on_event_and_is_configurable() {
        let mut t = T::with(RouterConfig {
            defer_grab_until_idle: true,
            pending_grab_timeout: Duration::from_millis(500),
            hotkey: HotkeyConfig::parse("Ctrl+Shift+F12").unwrap(),
            ..Default::default()
        });
        t.hotkey();
        assert_eq!(t.r.mode(), Mode::PendingGrab);
        // No tick in between: the next event checks the limit first, so
        // letting go late does not start a grab the user has stopped expecting.
        t.at(600);
        assert_eq!(t.up(F12), Swallow);
        assert_eq!(t.r.mode(), Mode::Released);
        assert_eq!(t.up(SHIFT), Pass);
        assert_eq!(t.up(CTRL), Pass);
        assert_eq!(t.r.mode(), Mode::Released);
        assert_eq!(t.out(), vec![Output::Released(ReleaseReason::PendingTimeout)]);
    }

    /// What the Linux backend does for a device that disappears: it sends the
    /// releases the device no longer can.
    #[test]
    fn releases_for_a_vanished_device_unstick_the_router() {
        // While grabbed: the target lets go of the vanished keyboard's keys.
        let t = T::new();
        t.engage();
        t.down(A);
        t.down(B);
        assert_eq!(t.ev(RawEvent::MouseButton { button: button::LEFT, down: true }), Swallow);
        assert_eq!(t.out(), vec![kb(0, &[A]), kb(0, &[A, B]), Output::MouseDirty]);
        assert_eq!(t.up(A), Swallow);
        assert_eq!(t.up(B), Swallow);
        assert_eq!(t.ev(RawEvent::MouseButton { button: button::LEFT, down: false }), Swallow);
        assert_eq!(t.out(), vec![kb(0, &[B]), kb(0, &[])]);
        assert_eq!(t.r.mouse().buttons(), 0);
        assert!(t.r.is_grabbed(), "the other devices are still captured");

        // While released: its keys no longer hold up the next grab.
        let t = deferred();
        t.down(A);
        assert_eq!(t.ev(RawEvent::MouseButton { button: button::RIGHT, down: true }), Pass);
        t.up(A);
        t.ev(RawEvent::MouseButton { button: button::RIGHT, down: false });
        t.hotkey();
        t.hotkey_up();
        assert_eq!(t.r.mode(), Mode::Grabbed);
    }

    #[test]
    fn grab_failure_releases_everything() {
        let t = T::new();
        t.engage();
        t.down(A);
        t.out();
        t.r.on_grab_failed();
        assert_eq!(t.r.mode(), Mode::Released);
        assert!(!t.r.wants_grab());
        assert_eq!(t.out(), vec![Output::ReleaseAll, Output::Released(ReleaseReason::GrabFailed)]);
        // The key's release still belongs to the grab that swallowed its press.
        assert_eq!(t.up(A), Swallow);
        // Not grabbed: nothing to do.
        t.r.on_grab_failed();
        assert!(t.out().is_empty());
    }

    #[test]
    fn force_release_drops_a_pending_grab() {
        let t = deferred();
        t.hotkey();
        assert_eq!(t.r.mode(), Mode::PendingGrab);
        t.r.force_release();
        assert_eq!(t.r.mode(), Mode::Released);
        assert_eq!(t.out(), vec![Output::Released(ReleaseReason::Forced)]);
        // Letting go afterwards must not start the grab that was dropped.
        t.hotkey_up();
        assert_eq!(t.r.mode(), Mode::Released);
        assert!(t.out().is_empty());
    }

    #[test]
    fn capture_lost_releases() {
        let t = T::new();
        t.engage();
        t.r.on_capture_lost();
        assert_eq!(t.out(), vec![Output::ReleaseAll, Output::Released(ReleaseReason::CaptureLost)]);
        // Idempotent.
        t.r.force_release();
        assert!(t.out().is_empty());
    }

    #[test]
    fn custom_hotkey() {
        let t = T::new();
        t.r.set_hotkey(HotkeyConfig::parse("RCtrl+Pause").unwrap());
        t.down(CTRL);
        assert_eq!(t.down(0x48), Pass);
        t.up(0x48);
        t.up(CTRL);
        t.down(RCTRL);
        assert_eq!(t.down(0x48), Swallow);
        assert!(t.r.is_grabbed());
    }

    #[test]
    fn mac_keycodes_end_to_end() {
        let t = T::new();
        t.os(OsKey::Mac(0x3B), true); // LCtrl
        t.os(OsKey::Mac(0x38), true); // LShift
        assert_eq!(t.os(OsKey::Mac(0x6F), true), Swallow); // F12
        t.out();
        t.os(OsKey::Mac(0x00), true); // A
        assert_eq!(t.out(), vec![kb(0, &[A])]);
    }

    #[test]
    fn command_backspace_is_del_alias() {
        let t = T::new();
        t.engage();
        enter_command(&t);
        t.down(0x2A);
        assert!(matches!(&t.out()[0], Output::Command(Command::SendChord(c)) if c.len() == 3));
    }

    const RALT: u8 = usage::RIGHT_ALT;

    #[test]
    fn double_tap_engages_and_swallows_second_tap() {
        let mut t = T::tap();
        assert_eq!(t.press(RALT, 60), (Pass, Pass)); // first tap reaches the OS
        assert!(!t.r.is_grabbed());
        t.at(100);
        assert_eq!(t.down(RALT), Swallow);
        assert!(!t.r.is_grabbed(), "engages on the second release");
        t.at(60);
        assert_eq!(t.up(RALT), Swallow);
        assert!(t.r.is_grabbed());
        assert_eq!(t.out(), vec![Output::Engaged]);
        t.down(A);
        assert_eq!(t.out(), vec![kb(0, &[A])]);
    }

    #[test]
    fn double_tap_window_expires() {
        let mut t = T::tap();
        t.press(RALT, 50);
        t.at(300); // second press starts 350 ms after the first
        assert_eq!(t.press(RALT, 50), (Pass, Pass));
        assert!(!t.r.is_grabbed());
        // ...but that press can start a new double tap.
        t.at(100);
        t.press(RALT, 50);
        assert!(t.r.is_grabbed());
    }

    #[test]
    fn altgr_held_while_typing_never_triggers() {
        let mut t = T::tap();
        // Hold AltGr, type a character, release; twice in a row.
        for _ in 0..2 {
            assert_eq!(t.down(RALT), Pass);
            t.at(40);
            assert_eq!(t.press(0x14, 30), (Pass, Pass)); // AltGr+q = @
            t.at(40);
            assert_eq!(t.up(RALT), Pass);
            t.at(50);
        }
        assert!(!t.r.is_grabbed());
        // Long presses don't count as taps either.
        t.press(RALT, 400);
        t.at(50);
        t.press(RALT, 400);
        assert!(!t.r.is_grabbed());
        // Quick tap, then a second press with a key typed during it.
        t.at(1000);
        t.press(RALT, 50);
        t.at(50);
        assert_eq!(t.down(RALT), Swallow); // tentatively the second tap
        assert_eq!(t.press(0x14, 30), (Pass, Pass)); // breaks it
        assert_eq!(t.up(RALT), Swallow); // its down was swallowed
        assert!(!t.r.is_grabbed());
        assert!(t.out().is_empty());
    }

    #[test]
    fn other_key_between_taps_breaks_double_tap() {
        let mut t = T::tap();
        t.press(RALT, 50);
        t.press(A, 20);
        t.press(RALT, 50);
        assert!(!t.r.is_grabbed());
        // A mouse button also breaks it.
        t.at(500);
        t.press(RALT, 50);
        t.ev(RawEvent::MouseButton { button: button::LEFT, down: true });
        t.ev(RawEvent::MouseButton { button: button::LEFT, down: false });
        t.press(RALT, 50);
        assert!(!t.r.is_grabbed());
        // Releasing a key held from before doesn't.
        t.at(500);
        t.down(usage::LEFT_SHIFT);
        t.press(RALT, 50);
        t.up(usage::LEFT_SHIFT);
        t.press(RALT, 50);
        assert!(t.r.is_grabbed());
    }

    #[test]
    fn windows_altgr_fake_ctrl_doesnt_break_double_tap() {
        let mut t = T::tap();
        for _ in 0..2 {
            t.os(OsKey::Win(0x21D), true);
            t.os(OsKey::Win(0xE038), true);
            t.at(40);
            t.os(OsKey::Win(0x21D), false);
            t.os(OsKey::Win(0xE038), false);
            t.at(60);
        }
        assert!(t.r.is_grabbed());
    }

    #[test]
    fn double_tap_while_grabbed_enters_command_layer() {
        let mut t = T::tap();
        t.press(RALT, 50);
        t.press(RALT, 50);
        assert!(t.r.is_grabbed());
        t.out();
        t.at(500);
        // Taps are forwarded to the target as normal.
        t.press(RALT, 50);
        assert_eq!(t.out(), vec![kb(modifier::RIGHT_ALT, &[]), kb(0, &[])]);
        t.at(50);
        assert_eq!(t.down(RALT), Swallow);
        assert_eq!(t.out(), vec![kb(modifier::RIGHT_ALT, &[])]);
        t.at(50);
        t.up(RALT);
        assert_eq!(
            t.out(),
            vec![
                kb(0, &[]),
                Output::Keyboard(KeyboardReport::EMPTY),
                Output::Command(Command::Cancel),
                Output::CommandLayer(true)
            ]
        );
        assert_eq!(t.r.mode(), Mode::Command);
        t.at(200);
        t.press(usage::DELETE, 30);
        assert!(matches!(&t.out()[0], Output::Command(Command::SendChord(_))));
        assert_eq!(t.r.mode(), Mode::Grabbed);
    }

    fn tap_into_command(t: &mut T) {
        t.press(RALT, 50);
        t.press(RALT, 50);
        t.at(500);
        t.press(RALT, 50);
        t.press(RALT, 50);
        assert_eq!(t.r.mode(), Mode::Command);
        t.out();
    }

    #[test]
    fn double_tap_in_command_layer_releases() {
        let mut t = T::tap();
        tap_into_command(&mut t);
        t.at(100);
        t.press(RALT, 50);
        assert_eq!(t.r.mode(), Mode::Command, "first tap just waits");
        t.at(50);
        t.press(RALT, 50);
        assert_eq!(t.out(), vec![Output::ReleaseAll, Output::Released(ReleaseReason::Hotkey)]);
        // Prefix + Esc also releases.
        let mut t = T::tap();
        tap_into_command(&mut t);
        t.press(usage::ESCAPE, 30);
        assert!(!t.r.is_grabbed());
    }

    #[test]
    fn double_tap_command_timeout() {
        let mut t = T::tap();
        tap_into_command(&mut t);
        t.advance(1600);
        assert_eq!(t.r.mode(), Mode::Released);
    }

    #[test]
    fn double_tap_mac_right_option() {
        let mut t = T::tap();
        for _ in 0..2 {
            t.os(OsKey::Mac(0x3D), true);
            t.at(50);
            t.os(OsKey::Mac(0x3D), false);
            t.at(50);
        }
        assert!(t.r.is_grabbed());
    }

    #[test]
    fn double_tap_deferred_grab_engages_when_idle() {
        let mut t = T::with(RouterConfig { defer_grab_until_idle: true, ..Default::default() });
        t.press(RALT, 50);
        t.press(RALT, 50);
        assert_eq!(t.r.mode(), Mode::Grabbed);
        assert_eq!(t.out(), vec![Output::Engaged]);
    }

    // ---------------------------------------------- both Shifts: release ---

    const RSHIFT: u8 = usage::RIGHT_SHIFT;
    const BOTH: u8 = modifier::LEFT_SHIFT | modifier::RIGHT_SHIFT;

    impl T {
        /// Double-tap Right Alt to grab; clears outputs.
        fn engage_tap(&mut self) {
            self.press(RALT, 50);
            self.press(RALT, 50);
            assert!(self.r.is_grabbed());
            self.out();
        }
    }

    #[test]
    fn both_shifts_held_release() {
        let mut t = T::tap();
        t.engage_tap();
        assert_eq!(t.down(SHIFT), Swallow);
        t.advance(100);
        assert_eq!(t.down(RSHIFT), Swallow);
        // Shift presses are forwarded normally.
        assert_eq!(t.out(), vec![kb(modifier::LEFT_SHIFT, &[]), kb(BOTH, &[])]);
        t.advance(2900);
        assert!(t.r.is_grabbed(), "not yet at 2.9 s");
        t.advance(99);
        assert!(t.r.is_grabbed(), "not yet at 2.999 s");
        assert!(t.out().is_empty());
        t.advance(1);
        assert!(!t.r.is_grabbed());
        assert_eq!(t.out(), vec![Output::ReleaseAll, Output::Released(ReleaseReason::BothShifts)]);
        // The Shift key-ups were never seen locally as downs: swallowed.
        assert_eq!(t.up(SHIFT), Swallow);
        assert_eq!(t.up(RSHIFT), Swallow);
        assert!(t.out().is_empty());
        assert_eq!(t.down(A), Pass);
    }

    /// The codes as Windows' keyboard hook delivers them: Right Shift is
    /// flagged extended (see [`crate::keymap::win_ll_code`]).
    #[test]
    fn both_shifts_with_the_windows_hooks_shift_codes() {
        use crate::keymap::win_ll_code;
        let lshift = OsKey::Win(win_ll_code(0x2A, false));
        let rshift = OsKey::Win(win_ll_code(0x36, true));
        let mut t = T::tap();
        t.engage_tap();
        assert_eq!(t.os(lshift, true), Swallow);
        assert_eq!(t.os(rshift, true), Swallow);
        assert_eq!(t.out(), vec![kb(modifier::LEFT_SHIFT, &[]), kb(BOTH, &[])], "both reach the target");
        t.advance(3000);
        assert!(!t.r.is_grabbed());
        assert_eq!(t.out(), vec![Output::ReleaseAll, Output::Released(ReleaseReason::BothShifts)]);
    }

    #[test]
    fn not_with_one_shift() {
        let mut t = T::tap();
        t.engage_tap();
        t.down(SHIFT);
        t.advance(10_000);
        assert!(t.r.is_grabbed());
        t.up(SHIFT);
        t.down(RSHIFT);
        t.advance(10_000);
        assert!(t.r.is_grabbed());
    }

    #[test]
    fn both_shifts_cancelled_when_either_is_released() {
        for which in [SHIFT, RSHIFT] {
            let mut t = T::tap();
            t.engage_tap();
            t.down(SHIFT);
            t.down(RSHIFT);
            t.advance(2000);
            t.up(which);
            t.advance(2000);
            assert!(t.r.is_grabbed(), "released {which:#x} at 2 s");
            // Pressing it again restarts the full 3 s.
            t.down(which);
            t.advance(2900);
            assert!(t.r.is_grabbed());
            t.advance(100);
            assert!(!t.r.is_grabbed());
        }
    }

    #[test]
    fn both_shifts_fire_on_event_not_only_tick() {
        let mut t = T::tap();
        t.engage_tap();
        t.down(SHIFT);
        t.down(RSHIFT);
        t.at(3000);
        t.ev(RawEvent::MouseMove { dx: 1, dy: 0 });
        assert_eq!(t.r.mode(), Mode::Released);
    }

    #[test]
    fn both_shifts_work_in_command_layer() {
        let mut t = T::with(RouterConfig {
            defer_grab_until_idle: false,
            command_timeout: Duration::from_secs(60),
            both_shifts_release: Some(Duration::from_secs(3)),
            ..Default::default()
        });
        tap_into_command(&mut t);
        t.out();
        assert_eq!(t.r.mode(), Mode::Command);
        t.down(SHIFT);
        t.down(RSHIFT);
        assert_eq!(t.r.mode(), Mode::Command, "shifts are modifiers: still waiting");
        t.advance(2900);
        assert_eq!(t.r.mode(), Mode::Command);
        t.advance(100);
        assert_eq!(t.r.mode(), Mode::Released);
        assert_eq!(t.out(), vec![Output::ReleaseAll, Output::Released(ReleaseReason::BothShifts)]);
    }

    #[test]
    fn both_shifts_need_a_grab_and_can_be_off() {
        let mut t = T::tap();
        t.down(SHIFT);
        t.down(RSHIFT);
        t.advance(5000);
        assert!(t.out().is_empty(), "nothing happens while released");
        t.up(SHIFT);
        t.up(RSHIFT);
        // The default: half a second.
        assert_eq!(RouterConfig::default().both_shifts_release, Some(Duration::from_millis(500)));
        let mut t = T::with(RouterConfig { defer_grab_until_idle: false, ..Default::default() });
        t.engage_tap();
        t.down(SHIFT);
        t.down(RSHIFT);
        t.advance(499);
        assert!(t.r.is_grabbed(), "two Shift presses that overlap while typing don't end control");
        t.advance(1);
        assert!(!t.r.is_grabbed());
        // Off: both Shift keys are only keys.
        let mut t = T::with(RouterConfig { defer_grab_until_idle: false, both_shifts_release: None, ..Default::default() });
        t.engage_tap();
        t.down(SHIFT);
        t.down(RSHIFT);
        t.advance(60_000);
        assert!(t.r.is_grabbed());
        // Switched on while they are held: counted from the next press.
        t.r.set_both_shifts_release(Some(Duration::from_millis(500)));
        t.advance(1000);
        assert!(t.r.is_grabbed());
        t.up(RSHIFT);
        t.down(RSHIFT);
        t.advance(500);
        assert!(!t.r.is_grabbed());
    }

    // ------------------------------------------------------ engage allowed ---

    #[test]
    fn engage_refused_passes_hotkey_through() {
        let mut t = T::tap();
        assert!(t.r.engage_allowed());
        t.r.set_engage_allowed(false);
        assert!(!t.r.engage_allowed());
        assert_eq!(t.press(RALT, 50), (Pass, Pass));
        assert_eq!(t.press(RALT, 50), (Pass, Pass), "second tap reaches the OS");
        assert_eq!(t.r.mode(), Mode::Released);
        assert!(!t.r.is_grabbed());
        assert!(t.out().is_empty());
        // Chord hotkey: the final key passes too.
        let t2 = T::new();
        t2.r.set_engage_allowed(false);
        assert_eq!(t2.hotkey(), [Pass, Pass, Pass]);
        assert_eq!(t2.hotkey_up(), [Pass, Pass, Pass]);
        assert!(!t2.r.is_grabbed());
        // Allowed again: works as before.
        t.r.set_engage_allowed(true);
        t.at(400);
        t.engage_tap();
        assert!(t.r.is_grabbed());
    }

    #[test]
    fn engage_refused_keeps_existing_grab_and_cancels_pending() {
        let mut t = T::tap();
        t.engage_tap();
        t.r.set_engage_allowed(false);
        assert!(t.r.is_grabbed(), "refusing new grabs does not end this one");
        t.r.force_release();
        assert_eq!(t.out(), vec![Output::ReleaseAll, Output::Released(ReleaseReason::Forced)]);
        // Pending grab (keys still held) is cancelled.
        let t = T::with(RouterConfig { defer_grab_until_idle: true, hotkey: HotkeyConfig::parse("Ctrl+Shift+F12").unwrap(), ..Default::default() });
        t.hotkey();
        assert_eq!(t.r.mode(), Mode::PendingGrab);
        t.r.set_engage_allowed(false);
        assert_eq!(t.r.mode(), Mode::Released);
        assert_eq!(t.out(), vec![Output::Released(ReleaseReason::PendingCancelled)]);
    }
}
