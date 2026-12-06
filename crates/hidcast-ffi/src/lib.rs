//! UniFFI bindings of `hidcast-core` for the iOS app (Swift), and later
//! Android (Kotlin, same crate).
//!
//! Thin by design: the types here mirror the core's so the generated Swift
//! is idiomatic, and every method forwards to [`hidcast_core::Driver`] or
//! [`hidcast_core::pairing`]. Behaviour and tests live in the core.
//!
//! Threading: [`HidcastDriver`] is `Send + Sync` (a mutex inside). Call it
//! from one serial queue anyway (the one that owns CoreBluetooth), so
//! events and frames stay in order.

use std::sync::{Arc, Mutex, MutexGuard};

use hidcast_core::driver::{self, Driver, DriverConfig};
use hidcast_core::pairing;
use hidcast_core::{target, typing};
use hidcast_core::trackpad::{self, Trackpad, TrackpadConfig};

uniffi::setup_scaffolding!();

// ------------------------------------------------------------------ types ---

/// A key on one of the receiver's HID interfaces.
#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// Keyboard/Keypad page (0x07) usage, modifiers included (0xE0–0xE7).
    /// iPadOS `GCKeyCode` values are exactly these usages.
    Keyboard { usage: u8 },
    /// Consumer page (0x0C) usage (media keys).
    Consumer { usage: u16 },
    /// System Control usage (0x81 power, 0x82 sleep, 0x83 wake).
    System { usage: u8 },
}

impl From<hidcast_core::HidKey> for Key {
    fn from(k: hidcast_core::HidKey) -> Self {
        use hidcast_core::HidKey as H;
        match k {
            H::Keyboard(usage) => Self::Keyboard { usage },
            H::Consumer(usage) => Self::Consumer { usage },
            H::System(usage) => Self::System { usage },
        }
    }
}

impl From<Key> for hidcast_core::HidKey {
    fn from(k: Key) -> Self {
        match k {
            Key::Keyboard { usage } => Self::Keyboard(usage),
            Key::Consumer { usage } => Self::Consumer(usage),
            Key::System { usage } => Self::System(usage),
        }
    }
}

/// The target computer's keyboard layout, for typing text.
#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyboardLayout {
    EnUs,
    EnGb,
    EnGbMac,
}

impl From<KeyboardLayout> for hidcast_core::Layout {
    fn from(l: KeyboardLayout) -> Self {
        match l {
            KeyboardLayout::EnUs => Self::EnUs,
            KeyboardLayout::EnGb => Self::EnGb,
            KeyboardLayout::EnGbMac => Self::EnGbMac,
        }
    }
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetOs {
    Unknown,
    Windows,
    MacOs,
    Linux,
    Ios,
    /// BIOS / UEFI setup.
    Bios,
}

impl From<hidcast_core::TargetOs> for TargetOs {
    fn from(o: hidcast_core::TargetOs) -> Self {
        use hidcast_core::TargetOs as T;
        match o {
            T::Unknown => Self::Unknown,
            T::Windows => Self::Windows,
            T::MacOs => Self::MacOs,
            T::Linux => Self::Linux,
            T::Ios => Self::Ios,
            T::Bios => Self::Bios,
        }
    }
}

impl From<TargetOs> for hidcast_core::TargetOs {
    fn from(o: TargetOs) -> Self {
        match o {
            TargetOs::Unknown => Self::Unknown,
            TargetOs::Windows => Self::Windows,
            TargetOs::MacOs => Self::MacOs,
            TargetOs::Linux => Self::Linux,
            TargetOs::Ios => Self::Ios,
            TargetOs::Bios => Self::Bios,
        }
    }
}

#[derive(uniffi::Record, Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceStatus {
    /// The target computer has configured the receiver's USB device.
    pub usb_configured: bool,
    /// The target put the keyboard in boot protocol (e.g. BIOS setup).
    pub boot_protocol: bool,
    /// USB suspended (the target is asleep).
    pub usb_suspended: bool,
}

#[derive(uniffi::Enum, Clone, Debug, PartialEq, Eq)]
pub enum EndReason {
    ConnectFailed { message: String },
    HandshakeTimeout,
    HandshakeFailed { message: String },
    /// Another key, or a receiver that was set up again.
    RejectedUnknownDevice,
    RejectedNotProvisioned,
    RejectedVersion { version: u8 },
    RejectedRateLimited,
    ReceiverRestarted,
    LinkLost,
    Closed,
}

impl From<&driver::EndReason> for EndReason {
    fn from(r: &driver::EndReason) -> Self {
        use hidcast_core::RejectReason as R;
        use driver::EndReason as E;
        match r {
            E::ConnectFailed(m) => Self::ConnectFailed { message: m.clone() },
            E::HandshakeTimeout => Self::HandshakeTimeout,
            E::HandshakeFailed(m) => Self::HandshakeFailed { message: m.clone() },
            E::Rejected(R::UnknownDevice) => Self::RejectedUnknownDevice,
            E::Rejected(R::NotProvisioned) => Self::RejectedNotProvisioned,
            E::Rejected(R::Version(v)) => Self::RejectedVersion { version: *v },
            E::Rejected(R::RateLimited) => Self::RejectedRateLimited,
            E::ReceiverRestarted => Self::ReceiverRestarted,
            E::LinkLost => Self::LinkLost,
            E::Closed => Self::Closed,
        }
    }
}

#[derive(uniffi::Enum, Clone, Debug, PartialEq, Eq)]
pub enum JobOutcome {
    Done,
    Cancelled,
    Failed { message: String },
}

/// What the driver wants the app to know or do. See `hidcast_core::Event`.
#[derive(uniffi::Enum, Clone, Debug, PartialEq, Eq)]
pub enum DriverEvent {
    Active,
    /// Cancel the Bluetooth connection, then call `on_disconnected`. After
    /// `shutdown` there may be none yet: then stop scanning and cancel the
    /// pending connect and the reconnect timer.
    CloseConnection,
    /// `reconnect_in_ms`: connect again after this long, or stop when nil.
    /// `rescan`: forget any cached peripheral and scan again. `message` is
    /// the reason in plain words, for the status banner.
    Disconnected { reason: EndReason, message: String, reconnect_in_ms: Option<u64>, rescan: bool },
    /// Keyboard LEDs: bit 0 Num Lock, bit 1 Caps Lock, bit 2 Scroll Lock.
    Leds { bits: u8 },
    Status { status: DeviceStatus },
    LinkQuality { rssi: i8 },
    TargetOs { os: TargetOs },
    /// The receiver can wake the target from sleep (`wake`), or no longer
    /// can. Never sent by firmware before 0.2.9.
    CanWake { on: bool },
    JobProgress { job: u64, done: u32, total: u32 },
    JobDone { job: u64, outcome: JobOutcome },
}

impl From<driver::Event> for DriverEvent {
    fn from(e: driver::Event) -> Self {
        use driver::Event as E;
        match e {
            E::Active => Self::Active,
            E::CloseConnection => Self::CloseConnection,
            E::Disconnected { reason, reconnect_in_ms, rescan } => Self::Disconnected {
                message: reason.to_string(),
                reason: (&reason).into(),
                reconnect_in_ms,
                rescan,
            },
            E::Leds(bits) => Self::Leds { bits },
            E::Status(s) => Self::Status {
                status: DeviceStatus {
                    usb_configured: s.usb_configured,
                    boot_protocol: s.boot_protocol,
                    usb_suspended: s.usb_suspended,
                },
            },
            E::LinkQuality(rssi) => Self::LinkQuality { rssi },
            E::TargetOs(os) => Self::TargetOs { os: os.into() },
            E::CanWake(on) => Self::CanWake { on },
            E::JobProgress { job, done, total } => Self::JobProgress { job, done, total },
            E::JobDone { job, outcome } => Self::JobDone {
                job,
                outcome: match outcome {
                    driver::JobOutcome::Done => JobOutcome::Done,
                    driver::JobOutcome::Cancelled => JobOutcome::Cancelled,
                    driver::JobOutcome::Failed(message) => JobOutcome::Failed { message },
                },
            },
        }
    }
}

#[derive(uniffi::Error, Debug, Clone, PartialEq, Eq)]
pub enum HidcastError {
    /// A key must be exactly 32 bytes.
    InvalidKey,
    /// Text the target's layout can't type, or an unknown layout.
    Layout { message: String },
    /// A macro that doesn't parse or validate, or isn't in the set.
    Macro { message: String },
    NotActive,
    NotAnInvite,
    UnsupportedInvite { version: u8 },
    /// The code isn't 8 letters and digits.
    BadCode,
    /// The code doesn't open this invite (mistyped, or the wrong QR).
    WrongCode,
    DamagedInvite,
    Internal { message: String },
}

impl std::fmt::Display for HidcastError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidKey => f.write_str("a receiver key must be 32 bytes"),
            Self::Layout { message } | Self::Macro { message } | Self::Internal { message } => f.write_str(message),
            Self::NotActive => f.write_str("not connected to the receiver"),
            Self::NotAnInvite => pairing::PairingError::NotAnInvite.fmt(f),
            Self::UnsupportedInvite { version } => pairing::PairingError::UnsupportedVersion(*version).fmt(f),
            Self::BadCode => pairing::PairingError::BadCode.fmt(f),
            Self::WrongCode => pairing::PairingError::WrongCode.fmt(f),
            Self::DamagedInvite => pairing::PairingError::Malformed.fmt(f),
        }
    }
}

impl From<driver::DriverError> for HidcastError {
    fn from(e: driver::DriverError) -> Self {
        match e {
            driver::DriverError::Layout(e) => Self::Layout { message: e.to_string() },
            driver::DriverError::Macro(e) => Self::Macro { message: e.to_string() },
            driver::DriverError::NotActive => Self::NotActive,
        }
    }
}

impl From<pairing::PairingError> for HidcastError {
    fn from(e: pairing::PairingError) -> Self {
        use pairing::PairingError as P;
        match e {
            P::NotAnInvite => Self::NotAnInvite,
            P::UnsupportedVersion(version) => Self::UnsupportedInvite { version },
            P::BadCode => Self::BadCode,
            P::WrongCode => Self::WrongCode,
            P::Malformed => Self::DamagedInvite,
            P::Rng(m) | P::Kdf(m) => Self::Internal { message: m },
        }
    }
}

fn psk(bytes: &[u8]) -> Result<hidcast_core::Psk, HidcastError> {
    bytes.try_into().map_err(|_| HidcastError::InvalidKey)
}

// ----------------------------------------------------------------- driver ---

/// One per receiver, kept across reconnects. Time arguments are a
/// monotonic millisecond clock (e.g. `DispatchTime.now().uptimeNanoseconds / 1_000_000`).
#[derive(uniffi::Object)]
pub struct HidcastDriver {
    inner: Mutex<Driver>,
}

impl HidcastDriver {
    fn d(&self) -> MutexGuard<'_, Driver> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[uniffi::export]
impl HidcastDriver {
    #[uniffi::constructor]
    pub fn new(dev_id: u64, psk: Vec<u8>) -> Result<Arc<Self>, HidcastError> {
        let cfg = DriverConfig::new(dev_id, self::psk(&psk)?);
        Ok(Arc::new(Self { inner: Mutex::new(Driver::new(cfg)) }))
    }

    /// The user wants a session again after `shutdown`. Call it, then
    /// connect as for the first time (unless `is_active` is still true).
    /// Not needed for a new driver. Until it is called, a shut-down driver
    /// answers `on_connected` with `CloseConnection`.
    pub fn start(&self) {
        self.d().start()
    }

    // Platform events.
    pub fn on_connected(&self, now_ms: u64) {
        self.d().on_connected(now_ms)
    }
    /// Also for a connect that ran into the app's own time limit:
    /// CoreBluetooth never gives up on one by itself. Cancel it first.
    pub fn on_connect_failed(&self, now_ms: u64, message: String) {
        self.d().on_connect_failed(now_ms, &message)
    }
    pub fn on_disconnected(&self, now_ms: u64) {
        self.d().on_disconnected(now_ms)
    }
    pub fn on_notify(&self, frame: Vec<u8>, now_ms: u64) {
        self.d().on_notify(&frame, now_ms)
    }
    pub fn tick(&self, now_ms: u64) {
        self.d().tick(now_ms)
    }
    /// Write it to TX (without response); call again while the peripheral
    /// can take more.
    pub fn next_frame(&self, now_ms: u64) -> Option<Vec<u8>> {
        self.d().next_frame(now_ms)
    }
    /// Drain all frames due now in one call (fewer FFI crossings).
    pub fn frames_due(&self, now_ms: u64, max: u32) -> Vec<Vec<u8>> {
        let mut d = self.d();
        std::iter::from_fn(|| d.next_frame(now_ms)).take(max as usize).collect()
    }
    pub fn poll_event(&self) -> Option<DriverEvent> {
        self.d().poll_event().map(Into::into)
    }
    /// Drain every pending event.
    pub fn events(&self) -> Vec<DriverEvent> {
        let mut d = self.d();
        std::iter::from_fn(|| d.poll_event()).map(Into::into).collect()
    }
    pub fn is_active(&self) -> bool {
        self.d().is_active()
    }
    pub fn is_busy(&self) -> bool {
        self.d().is_busy()
    }

    // Input.
    pub fn key_down(&self, key: Key) {
        self.d().key_down(key.into())
    }
    pub fn key_up(&self, key: Key) {
        self.d().key_up(key.into())
    }
    pub fn mouse_move(&self, dx: i32, dy: i32) {
        self.d().mouse_move(dx, dy)
    }
    /// `mask`: 1 left, 2 right, 4 middle, 8 back, 16 forward.
    pub fn mouse_button(&self, mask: u8, down: bool) {
        self.d().mouse_button(mask, down)
    }
    pub fn scroll(&self, wheel: i32, pan: i32) {
        self.d().scroll(wheel, pan)
    }
    pub fn release_all(&self) {
        self.d().release_all()
    }
    pub fn identify(&self) {
        self.d().identify()
    }
    /// The user is controlling the target from this device (the control
    /// screen is up), or stopped: the receiver's light shows it. Kept
    /// across reconnects.
    pub fn set_controlling(&self, on: bool) {
        self.d().set_controlling(on)
    }
    /// Wake the target if it is asleep; nothing is typed. Does nothing
    /// unless the receiver said it can (`CanWake`). The target is awake
    /// once a `Status` says so.
    pub fn wake(&self) {
        self.d().wake()
    }
    /// Release everything, then close; no reconnect, and no new session
    /// until `start`. With nothing connected, `CloseConnection` means: stop
    /// scanning, cancel a pending connect and the reconnect timer.
    pub fn shutdown(&self) {
        self.d().shutdown()
    }

    // Jobs.
    pub fn send_chord(&self, keys: Vec<Key>) -> Result<u64, HidcastError> {
        let keys: Vec<_> = keys.into_iter().map(Into::into).collect();
        Ok(self.d().send_chord(&keys)?)
    }
    pub fn type_text(&self, text: String, layout: KeyboardLayout, key_delay_ms: Option<u64>) -> Result<u64, HidcastError> {
        Ok(self.d().type_text(&text, layout.into(), key_delay_ms)?)
    }
    /// Run the macro named `name` from a macros TOML file.
    pub fn run_macro(
        &self,
        macros_toml: String,
        name: String,
        layout: KeyboardLayout,
        step_gap_ms: u64,
    ) -> Result<u64, HidcastError> {
        let set = hidcast_macros::MacroSet::from_toml(&macros_toml, "macros")
            .map_err(|e| HidcastError::Macro { message: e.to_string() })?;
        let m = set.find(&name, None).map_err(|e| HidcastError::Macro { message: e.to_string() })?;
        Ok(self.d().run_macro(m, layout.into(), step_gap_ms)?)
    }
    pub fn cancel(&self, job: u64) {
        self.d().cancel(job)
    }
    pub fn cancel_all(&self) {
        self.d().cancel_all()
    }
}

// ----------------------------------------------------- target and remote ---

/// The OS to act on: the user's override, else what the receiver detected,
/// else Unknown.
#[uniffi::export]
pub fn effective_os(override_os: Option<TargetOs>, detected: Option<TargetOs>) -> TargetOs {
    target::effective_os(override_os.map(Into::into), detected.map(Into::into)).into()
}

/// "Windows", "macOS", "Linux", "iPadOS/iOS", "BIOS/UEFI", "Unknown".
#[uniffi::export]
pub fn os_name(os: TargetOs) -> String {
    target::os_name(os.into()).into()
}

/// A built-in soft key: a chord the phone can't type, such as Ctrl+Alt+Del.
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct SoftKey {
    /// Button text.
    pub label: String,
    /// Section, one of `soft_key_groups`.
    pub group: String,
    /// Send with `send_chord`.
    pub keys: Vec<Key>,
    /// The keys as the target's keyboard shows them ("Win+L", "⌃⌘Q"), or
    /// empty when the label says it already.
    pub hint: String,
    /// Shown without opening "More keys".
    pub primary: bool,
}

/// The soft keys for a target, in group order, primary keys first in each.
#[uniffi::export]
pub fn soft_keys(os: TargetOs) -> Vec<SoftKey> {
    hidcast_macros::soft_keys(os.into())
        .into_iter()
        .map(|k| SoftKey {
            keys: k.keys().into_iter().map(Into::into).collect(),
            label: k.label.into(),
            group: k.group.into(),
            hint: k.hint.into(),
            primary: k.primary,
        })
        .collect()
}

/// Section names for `soft_keys`, in display order.
#[uniffi::export]
pub fn soft_key_groups(os: TargetOs) -> Vec<String> {
    hidcast_macros::soft_key_groups(os.into()).iter().map(|g| (*g).into()).collect()
}

// ------------------------------------------------------------ type text ---

/// One key press: the key, and the modifier keys to hold with it.
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct KeyStroke {
    /// Keyboard page usage of the key.
    pub usage: u8,
    /// Keyboard page usages of the modifiers (0xE0–0xE7), e.g. Left Shift
    /// for a capital letter.
    pub modifiers: Vec<u8>,
}

/// The key press that types `character` on the target's layout, for a key
/// pressed together with modifiers the user holds (Ctrl+C from the phone's
/// keyboard). `None`: not exactly one character, or the layout can't type it.
#[uniffi::export]
pub fn key_stroke(character: String, layout: KeyboardLayout) -> Option<KeyStroke> {
    let mut chars = character.chars();
    let (c, None) = (chars.next()?, chars.next()) else { return None };
    let s = hidcast_core::Layout::from(layout).stroke(c)?;
    Some(KeyStroke { usage: s.usage, modifiers: (0..8).filter(|b| s.modifiers & (1 << b) != 0).map(|b| 0xE0 + b).collect() })
}

/// The layout's short name: "en-US", "en-GB", "en-GB-mac".
#[uniffi::export]
pub fn layout_name(layout: KeyboardLayout) -> String {
    hidcast_core::Layout::from(layout).name().into()
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypeSpeed {
    Normal,
    /// For old machines that drop keys.
    Slow,
    Fast,
}

impl From<TypeSpeed> for typing::Speed {
    fn from(s: TypeSpeed) -> Self {
        match s {
            TypeSpeed::Normal => Self::Normal,
            TypeSpeed::Slow => Self::Slow,
            TypeSpeed::Fast => Self::Fast,
        }
    }
}

/// The pause after each key press and release at `speed`: the
/// `key_delay_ms` for `type_text`.
#[uniffi::export]
pub fn type_key_delay_ms(speed: TypeSpeed) -> u64 {
    typing::Speed::from(speed).key_delay().as_millis() as u64
}

#[derive(uniffi::Record, Clone, Copy, Debug, PartialEq, Eq)]
pub struct TypeOptions {
    pub speed: TypeSpeed,
    /// Leave out empty lines; otherwise every line ends with Enter.
    pub skip_blank_lines: bool,
    /// Pause after each line, at most 10 000.
    pub line_wait_ms: u32,
}

impl From<TypeOptions> for typing::TypeOptions {
    fn from(o: TypeOptions) -> Self {
        Self { speed: o.speed.into(), skip_blank_lines: o.skip_blank_lines, line_wait_ms: o.line_wait_ms }
    }
}

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextSize {
    Ok,
    /// Long enough to show the time it takes before starting.
    Long,
    /// More than HIDCast types at a time: refuse.
    TooLong,
}

/// What a "type clipboard" preview shows before anything is sent.
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct TextCheck {
    /// Keystrokes, after line handling.
    pub chars: u64,
    pub lines: u64,
    /// Characters the target's layout can't type, each once, in order.
    pub unsupported: Vec<String>,
    /// Those characters for a sentence: "“é”, “£” and “∑”".
    pub unsupported_text: String,
    pub size: TextSize,
    pub estimate_ms: u64,
    /// The estimate in words: "about 40 s".
    pub estimate_text: String,
}

#[uniffi::export]
pub fn check_text(text: String, layout: KeyboardLayout, options: TypeOptions) -> TextCheck {
    let c = typing::check(&text, layout.into(), &options.into());
    TextCheck {
        chars: c.chars as u64,
        lines: c.lines as u64,
        unsupported: c.unsupported_chars.iter().map(|ch| ch.to_string()).collect(),
        unsupported_text: typing::char_list(&c.unsupported_chars),
        size: match c.size {
            typing::Size::Ok => TextSize::Ok,
            typing::Size::Long => TextSize::Long,
            typing::Size::TooLong => TextSize::TooLong,
        },
        estimate_ms: c.estimate.as_millis() as u64,
        estimate_text: typing::duration_text(c.estimate),
    }
}

// --------------------------------------------------------------- trackpad ---

#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchPhase {
    Began,
    Moved,
    Ended,
    /// `UITouch.Phase.cancelled`: never a tap.
    Cancelled,
}

impl From<TouchPhase> for trackpad::TouchPhase {
    fn from(p: TouchPhase) -> Self {
        match p {
            TouchPhase::Began => Self::Began,
            TouchPhase::Moved => Self::Moved,
            TouchPhase::Ended => Self::Ended,
            TouchPhase::Cancelled => Self::Cancelled,
        }
    }
}

/// See `hidcast_core::trackpad::TrackpadConfig`. Start from
/// `trackpad_defaults(os)` and change what the user set.
#[derive(uniffi::Record, Clone, Copy, Debug, PartialEq)]
pub struct TrackpadSettings {
    /// Pointer counts per point of finger travel.
    pub pointer_speed: f32,
    /// Points of two-finger travel per wheel detent.
    pub scroll_step: f32,
    /// Fingers down scroll up (the content follows the fingers).
    pub natural_scroll: bool,
    /// Double-tap and hold drags; single taps then click after `double_tap_ms`.
    pub tap_drag: bool,
    /// Lifting during a drag keeps the button held until the next tap.
    pub drag_lock: bool,
    pub tap_ms: u64,
    /// Points a tap may move.
    pub tap_slop: f32,
    pub double_tap_ms: u64,
}

impl From<TrackpadConfig> for TrackpadSettings {
    fn from(c: TrackpadConfig) -> Self {
        Self {
            pointer_speed: c.pointer_speed,
            scroll_step: c.scroll_step,
            natural_scroll: c.natural_scroll,
            tap_drag: c.tap_drag,
            drag_lock: c.drag_lock,
            tap_ms: c.tap_ms,
            tap_slop: c.tap_slop,
            double_tap_ms: c.double_tap_ms,
        }
    }
}

impl From<TrackpadSettings> for TrackpadConfig {
    fn from(c: TrackpadSettings) -> Self {
        Self {
            pointer_speed: c.pointer_speed,
            scroll_step: c.scroll_step,
            natural_scroll: c.natural_scroll,
            tap_drag: c.tap_drag,
            drag_lock: c.drag_lock,
            tap_ms: c.tap_ms,
            tap_slop: c.tap_slop,
            double_tap_ms: c.double_tap_ms,
        }
    }
}

/// The default trackpad settings for a target (a Mac gets the plain wheel
/// direction, because macOS reverses it itself).
#[uniffi::export]
pub fn trackpad_defaults(os: TargetOs) -> TrackpadSettings {
    TrackpadConfig::for_target(os.into()).into()
}

/// A trackpad view's gestures, fed straight into one driver. Touches can
/// come from the main thread: the driver only queues input, and frames
/// still go out from the Bluetooth queue's timer.
#[derive(uniffi::Object)]
pub struct HidcastTrackpad {
    driver: Arc<HidcastDriver>,
    pad: Mutex<Trackpad>,
}

impl HidcastTrackpad {
    /// Run `f` on the trackpad, then hand what it produced to the driver.
    /// Always trackpad lock, then driver lock.
    fn with<R>(&self, f: impl FnOnce(&mut Trackpad) -> R) -> R {
        let mut pad = self.pad.lock().unwrap_or_else(|e| e.into_inner());
        let r = f(&mut pad);
        pad.apply(&mut self.driver.d());
        r
    }
}

#[uniffi::export]
impl HidcastTrackpad {
    #[uniffi::constructor]
    pub fn new(driver: Arc<HidcastDriver>, settings: TrackpadSettings) -> Arc<Self> {
        Arc::new(Self { driver, pad: Mutex::new(Trackpad::new(settings.into())) })
    }

    pub fn settings(&self) -> TrackpadSettings {
        self.with(|p| p.config()).into()
    }

    /// Turning drag lock off lets go of a locked button.
    pub fn set_settings(&self, settings: TrackpadSettings) {
        self.with(|p| p.set_config(settings.into()))
    }

    /// One `UITouch` changed: an id that stays the same for the touch's
    /// life (e.g. its `ObjectIdentifier` hash), its location in the view in
    /// points, and the same millisecond clock as the driver's.
    pub fn touch(&self, id: u64, phase: TouchPhase, x: f32, y: f32, now_ms: u64) {
        self.with(|p| p.touch(id, phase.into(), x, y, now_ms))
    }

    /// From the 10 ms timer: fires a tap's click once the double-tap wait is over.
    pub fn tick(&self, now_ms: u64) {
        self.with(|p| p.tick(now_ms))
    }

    /// Let go of held buttons and drop a waiting tap (the chip's ✕).
    pub fn release(&self) {
        self.with(|p| p.release())
    }

    /// `release`, and forget the fingers (the view went away, or the app
    /// is leaving the foreground).
    pub fn reset(&self) {
        self.with(|p| p.reset())
    }

    /// Mouse buttons the trackpad holds (1 left, 2 right, 4 middle), for chips.
    pub fn held_buttons(&self) -> u8 {
        self.with(|p| p.held_buttons())
    }

    /// Drag lock is holding the left button with no finger down.
    pub fn drag_locked(&self) -> bool {
        self.with(|p| p.drag_locked())
    }
}

// ---------------------------------------------------------------- pairing ---

#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq)]
pub struct Invite {
    pub qr_text: String,
    pub code: String,
}

#[derive(uniffi::Record, Clone, PartialEq, Eq)]
pub struct SharedReceiver {
    pub dev_id: u64,
    /// 32 bytes. Store it in the Keychain, never in plain files.
    pub psk: Vec<u8>,
    pub name: String,
}

impl std::fmt::Debug for SharedReceiver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedReceiver").field("dev_id", &self.dev_id).field("name", &self.name).finish_non_exhaustive()
    }
}

/// Desktop side: an invite for one receiver.
#[uniffi::export]
pub fn create_invite(dev_id: u64, psk: Vec<u8>, name: String) -> Result<Invite, HidcastError> {
    let i = pairing::create_invite(dev_id, &self::psk(&psk)?, &name)?;
    Ok(Invite { qr_text: i.qr_text, code: i.code })
}

/// Phone side: open a scanned invite with the typed code. Takes about a
/// third of a second; call it off the main thread.
#[uniffi::export]
pub fn open_invite(qr_text: String, code: String) -> Result<SharedReceiver, HidcastError> {
    let r = pairing::open_invite(&qr_text, &code)?;
    Ok(SharedReceiver { dev_id: r.dev_id, psk: r.psk.to_vec(), name: r.name })
}

/// Is this scanned text a HIDCast invite (before asking for the code)?
#[uniffi::export]
pub fn is_invite(qr_text: String) -> bool {
    pairing::is_invite(&qr_text)
}

/// The code as the core reads it (`XXXXXXXX`), or `BadCode`, for live
/// validation while the user types.
#[uniffi::export]
pub fn normalise_code(code: String) -> Result<String, HidcastError> {
    Ok(pairing::normalise_code(&code)?)
}

// -------------------------------------------------------------- bluetooth ---

/// Is this advertisement (manufacturer data with its 2-byte company ID
/// prefix, as `kCBAdvDataManufacturerData` gives it) from this receiver?
#[uniffi::export]
pub fn advert_matches(manufacturer_data: Vec<u8>, psk: Vec<u8>) -> bool {
    self::psk(&psk).is_ok_and(|k| hidcast_core::advert_matches(&manufacturer_data, &k))
}

#[uniffi::export]
pub fn service_uuid() -> String {
    hidcast_core::gatt::service_uuid()
}

/// Host → receiver characteristic (write without response).
#[uniffi::export]
pub fn tx_characteristic_uuid() -> String {
    hidcast_core::gatt::tx_uuid()
}

/// Receiver → host characteristic (notify).
#[uniffi::export]
pub fn rx_characteristic_uuid() -> String {
    hidcast_core::gatt::rx_uuid()
}

/// The smallest write-without-response length the link needs
/// (`maximumWriteValueLength(for: .withoutResponse)` must be at least this).
#[uniffi::export]
pub fn min_write_length() -> u16 {
    hidcast_core::gatt::MIN_ATT_MTU - 3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_strokes_for_single_characters() {
        let k = |c: &str, l| key_stroke(c.into(), l);
        assert_eq!(k("c", KeyboardLayout::EnUs), Some(KeyStroke { usage: 0x06, modifiers: vec![] }));
        assert_eq!(k("C", KeyboardLayout::EnUs), Some(KeyStroke { usage: 0x06, modifiers: vec![0xE1] }));
        // The same character sits on a different key on a UK keyboard.
        assert_eq!(k("@", KeyboardLayout::EnUs), Some(KeyStroke { usage: 0x1F, modifiers: vec![0xE1] }));
        assert_eq!(k("@", KeyboardLayout::EnGb), Some(KeyStroke { usage: 0x34, modifiers: vec![0xE1] }));
        assert_eq!(k("", KeyboardLayout::EnUs), None);
        assert_eq!(k("ab", KeyboardLayout::EnUs), None);
        assert_eq!(k("∑", KeyboardLayout::EnUs), None);
        assert_eq!(layout_name(KeyboardLayout::EnGbMac), "en-GB-mac");
    }

    #[test]
    fn invite_roundtrip_through_the_ffi_types() {
        let i = create_invite(7, vec![1; 32], "Bench".into()).unwrap();
        assert!(is_invite(i.qr_text.clone()));
        let r = open_invite(i.qr_text.clone(), i.code.to_lowercase()).unwrap();
        assert_eq!((r.dev_id, r.psk, r.name.as_str()), (7, vec![1; 32], "Bench"));
        assert_eq!(open_invite(i.qr_text, "0000-0000".into()).unwrap_err(), HidcastError::WrongCode);
    }

    /// The phone app carries the workspace's version (CLAUDE.md).
    #[test]
    fn the_phone_app_has_the_workspace_version() {
        let project = include_str!("../../../ios/project.yml");
        let want = format!("MARKETING_VERSION: \"{}\"", env!("CARGO_PKG_VERSION"));
        assert!(project.contains(&want), "ios/project.yml should say {want}");
    }

    #[test]
    fn bad_keys_are_refused() {
        assert!(matches!(HidcastDriver::new(1, vec![0; 31]), Err(HidcastError::InvalidKey)));
        assert!(!advert_matches(vec![0xFF, 0xFF, 1], vec![0; 3]));
    }

    /// The lifecycle calls reach the driver: a shut-down driver turns a
    /// late connection away, `start` lets the next one in, and a failed
    /// connect asks for a rescan.
    #[test]
    fn shutdown_holds_until_start() {
        let closed = DriverEvent::Disconnected {
            reason: EndReason::Closed,
            message: "disconnected".into(),
            reconnect_in_ms: None,
            rescan: false,
        };
        let d = HidcastDriver::new(1, vec![0; 32]).unwrap();
        d.shutdown();
        assert_eq!(d.events(), [DriverEvent::CloseConnection, closed]);
        d.on_connected(10);
        assert_eq!(d.events(), [DriverEvent::CloseConnection]);
        assert_eq!(d.frames_due(10, 8), Vec::<Vec<u8>>::new());
        d.on_disconnected(11);
        assert_eq!(d.events(), []);

        d.start();
        d.on_connected(20);
        assert_eq!(d.events(), []);
        assert_eq!(d.frames_due(20, 8).len(), 1, "the Hello");

        d.on_connect_failed(30, "timed out".into());
        assert!(matches!(
            d.events()[..],
            [DriverEvent::Disconnected {
                reason: EndReason::ConnectFailed { .. },
                reconnect_in_ms: Some(250),
                rescan: true,
                ..
            }]
        ));
    }

    #[test]
    fn trackpad_settings_round_trip_and_follow_the_target() {
        let mac = trackpad_defaults(TargetOs::MacOs);
        assert!(!mac.natural_scroll);
        assert!(trackpad_defaults(TargetOs::Windows).natural_scroll);
        assert_eq!(TrackpadSettings::from(TrackpadConfig::from(mac)), mac);
        let d = HidcastDriver::new(1, vec![0; 32]).unwrap();
        let pad = HidcastTrackpad::new(d, TrackpadSettings { drag_lock: true, ..mac });
        assert!(pad.settings().drag_lock);
        // Tap, then touch and drag: the button is held, and drag lock keeps
        // it after the finger lifts, until settings turn the lock off.
        pad.touch(1, TouchPhase::Began, 0.0, 0.0, 0);
        pad.touch(1, TouchPhase::Ended, 0.0, 0.0, 50);
        pad.touch(2, TouchPhase::Began, 0.0, 0.0, 100);
        assert_eq!(pad.held_buttons(), 1);
        pad.touch(2, TouchPhase::Moved, 40.0, 0.0, 120);
        pad.touch(2, TouchPhase::Ended, 40.0, 0.0, 300);
        assert!(pad.drag_locked());
        pad.set_settings(mac);
        assert!(!pad.drag_locked());
        assert_eq!(pad.held_buttons(), 0);
    }

    #[test]
    fn target_rules_and_soft_keys() {
        assert_eq!(effective_os(None, Some(TargetOs::Linux)), TargetOs::Linux);
        assert_eq!(effective_os(Some(TargetOs::Windows), Some(TargetOs::Linux)), TargetOs::Windows);
        assert_eq!(effective_os(None, None), TargetOs::Unknown);
        assert_eq!(os_name(TargetOs::MacOs), "macOS");

        for os in [TargetOs::Windows, TargetOs::MacOs, TargetOs::Linux, TargetOs::Bios, TargetOs::Unknown] {
            let groups = soft_key_groups(os);
            let keys = soft_keys(os);
            assert!(!keys.is_empty());
            assert!(keys.iter().all(|k| !k.keys.is_empty() && groups.contains(&k.group)), "{os:?}");
        }
        let win = soft_keys(TargetOs::Windows);
        let cad = win.iter().find(|k| k.label.contains("Del")).expect("Ctrl+Alt+Del");
        assert_eq!(
            cad.keys,
            [Key::Keyboard { usage: 0xE0 }, Key::Keyboard { usage: 0xE2 }, Key::Keyboard { usage: 0x4C }]
        );
    }

    #[test]
    fn text_check_for_the_preview() {
        let o = TypeOptions { speed: TypeSpeed::Normal, skip_blank_lines: false, line_wait_ms: 0 };
        let c = check_text("café £5\r\n".into(), KeyboardLayout::EnUs, o);
        assert_eq!((c.chars, c.lines), (8, 1));
        assert_eq!(c.unsupported, ["é", "£"]);
        assert_eq!(c.unsupported_text, "“é” and “£”");
        assert_eq!(c.size, TextSize::Ok);
        assert_eq!(c.estimate_text, "under a second");
        assert!(type_key_delay_ms(TypeSpeed::Slow) > type_key_delay_ms(TypeSpeed::Normal));
    }

    #[test]
    fn jobs_need_a_session() {
        let d = HidcastDriver::new(1, vec![0; 32]).unwrap();
        assert_eq!(d.type_text("hi".into(), KeyboardLayout::EnUs, None).unwrap_err(), HidcastError::NotActive);
        let e = d.type_text("€".into(), KeyboardLayout::EnUs, None).unwrap_err();
        assert!(matches!(e, HidcastError::Layout { .. }), "{e:?}");
    }
}
