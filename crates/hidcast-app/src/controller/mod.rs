//! The HIDCast controller: everything between the OS capture backend, the
//! router, the BLE link and a front-end (GUI window or `hidcast connect`).
//!
//! No UI toolkit, audio, clipboard or OS-specific code lives here: the
//! capture backend, permission checks, session watcher, radio and receiver
//! list are injected ([`Deps`]), so this module can later move into a
//! shared core crate.
//!
//! Threads:
//! - a tokio runtime (owned by [`ControllerHandle`]) runs the controller task
//!   and the link actor;
//! - a "pump" thread owns the [`CaptureBackend`], drains the router's
//!   outputs and forwards input to the link without ever blocking (the same
//!   hot path as the original CLI), ticks the router every 50 ms, and tells
//!   the controller about grab/release/commands.
//!
//! Front-ends read one [`UiState`] snapshot (a `watch` channel) and send
//! [`UiCommand`]s.

pub mod banner;
pub mod capture_ext;
pub mod copy;
pub mod editing;
pub mod local;
pub mod macros;
pub mod session;
pub mod target;
pub mod typing;
pub mod usage;
pub mod usb_view;
#[cfg(test)]
mod tests;
#[cfg(test)] mod review_f0323d0_switch;
#[cfg(test)] mod review_f0323d0_terminal_macros;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use hidcast_capture::{CaptureBackend, Command, EventSink, HidKey, HotkeyConfig, Mode, Output, ReleaseReason, Router, RouterConfig};
use hidcast_link::{Connection, Connector, DisconnectReason, Layout, Link, LinkConfig, LinkError, LinkEvent, LinkHandle, MouseSource};
use hidcast_proto::crypto::Psk;
use hidcast_proto::msg::DeviceStatus;
use hidcast_proto::usb::LinkState;
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

pub use banner::KeyPlatform;
use local::{Detected, LocalDevice, LocalJobKind, LocalJobView, LocalKind, LocalUsb};
use macros::MacroEntry;
pub use hidcast_macros::{Macro, MacroSet};
use session::{SessionEvent, SessionSource, SessionState};
use typing::{TypeOptions, TypingProgress};
pub use target::TargetOs;

// ------------------------------------------------------------------ inputs ---

/// A receiver the controller can connect to.
#[derive(Clone, Default)]
pub struct ReceiverInfo {
    pub dev_id: u64,
    pub psk: Psk,
    pub name: String,
    /// Target keyboard layout (for typing text).
    pub layout: Layout,
    /// "Target computer" set by the user; `None` = use what the receiver detects.
    pub os_override: Option<TargetOs>,
    /// "Type text" options.
    pub typing: TypeOptions,
}

impl std::fmt::Debug for ReceiverInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReceiverInfo").field("dev_id", &self.dev_id).field("name", &self.name).finish()
    }
}

/// One scan result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanHit {
    /// Set when it is one of ours.
    pub dev_id: Option<u64>,
    pub rssi: Option<i16>,
    /// Name / what it is, for receivers that aren't ours.
    pub label: String,
}

/// Radio access (BLE on desktop, the mock receiver in tests).
#[async_trait]
pub trait Radio: Send + Sync + 'static {
    async fn connector(&self, rx: &ReceiverInfo) -> Result<Box<dyn Connector>, String>;
    async fn scan(&self, known: &[(u64, Psk)], dur: Duration) -> Result<Vec<ScanHit>, String>;
}

/// Where receiver keys are kept (desktop: `settings.toml` `key_store`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyBackend {
    /// Owner-only key file: no password prompts.
    File,
    /// The OS keychain / credential manager.
    Keychain,
}

/// The key store as the settings show it.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct KeyStoreView {
    /// `None`: not known / not applicable.
    pub backend: Option<KeyBackend>,
    /// Switching is possible (not a fixed `--keystore-file`, a writable store).
    pub switchable: bool,
    /// Where exactly (shown small).
    pub detail: String,
    /// A switch is in progress.
    pub busy: bool,
    /// A key backup is being written or read.
    pub backup_busy: bool,
    /// How the last backup or load went, for the settings to show next to
    /// the buttons that started it.
    pub backup_result: Option<Result<String, String>>,
}

/// The QR text of a phone-pairing invite on its way to the window. It is
/// the receiver's key, and the state is `Debug`: it must never reach a log
/// through it.
#[derive(Clone, PartialEq, Eq)]
pub struct InviteText(pub String);

impl std::fmt::Debug for InviteText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InviteText(…)")
    }
}

/// "Pair a phone", while its dialog is open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingView {
    pub dev_id: u64,
    /// The receiver's name, as the phone will show it.
    pub name: String,
    /// `None` once a phone has connected: the QR code has done its work and
    /// goes off the screen.
    pub invite: Option<InviteText>,
    /// This computer dropped its Bluetooth link to the receiver for as long
    /// as the dialog is open. A receiver takes one connection at a time, so
    /// the phone could not connect after the scan otherwise.
    pub link_paused: bool,
    /// A controller that holds the key connected to the receiver while the
    /// dialog was open: the phone. Only a receiver plugged into this
    /// computer can tell (USB `GET_LINK`, firmware 0.2.11 and later); for
    /// any other it stays `false`.
    pub connected: bool,
}

/// A password on its way from the window to the key backup. Commands are
/// `Debug`, and a password must never reach a log through one.
#[derive(Clone, PartialEq, Eq)]
pub struct Password(pub String);

impl std::fmt::Debug for Password {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Password(…)")
    }
}

/// The known receivers (the key store on desktop). The write methods
/// default to "read-only".
pub trait ReceiverSource: Send + Sync + 'static {
    fn list(&self) -> Result<Vec<ReceiverInfo>, String>;
    /// Record a new receiver (key and metadata).
    fn add(&self, _rx: &ReceiverInfo, _board: &str) -> Result<(), String> {
        Err(READ_ONLY.into())
    }
    fn forget(&self, _dev_id: u64) -> Result<(), String> {
        Err(READ_ONLY.into())
    }
    fn rename(&self, _dev_id: u64, _name: &str) -> Result<(), String> {
        Err(READ_ONLY.into())
    }
    fn set_layout(&self, _dev_id: u64, _layout: Layout) -> Result<(), String> {
        Err(READ_ONLY.into())
    }
    /// `None`: automatic (detected).
    fn set_target_os(&self, _dev_id: u64, _os: Option<TargetOs>) -> Result<(), String> {
        Err(READ_ONLY.into())
    }
    fn set_typing(&self, _dev_id: u64, _opts: TypeOptions) -> Result<(), String> {
        Err(READ_ONLY.into())
    }
    fn key_store(&self) -> KeyStoreView {
        KeyStoreView::default()
    }
    /// Move every key to `to`. Returns how many moved.
    fn set_key_store(&self, _to: KeyBackend) -> Result<usize, String> {
        Err(READ_ONLY.into())
    }
    /// Write every saved receiver, key and settings, to a backup file
    /// sealed with `password`. Returns how many receivers it holds.
    fn export_keys(&self, _path: &std::path::Path, _password: &str) -> Result<usize, String> {
        Err(READ_ONLY.into())
    }
    /// Add the receivers of a backup file that aren't saved here yet; those
    /// that are stay as they are. Returns what happened, as a sentence.
    fn import_keys(&self, _path: &std::path::Path, _password: &str) -> Result<String, String> {
        Err(READ_ONLY.into())
    }
}

const READ_ONLY: &str = "the receiver list is read-only here";
/// Providers without an editable library (canned states, tests). The
/// desktop's macros.toml provider implements both methods.
const MACROS_READ_ONLY: &str = "macros can't be edited here";

/// Macros configured per target.
pub trait MacroProvider: Send + Sync + 'static {
    fn for_target(&self, rx: &ReceiverInfo) -> Result<Vec<MacroEntry>, String>;
    /// Every macro, for the editor.
    fn library(&self) -> Result<MacroSet, String> {
        Err(MACROS_READ_ONLY.into())
    }
    /// Replace every macro (the editor's Save).
    fn save_library(&self, _set: &MacroSet) -> Result<(), String> {
        Err(MACROS_READ_ONLY.into())
    }
}

/// [`MacroProvider`] without macros (the terminal front-end, where they
/// can't be run: see [`ControllerConfig::macro_keys`]).
pub struct NoMacros;
impl MacroProvider for NoMacros {
    fn for_target(&self, _rx: &ReceiverInfo) -> Result<Vec<MacroEntry>, String> {
        Ok(Vec::new())
    }
}

/// App preferences the user changes in the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prefs {
    /// The grab toggle (`HotkeyConfig` syntax); `None` = the default.
    pub hotkey: Option<String>,
    pub sounds: bool,
    /// Holding both Shift keys returns control too.
    pub both_shifts: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs { hotkey: None, sounds: true, both_shifts: true }
    }
}

/// Where preferences and the usage history live, and the OS login item
/// (desktop: `settings.toml`, `usage.toml`, a login item). The defaults
/// keep everything in memory.
pub trait AppStore: Send + Sync + 'static {
    fn load_prefs(&self) -> Prefs {
        Prefs::default()
    }
    fn save_prefs(&self, _p: &Prefs) -> Result<(), String> {
        Ok(())
    }
    fn load_usage(&self) -> usage::Usage {
        usage::Usage::default()
    }
    fn save_usage(&self, _u: &usage::Usage) -> Result<(), String> {
        Ok(())
    }
    /// Opens at login? `None`: not available here.
    fn launch_at_login(&self) -> Option<bool> {
        None
    }
    fn set_launch_at_login(&self, _on: bool) -> Result<(), String> {
        Err("opening at login isn't available here".into())
    }
}

/// [`AppStore`] that keeps nothing (tests, the terminal front-end).
pub struct NoAppStore;
impl AppStore for NoAppStore {}


#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PermissionProblem {
    /// macOS: System Settings → Privacy & Security → Input Monitoring.
    InputMonitoring,
    /// macOS: System Settings → Privacy & Security → Accessibility.
    Accessibility,
    /// Anything else (e.g. Linux `/dev/input` access), as text.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    Other(String),
}

/// OS permission checks for input capture.
pub trait Permissions: Send + Sync + 'static {
    /// Check without prompting.
    fn check(&self) -> Vec<PermissionProblem>;
    /// Ask the OS to show its prompts (if it does that), then check.
    fn request(&self) -> Vec<PermissionProblem> {
        self.check()
    }
    /// macOS Secure Event Input is on (keys won't be seen).
    fn secure_input_active(&self) -> bool {
        false
    }
}

/// Everything platform-specific the controller needs.
pub struct Deps {
    /// `None` = no input capture at all (view-only / smoke test).
    pub backend: Option<Box<dyn CaptureBackend>>,
    pub permissions: Arc<dyn Permissions>,
    /// Screen lock, session switches and sleep on this computer: control
    /// returns to it then (see [`session`]).
    pub session: Arc<dyn SessionSource>,
    pub radio: Arc<dyn Radio>,
    pub receivers: Arc<dyn ReceiverSource>,
    pub macros: Arc<dyn MacroProvider>,
    /// This computer's USB, for receivers plugged into it.
    pub local: Arc<dyn LocalUsb>,
    pub app: Arc<dyn AppStore>,
}

pub type LinkTweak = Arc<dyn Fn(&mut LinkConfig) + Send + Sync>;

pub struct ControllerConfig {
    pub router: RouterConfig,
    /// Receiver to select at start (dev_id). Default: the only known one,
    /// or of several the only one the first scan finds.
    pub initial: Option<u64>,
    /// Connect to the selected receiver at start.
    pub autoconnect: bool,
    /// Pause after each key press/release when typing text.
    pub key_delay: Duration,
    /// How long the yellow "auto-released" state lasts.
    pub auto_release_banner: Duration,
    /// Router tick / UI refresh interval.
    pub tick: Duration,
    pub platform: KeyPlatform,
    /// Adjust each link's config (tests: faster timeouts).
    pub link_tweak: Option<LinkTweak>,
    /// How often to look at this computer's USB.
    pub local_poll: Duration,
    /// How often to ask a receiver plugged in here whether a phone has
    /// connected, while "Pair a phone" is open.
    pub pair_poll: Duration,
    /// Searching longer than this: "Receiver not found".
    pub search_long_after: Duration,
    /// Local jobs: wait for the bootloader / for the receiver to restart.
    pub bootloader_timeout: Duration,
    pub restart_timeout: Duration,
    /// How long a finished setup or update says that it went well, before
    /// the receiver's usual view is back.
    pub local_done_shown: Duration,
    /// Running as an installed app (macOS: from HIDCast.app), not from a
    /// terminal: the permission screen names the app only.
    pub packaged: bool,
    /// The hotkey came from the command line: changing it in settings
    /// still works, for this run.
    pub hotkey_from_args: bool,
    /// The command layer's keys 1–9 run macros. A macro is confirmed before
    /// its first run on a target (and every time with `confirm = true`),
    /// which takes a front-end that can ask. `hidcast connect` only prints,
    /// so it turns the keys off: the layer doesn't offer them, and pressing
    /// one says how to run a macro from the command line instead.
    pub macro_keys: bool,
}

impl Default for ControllerConfig {
    fn default() -> Self {
        Self {
            router: RouterConfig::default(),
            initial: None,
            autoconnect: true,
            key_delay: Duration::from_millis(10),
            auto_release_banner: Duration::from_secs(5),
            tick: Duration::from_millis(50),
            platform: KeyPlatform::current(),
            link_tweak: None,
            local_poll: Duration::from_millis(1500),
            pair_poll: Duration::from_millis(500),
            search_long_after: Duration::from_secs(10),
            bootloader_timeout: Duration::from_secs(15),
            restart_timeout: Duration::from_secs(20),
            local_done_shown: Duration::from_secs(4),
            packaged: false,
            hotkey_from_args: false,
            macro_keys: true,
        }
    }
}

// ----------------------------------------------------------------- outputs ---

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum Phase {
    /// No receiver selected (none known, or several and none chosen).
    #[default]
    NoReceivers,
    /// Looking for the receiver (not found yet, or reconnecting).
    Searching,
    /// First connection attempt in progress.
    Connecting,
    /// Connected; input stays on this computer.
    Released,
    /// Control was asked for while a key or mouse button was down, and
    /// starts once everything is let go (Linux). Until then input still
    /// goes to this computer and nothing reaches the target.
    Pending,
    /// Input goes to the target.
    Captured,
    /// Captured, and the next key is a command.
    CommandLayer,
    /// The grab ended on its own (link loss, the time limit, …); shown until `until`.
    AutoReleased { reason: String, until: Instant },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceiverView {
    pub dev_id: u64,
    pub name: String,
    pub layout: Layout,
    /// RSSI from the last scan; `Some` = in range then.
    pub rssi: Option<i16>,
    /// Found by the last scan, or linked right now.
    pub in_range: bool,
    pub selected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct CaptureView {
    /// Backend name ("macOS CGEventTap", …), empty if none.
    pub backend: String,
    /// Hooks installed; the hotkey works.
    pub running: bool,
    /// Missing permissions; capture is disabled until they're granted.
    pub permissions: Vec<PermissionProblem>,
    pub secure_input: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacroView {
    pub name: String,
    pub slot: Option<u8>,
    /// Ask first (configured `confirm`, or first use on this target).
    pub needs_confirm: bool,
    pub description: Vec<String>,
    /// Why it can't run on this target (e.g. untypeable text), if anything.
    pub problem: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacroProgress {
    pub name: String,
    pub done: usize,
    pub total: usize,
}

/// One line for a log / the CLI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub warn: bool,
    pub text: String,
}

/// Everything a front-end shows. Cheap enough to clone per frame.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct UiState {
    pub phase: Phase,
    pub target: Option<String>,
    pub target_dev_id: Option<u64>,
    /// Session active (input can flow).
    pub link_up: bool,
    pub connect_attempt: u32,
    /// Why the link last went down.
    pub link_detail: Option<String>,
    /// It went down because the receiver holds no key, or not this
    /// computer's: the line to it is red, like the receiver's own light.
    pub link_refused: bool,
    /// Live signal strength (dBm) the receiver measures on our packets,
    /// reported over the session. `None` while not connected, and while
    /// connected until the first report (older receiver firmware never
    /// sends one). Scan RSSI is only in [`ReceiverView::rssi`].
    pub rssi: Option<i8>,
    /// `rssi` came from the receiver during the current session.
    pub rssi_live: bool,
    /// Target lock LEDs ([`hidcast_proto::hid::led`] bits), once reported.
    pub leds: Option<u8>,
    pub usb: Option<DeviceStatus>,
    /// The receiver can wake the target from sleep: the target allows it
    /// (USB remote wake-up), and the firmware does it (0.2.9 and later).
    /// From the current session; `false` until reported.
    pub can_wake: bool,
    /// The receiver's guess at the target PC's OS, from the current session
    /// (`None` until reported, and after a disconnect).
    pub target_os: Option<TargetOs>,
    /// The selected receiver's "Target computer" setting (`None` = automatic).
    pub os_override: Option<TargetOs>,
    /// What the app acts on: the override, else `target_os`, else Unknown
    /// (soft keys, command layer, macros).
    pub effective_os: TargetOs,
    pub layout: Layout,
    pub receivers: Vec<ReceiverView>,
    /// HIDCast receivers in range that aren't ours.
    pub others_in_range: Vec<String>,
    pub scanning: bool,
    pub capture: CaptureView,
    pub macros: Vec<MacroView>,
    pub macro_progress: Option<MacroProgress>,
    /// A command-layer macro that needs a confirmation click.
    pub confirm_request: Option<String>,
    pub last_error: Option<String>,
    pub platform: KeyPlatform,
    /// "double-tap Right ⌥ Option".
    pub hotkey_text: String,
    /// "double-tap Right ⌥".
    pub hotkey_short: String,
    /// "hold both Shift keys 3 s".
    /// The grab toggle as keycaps (see [`copy::hotkey_caps`]).
    pub hotkey_caps: copy::HotkeyCaps,
    /// The link actor gave up (fatal rejection); a new selection restarts it.
    pub link_stopped: bool,
    /// When the current search for the receiver began (Connecting or
    /// Searching), `None` otherwise.
    pub searching_since: Option<Instant>,
    /// Searching for longer than [`ControllerConfig::search_long_after`].
    pub search_long: bool,
    /// A HIDCast dongle plugged into THIS computer.
    pub local_device: Option<LocalDevice>,
    /// A setup / update in progress, or its result until dismissed.
    pub local_job: Option<LocalJobView>,
    /// Why Take control (and the hotkey) is off, when it is.
    pub control_blocked: Option<String>,
    pub key_store: KeyStoreView,
    /// The invite of the open "Pair a phone" dialog.
    pub pairing: Option<PairingView>,
    /// Settings the user changes in the window.
    pub prefs: PrefsView,
    /// The "Send keys" row: the user's most-used keys for this target's
    /// OS, or its defaults. Re-ranked only when the receiver or the target
    /// OS changes (so it never reflows under the pointer).
    pub send_row: Vec<macros::SoftKeyEntry>,
    /// Every macro (the editor), and why they couldn't be read.
    pub macro_library: Vec<Macro>,
    pub macro_library_error: Option<String>,
    /// Bumped after each successful save of the macros.
    pub macros_saved: u32,
    /// The selected receiver's "Type text" options.
    pub type_options: TypeOptions,
    /// "Type text" in progress.
    pub typing: Option<TypingProgress>,
    /// See [`ControllerConfig::packaged`].
    pub packaged: bool,
    /// The controller has shut down.
    pub stopped: bool,
}

/// The settings sheet's model.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct PrefsView {
    /// The active hotkey (`HotkeyConfig` syntax).
    pub hotkey: String,
    pub sounds: bool,
    /// Holding both Shift keys returns control too.
    pub both_shifts: bool,
    /// `None`: not available on this system / build.
    pub launch_at_login: Option<bool>,
    /// Soft-key uses remembered (for "Reset").
    pub usage_entries: usize,
    /// Capturing a new hotkey in settings (the hotkey is off meanwhile).
    pub recording_hotkey: bool,
}

impl UiState {
    /// Signal bars 0–4 for the live link, `None` = nothing to show.
    pub fn signal_bars(&self) -> Option<u8> {
        self.rssi.map(rssi_bars)
    }

    /// Tooltip for the signal bars.
    pub fn signal_tip(&self) -> String {
        match self.rssi {
            Some(r) => format!("Signal {} dBm", dbm_text(r)),
            None if self.link_up => "Signal strength not reported yet".into(),
            None => "Signal strength shown once connected".into(),
        }
    }
}

/// RSSI (dBm) → signal bars 0–4.
pub fn rssi_bars(rssi: i8) -> u8 {
    match rssi {
        r if r >= -60 => 4,
        r if r >= -70 => 3,
        r if r >= -80 => 2,
        r if r >= -90 => 1,
        _ => 0,
    }
}

/// "−58" with a real minus sign.
fn dbm_text(rssi: i8) -> String {
    if rssi < 0 { format!("\u{2212}{}", rssi.unsigned_abs()) } else { rssi.to_string() }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiCommand {
    /// Start a grab (same as the hotkey).
    Capture,
    /// End the grab.
    Release,
    SelectReceiver(u64),
    /// Press and release this chord on the target.
    SendSoftKey(Vec<HidKey>),
    /// Run a macro by name. The UI confirms first when `needs_confirm`.
    RunMacro(String),
    CancelMacro,
    /// Type this text on the target (the clipboard, a file, a snippet).
    /// Characters the layout can't type are left out when
    /// `skip_unsupported`, else nothing is typed.
    TypeText { text: String, options: TypeOptions, skip_unsupported: bool },
    /// A receiver's "Type text" options.
    SetTypeOptions { dev_id: u64, options: TypeOptions },
    /// A receiver's keyboard layout.
    SetLayout { dev_id: u64, layout: Layout },
    /// New grab toggle (`HotkeyConfig` syntax); refused if unsafe.
    SetHotkey(String),
    /// The settings sheet is recording a shortcut: the hotkey is off.
    RecordingHotkey(bool),
    SetSounds(bool),
    /// Holding both Shift keys returns control (a second way, next to the hotkey).
    SetBothShifts(bool),
    SetLaunchAtLogin(bool),
    /// Forget which soft keys were used.
    ResetUsage,
    /// Re-read every macro (the editor opens).
    ReloadMacros,
    /// Replace every macro.
    SaveMacros(MacroSet),
    /// Run a macro that isn't saved yet (the editor's Test run).
    TestMacro(Macro),
    Identify,
    /// Reload the receiver list and scan.
    Rescan,
    /// Check capture permissions again; start capture once granted.
    RecheckPermissions,
    /// Ask the OS for capture permission (macOS: shows the system dialog).
    RequestPermissions,
    DismissConfirm,
    ClearError,
    /// Local receiver: provision a new key with this name and layout (a new
    /// dongle, "Set up again on this computer", "Replace key").
    SetUpLocal { name: String, layout: Layout },
    /// Local receiver from another computer, in update mode: keep its key
    /// and save it here under this name ([`LocalJobKind::Adopt`]).
    AdoptLocal { name: String, layout: Layout },
    /// Local receiver: firmware update, key kept.
    UpdateLocal,
    IdentifyLocal,
    RenameLocal(String),
    SetLocalLayout(Layout),
    /// Remove the local receiver's key from this computer.
    ForgetLocal,
    /// Remove a saved receiver's key from this computer, plugged in here or
    /// not (one that is out of reach for good, or the spare entry a setup
    /// with an unknown outcome leaves behind).
    ForgetReceiver(u64),
    /// Hide a finished job's result.
    DismissLocalJob,
    /// Move the keys to the other backend.
    SetKeyStore(KeyBackend),
    /// Write a password-protected backup of every saved receiver.
    ExportKeys { path: std::path::PathBuf, password: Password },
    /// Add the receivers of a backup file that aren't saved here yet.
    ImportKeys { path: std::path::PathBuf, password: Password },
    /// A receiver's "Target computer" (`None` = automatic).
    SetTargetOs { dev_id: u64, os: Option<TargetOs> },
    /// Make an invite for a phone to add this saved receiver
    /// ([`UiState::pairing`]). This computer lets go of the receiver until
    /// [`UiCommand::EndPairing`], so that the phone can connect.
    PairPhone(u64),
    /// The pairing dialog closed: drop the invite, and connect again to
    /// the receiver if the link was dropped for it.
    EndPairing,
    Quit,
}

// ------------------------------------------------------------------ handle ---

pub struct ControllerHandle {
    tx: mpsc::UnboundedSender<UiCommand>,
    state: watch::Receiver<UiState>,
    notices: Mutex<Option<mpsc::UnboundedReceiver<Notice>>>,
    done: Option<oneshot::Receiver<()>>,
    pump: Option<JoinHandle<()>>,
    rt: Option<tokio::runtime::Runtime>,
    router: Arc<Router>,
}

impl ControllerHandle {
    pub fn send(&self, c: UiCommand) {
        let _ = self.tx.send(c);
    }
    pub fn state(&self) -> UiState {
        self.state.borrow().clone()
    }
    pub fn subscribe(&self) -> watch::Receiver<UiState> {
        self.state.clone()
    }
    /// The notice stream (once).
    pub fn take_notices(&self) -> Option<mpsc::UnboundedReceiver<Notice>> {
        self.notices.lock().unwrap().take()
    }
    pub fn runtime(&self) -> &tokio::runtime::Runtime {
        self.rt.as_ref().expect("runtime")
    }
    /// Release everything, disconnect, stop capture and the runtime. Blocks
    /// for at most a few seconds. Idempotent.
    pub fn shutdown(&mut self) {
        self.router.force_release();
        self.send(UiCommand::Quit);
        if let (Some(done), Some(rt)) = (self.done.take(), self.rt.as_ref()) {
            let _ = rt.block_on(async { tokio::time::timeout(Duration::from_secs(4), done).await });
        }
        if let Some(p) = self.pump.take() {
            let _ = p.join();
        }
        if let Some(rt) = self.rt.take() {
            rt.shutdown_timeout(Duration::from_secs(1));
        }
    }
}

impl Drop for ControllerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ------------------------------------------------------------------- spawn ---

/// What the pump thread tells the controller.
#[derive(Debug)]
enum Ctl {
    Engaged,
    Released(ReleaseReason),
    CommandLayer(bool),
    Command(Command),
    GrabFailed(String),
}

enum PumpCmd {
    StartCapture(std::sync::mpsc::Sender<Result<String, String>>),
    Quit,
}

type SharedLink = Arc<Mutex<Option<LinkHandle>>>;

pub struct Controller;

impl Controller {
    pub fn spawn(mut cfg: ControllerConfig, deps: Deps) -> std::io::Result<ControllerHandle> {
        // The saved hotkey, unless the command line chose one.
        let prefs = deps.app.load_prefs();
        if !prefs.both_shifts {
            cfg.router.both_shifts_release = None;
        }
        if !cfg.hotkey_from_args
            && let Some(saved) = prefs.hotkey.as_deref()
        {
            match editing::parse_hotkey(saved) {
                Ok(h) => cfg.router.hotkey = h,
                Err(e) => log::warn!("saved hotkey {saved:?} not used: {e}"),
            }
        }
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("hidcast-ctl").enable_all().build()?;
        let (router, outputs) = Router::new(cfg.router.clone());
        // Until a link is up, a grab auto-releases after the link-down timeout.
        router.set_link_up(false);
        let link: SharedLink = Arc::new(Mutex::new(None));
        let (ctl_tx, ctl_rx) = mpsc::unbounded_channel();
        let (pump_tx, pump_rx) = crossbeam_channel::unbounded();
        let backend_name = deps.backend.as_ref().map(|b| b.name().to_string()).unwrap_or_default();
        let has_backend = deps.backend.is_some();
        let pump = {
            let router = router.clone();
            let link = link.clone();
            let tick = cfg.tick;
            let backend = deps.backend;
            std::thread::Builder::new()
                .name("hidcast-pump".into())
                .spawn(move || pump_loop(router, outputs, backend, link, ctl_tx, pump_rx, tick))?
        };
        let (ui_tx, ui_rx) = mpsc::unbounded_channel();
        let (notice_tx, notice_rx) = mpsc::unbounded_channel();
        let (job_tx, job_rx) = mpsc::unbounded_channel();
        let (link_tx, link_rx) = mpsc::unbounded_channel();
        let init = UiState {
            platform: cfg.platform,
            hotkey_text: banner::hotkey_text(&cfg.router.hotkey, cfg.platform),
            hotkey_short: banner::hotkey_short(&cfg.router.hotkey, cfg.platform),
            hotkey_caps: copy::hotkey_caps(&cfg.router.hotkey, cfg.platform),
            capture: CaptureView { backend: backend_name, ..Default::default() },
            packaged: cfg.packaged,
            ..Default::default()
        };
        let (state_tx, state_rx) = watch::channel(init.clone());
        let (done_tx, done_rx) = oneshot::channel();
        let core = Core {
            hotkey: cfg.router.hotkey.clone(),
            cfg,
            permissions: deps.permissions,
            session_src: deps.session,
            session: SessionState::default(),
            session_return: None,
            radio: deps.radio,
            receivers_src: deps.receivers,
            macro_src: deps.macros,
            router: router.clone(),
            link,
            link_gen: 0,
            link_tx,
            job_tx,
            usb_tx: watch::channel(None).0,
            notice_tx,
            pump_tx,
            has_backend,
            receivers: Vec::new(),
            selected: None,
            scan: HashMap::new(),
            macros: Vec::new(),
            used: HashSet::new(),
            job: None,
            user_release: false,
            auto_released: None,
            ever_active: false,
            local: deps.local,
            detected: Vec::new(),
            detecting: false,
            bundled: HashMap::new(),
            local_task: None,
            release_reason: None,
            app: deps.app,
            prefs,
            usage: usage::Usage::default(),
            ranked_for: None,
            recording_hotkey: false,
            pairing: None,
            s: init,
            state_tx,
        };
        rt.spawn(async move {
            core.run(ui_rx, ctl_rx, link_rx, job_rx).await;
            let _ = done_tx.send(());
        });
        Ok(ControllerHandle {
            tx: ui_tx,
            state: state_rx,
            notices: Mutex::new(Some(notice_rx)),
            done: Some(done_rx),
            pump: Some(pump),
            rt: Some(rt),
            router,
        })
    }
}

// -------------------------------------------------------------------- pump ---

#[allow(clippy::too_many_arguments)]
fn pump_loop(
    router: Arc<Router>,
    outputs: crossbeam_channel::Receiver<Output>,
    mut backend: Option<Box<dyn CaptureBackend>>,
    link: SharedLink,
    ctl: mpsc::UnboundedSender<Ctl>,
    cmds: crossbeam_channel::Receiver<PumpCmd>,
    tick: Duration,
) {
    let mut started = false;
    let handle = |o: Output, backend: &mut Option<Box<dyn CaptureBackend>>| {
        let fwd = |f: &dyn Fn(&LinkHandle)| {
            if let Some(l) = link.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                f(l)
            }
        };
        match o {
            Output::Keyboard(r) => fwd(&|l| l.set_keyboard(r)),
            Output::MouseDirty => fwd(&|l| l.mouse_dirty()),
            Output::Consumer(u) => fwd(&|l| l.set_consumer(u)),
            Output::System(u) => fwd(&|l| l.set_system(u)),
            Output::ReleaseAll => fwd(&|l| l.release_all()),
            Output::Engaged => match backend.as_mut().map_or(Ok(()), |b| b.set_grab(true)) {
                Ok(()) => {
                    // For the receiver's light (blue while controlled).
                    fwd(&|l| l.set_controlling(true));
                    let _ = ctl.send(Ctl::Engaged);
                }
                // Not captured after all: let go and say why, instead of
                // announcing a grab that isn't one.
                Err(e) => {
                    let _ = ctl.send(Ctl::GrabFailed(e.to_string()));
                    router.on_grab_failed();
                }
            },
            Output::Released(r) => {
                if let Some(b) = backend.as_mut() {
                    let _ = b.set_grab(false);
                }
                fwd(&|l| l.set_controlling(false));
                let _ = ctl.send(Ctl::Released(r));
            }
            Output::Command(c) => {
                let _ = ctl.send(Ctl::Command(c));
            }
            Output::CommandLayer(on) => {
                let _ = ctl.send(Ctl::CommandLayer(on));
            }
        }
    };
    let mut last_tick = Instant::now();
    loop {
        crossbeam_channel::select! {
            recv(outputs) -> o => match o {
                Ok(o) => handle(o, &mut backend),
                Err(_) => break,
            },
            recv(cmds) -> c => match c {
                Ok(PumpCmd::StartCapture(reply)) => {
                    let r = match backend.as_mut() {
                        None => Err("no capture backend".to_string()),
                        Some(b) if started => Ok(b.name().to_string()),
                        Some(b) => match b.start(router.clone() as Arc<dyn EventSink>) {
                            Ok(()) => {
                                started = true;
                                Ok(b.name().to_string())
                            }
                            Err(e) => Err(format!("capture backend {} failed to start: {e}", b.name())),
                        },
                    };
                    let _ = reply.send(r);
                }
                Ok(PumpCmd::Quit) | Err(_) => break,
            },
            default(tick) => {}
        }
        if last_tick.elapsed() >= tick {
            router.tick(Instant::now());
            last_tick = Instant::now();
        }
    }
    // Shutdown: release, flush what that produced, unhook.
    router.force_release();
    while let Ok(o) = outputs.try_recv() {
        handle(o, &mut backend);
    }
    if let Some(mut b) = backend {
        let _ = b.set_grab(false);
        if started {
            b.stop();
        }
    }
    if let Some(l) = link.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        l.release_all();
    }
}

// -------------------------------------------------------------- controller ---

enum Job {
    Connector(u64, Result<Box<dyn Connector>, String>),
    ScanDone(Result<Vec<ScanHit>, String>),
    Progress(u64, usize, usize),
    /// Characters typed so far.
    TypeProgress(u64, usize),
    Done(u64, String, Result<(), JobError>),
    /// A soft key or command-layer chord was sent, or not. `true`: the
    /// target was asleep and was woken for it first.
    Chord(Vec<HidKey>, Result<(), JobError>, bool),
    Notice(Notice),
    Error(String),
    Detected(Vec<Detected>),
    LocalStep(u64, local::JobStep),
    LocalDone(u64, Result<String, String>),
    /// What the receiver being paired said about its link, for the opening
    /// of the dialog with this ID.
    PairLink(u64, Option<LinkState>),
    KeyStoreSwitched(Result<usize, String>),
    KeysExported(Result<(usize, String), String>),
    KeysImported(Result<String, String>),
}

/// Why a typing job, macro or chord ended before it was done.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobError {
    /// Stopped by the user, or by a release.
    Cancelled,
    /// The receiver did not confirm that the keys reached the target. It
    /// stays silent when it had to drop them, for example because the target
    /// is asleep (see [`hidcast_proto::msg::HostMsg::Sync`]).
    NotConfirmed,
    /// The target was asleep and did not wake up when asked to.
    DidNotWake,
    Other(String),
}

/// How long a sleeping target gets to wake up before a key that was to
/// follow is given up. A phone is back at once; a computer coming out of
/// sleep takes a few seconds to run its USB ports again.
const WAKE_WAIT: Duration = if cfg!(test) { Duration::from_millis(400) } else { Duration::from_secs(6) };
/// ...and how long after it reports awake before the keys follow.
const WAKE_SETTLE: Duration = if cfg!(test) { Duration::from_millis(20) } else { Duration::from_millis(400) };

impl From<LinkError> for JobError {
    fn from(e: LinkError) -> Self {
        match e {
            // The only thing a chord or typed text waits for with a time
            // limit is the receiver's answer to a Sync.
            LinkError::Timeout(_) => JobError::NotConfirmed,
            e => JobError::Other(e.to_string()),
        }
    }
}

struct RunningJob {
    id: u64,
    name: String,
    cancel: CancellationToken,
    /// Started while input was captured (command layer). A normal release
    /// then cancels it; a job started from the panel while released keeps
    /// running across a user release. Any automatic release cancels both.
    while_captured: bool,
}

/// Lets `Box<dyn Connector>` drive the generic link actor.
pub(crate) struct DynConnector(Box<dyn Connector>);
#[async_trait]
impl Connector for DynConnector {
    async fn connect(&mut self) -> hidcast_link::Result<Connection> {
        self.0.connect().await
    }
    fn session_failed(&mut self) {
        self.0.session_failed()
    }
}

/// "Pair a phone", from [`UiCommand::PairPhone`] to [`UiCommand::EndPairing`].
struct Pairing {
    /// Which opening this is: an answer to an earlier one's question is not
    /// about this one.
    id: u64,
    dev_id: u64,
    /// This computer's link to the receiver was dropped for it, and is
    /// started again when the dialog closes.
    resume: bool,
    /// The receiver has been seen advertising since: nothing was connected
    /// to it then, this computer included. A session it reports after that
    /// is somebody else's.
    seen_free: bool,
    /// A `GET_LINK` is on its way.
    asking: bool,
    /// How many times in a row the receiver gave no answer.
    unanswered: u8,
}

/// A receiver that gave no answer this often in a row is not asked again:
/// its firmware is too old to say what its link does.
const PAIR_ASK_LIMIT: u8 = 4;

struct Core {
    cfg: ControllerConfig,
    hotkey: HotkeyConfig,
    permissions: Arc<dyn Permissions>,
    session_src: Arc<dyn SessionSource>,
    /// What the session source has reported so far.
    session: SessionState,
    /// Why control was returned when the session went away, kept to show
    /// when the user is back: nobody sees a banner on a locked screen.
    session_return: Option<String>,
    radio: Arc<dyn Radio>,
    receivers_src: Arc<dyn ReceiverSource>,
    macro_src: Arc<dyn MacroProvider>,
    router: Arc<Router>,
    link: SharedLink,
    link_gen: u64,
    link_tx: mpsc::UnboundedSender<(u64, LinkEvent)>,
    job_tx: mpsc::UnboundedSender<Job>,
    /// [`UiState::usb`], for a task that waits for the target to wake up.
    usb_tx: watch::Sender<Option<DeviceStatus>>,
    notice_tx: mpsc::UnboundedSender<Notice>,
    pump_tx: crossbeam_channel::Sender<PumpCmd>,
    has_backend: bool,
    receivers: Vec<ReceiverInfo>,
    selected: Option<u64>,
    /// dev_id → RSSI from the last scan.
    scan: HashMap<u64, Option<i16>>,
    macros: Vec<MacroEntry>,
    /// (dev_id, macro) pairs already run (for the first-use confirmation).
    used: HashSet<(u64, String)>,
    job: Option<RunningJob>,
    /// The next `Released` was asked for by the user (Release button).
    user_release: bool,
    auto_released: Option<(String, Instant)>,
    ever_active: bool,
    local: Arc<dyn LocalUsb>,
    detected: Vec<Detected>,
    detecting: bool,
    /// Bundled firmware per board (looked up once).
    bundled: HashMap<String, Option<local::BundledInfo>>,
    /// The running local job: (id, dev_id it is about, its task).
    local_task: Option<(u64, Option<u64>, tokio::task::JoinHandle<()>)>,
    /// The reason for the next `Released`, when the controller forced it.
    release_reason: Option<String>,
    app: Arc<dyn AppStore>,
    prefs: Prefs,
    usage: usage::Usage,
    /// What the "Send keys" row was ranked for: (receiver, soft-key set).
    ranked_for: Option<(Option<u64>, &'static str)>,
    /// Settings is recording a new hotkey: engaging is off.
    recording_hotkey: bool,
    /// The open "Pair a phone" dialog ([`UiState::pairing`] is what it shows).
    pairing: Option<Pairing>,
    s: UiState,
    state_tx: watch::Sender<UiState>,
}

impl Core {
    async fn run(
        mut self,
        mut ui: mpsc::UnboundedReceiver<UiCommand>,
        mut ctl: mpsc::UnboundedReceiver<Ctl>,
        mut link_rx: mpsc::UnboundedReceiver<(u64, LinkEvent)>,
        mut jobs: mpsc::UnboundedReceiver<Job>,
    ) {
        // First, so that the state the session is in at start (the app can
        // be started in a locked one) is known as early as possible.
        let mut session = self.session_src.watch();
        self.startup();
        self.publish();
        let mut tick = tokio::time::interval(self.cfg.tick);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut poll = tokio::time::interval(self.cfg.local_poll);
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut pair = tokio::time::interval(self.cfg.pair_poll);
        pair.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                c = ui.recv() => match c {
                    Some(UiCommand::Quit) | None => break,
                    Some(c) => self.ui(c),
                },
                Some(e) = ctl.recv() => self.ctl(e),
                Some(e) = session.recv() => self.session_event(e),
                Some((g, e)) = link_rx.recv() => if g == self.link_gen { self.link_event(e) },
                Some(j) = jobs.recv() => self.job(j),
                _ = poll.tick() => {
                    self.poll_local();
                    // Notice a permission grant without the user pressing anything.
                    if !self.s.capture.permissions.is_empty() {
                        let now = self.permissions.check();
                        if now.is_empty() {
                            self.s.capture.permissions = now;
                            self.try_start_capture();
                        }
                    }
                }
                _ = pair.tick(), if self.pairing.is_some() => self.poll_pairing(),
                _ = tick.tick() => {}
            }
            self.publish();
        }
        self.quit().await;
    }

    /// The keys are being moved, backed up or loaded: one thing at a time.
    /// (The settings switch their buttons off meanwhile.)
    fn keys_busy(&self) -> bool {
        self.s.key_store.busy || self.s.key_store.backup_busy
    }

    /// A backup or load ended: the settings show the result where it was
    /// started, so it is not a window-wide error.
    fn backup_done(&mut self, r: Result<String, String>) {
        match &r {
            Ok(m) => log::info!("key backup: {m}"),
            Err(e) => log::warn!("key backup: {e}"),
        }
        self.s.key_store.backup_busy = false;
        self.s.key_store.backup_result = Some(r);
    }

    fn notice(&self, text: impl Into<String>) {
        let text = text.into();
        log::info!("{text}");
        let _ = self.notice_tx.send(Notice { warn: false, text });
    }
    fn warn(&mut self, text: impl Into<String>) {
        let text = text.into();
        log::warn!("{text}");
        let _ = self.notice_tx.send(Notice { warn: true, text: text.clone() });
        self.s.last_error = Some(text);
    }

    fn selected_rx(&self) -> Option<&ReceiverInfo> {
        self.selected.and_then(|id| self.receivers.iter().find(|r| r.dev_id == id))
    }

    fn current_link(&self) -> Option<LinkHandle> {
        self.link.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn startup(&mut self) {
        self.usage = self.app.load_usage();
        self.s.prefs = PrefsView {
            hotkey: self.hotkey.to_string(),
            sounds: self.prefs.sounds,
            both_shifts: self.prefs.both_shifts,
            launch_at_login: self.app.launch_at_login(),
            usage_entries: self.usage.entries.len(),
            recording_hotkey: false,
        };
        self.reload_library();
        self.reload_receivers();
        self.selected = match self.cfg.initial {
            Some(id) => Some(id),
            None if self.receivers.len() == 1 => Some(self.receivers[0].dev_id),
            None => None,
        };
        if self.has_backend {
            let p = self.permissions.check();
            let p = if p.is_empty() { p } else { self.permissions.request() };
            self.s.capture.permissions = p;
            self.try_start_capture();
        }
        if self.cfg.autoconnect {
            if let Some(id) = self.selected {
                self.connect(id);
            } else if self.receivers.len() > 1 {
                self.start_scan();
            }
        }
    }

    fn reload_receivers(&mut self) {
        match self.receivers_src.list() {
            Ok(r) => self.receivers = r,
            Err(e) => self.warn(format!("can't read the receiver list: {e}")),
        }
        self.s.key_store = KeyStoreView {
            busy: self.s.key_store.busy,
            backup_busy: self.s.key_store.backup_busy,
            backup_result: self.s.key_store.backup_result.clone(),
            ..self.receivers_src.key_store()
        };
    }

    fn try_start_capture(&mut self) {
        if !self.s.capture.permissions.is_empty() || self.s.capture.running {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        if self.pump_tx.send(PumpCmd::StartCapture(tx)).is_err() {
            return;
        }
        match tokio::task::block_in_place(|| rx.recv_timeout(Duration::from_secs(5))) {
            Ok(Ok(name)) => {
                self.s.capture.running = true;
                self.s.capture.error = None;
                self.notice(format!("capture: {name}"));
            }
            Ok(Err(e)) => {
                self.s.capture.error = Some(e.clone());
                self.warn(e);
            }
            Err(_) => self.warn("capture backend did not start in time"),
        }
        self.s.capture.secure_input = self.permissions.secure_input_active();
        if self.s.capture.secure_input {
            self.notice("warning: Secure Event Input is on (a password field or terminal setting); keys won't be captured");
        }
    }

    fn disconnect_current(&mut self) {
        if self.router.is_grabbed() {
            self.user_release = true;
            self.router.force_release();
        }
        if let Some(j) = self.job.take() {
            j.cancel.cancel();
            // The job no longer counts as running, so its `Job::Done` will
            // not match anything and can't clear its progress: do it here,
            // or the window would show a job that nothing can end.
            self.s.typing = None;
            self.s.macro_progress = None;
        }
        self.link_gen += 1;
        self.router.set_link_up(false);
        let old = self.link.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(l) = old {
            l.release_all();
            tokio::spawn(async move { l.shutdown().await });
        }
        self.s.link_up = false;
        self.s.leds = None;
        self.clear_session_reports();
        self.s.connect_attempt = 0;
        self.s.link_detail = None;
        self.s.link_stopped = false;
        self.ever_active = false;
    }

    /// Forget what the last session reported (signal, target OS, the
    /// target's USB state): the next session reports them again, and until
    /// then they are not known. In particular a "target asleep" from before
    /// a reconnect must not keep jobs from starting.
    fn clear_session_reports(&mut self) {
        self.s.rssi = None;
        self.s.rssi_live = false;
        self.s.target_os = None;
        self.s.usb = None;
        self.s.can_wake = false;
        self.usb_tx.send_replace(None);
    }

    fn connect(&mut self, dev_id: u64) {
        self.disconnect_current();
        self.selected = Some(dev_id);
        let Some(rx) = self.selected_rx().cloned() else {
            self.warn(format!("unknown receiver {dev_id:016x}"));
            return;
        };
        self.macros = match self.macro_src.for_target(&rx) {
            Ok(m) => m,
            Err(e) => {
                self.warn(format!("macros: {e}"));
                Vec::new()
            }
        };
        let g = self.link_gen;
        let radio = self.radio.clone();
        let jobs = self.job_tx.clone();
        tokio::spawn(async move {
            let r = radio.connector(&rx).await;
            let _ = jobs.send(Job::Connector(g, r));
        });
    }

    fn start_link(&mut self, connector: Box<dyn Connector>) {
        let Some(rx) = self.selected_rx().cloned() else { return };
        let mut lc = LinkConfig::new(rx.dev_id, rx.psk);
        lc.key_delay = self.cfg.key_delay;
        if let Some(t) = &self.cfg.link_tweak {
            t(&mut lc);
        }
        let mouse: Arc<dyn MouseSource> = Arc::new(self.router.mouse());
        let (handle, mut events) = Link::spawn(DynConnector(connector), lc, Some(mouse));
        // A link started while in control (another receiver chosen, say).
        handle.set_controlling(self.router.is_grabbed());
        *self.link.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        let g = self.link_gen;
        let tx = self.link_tx.clone();
        tokio::spawn(async move {
            while let Some(e) = events.recv().await {
                if tx.send((g, e)).is_err() {
                    break;
                }
            }
        });
    }

    fn start_scan(&mut self) {
        if self.s.scanning {
            return;
        }
        self.s.scanning = true;
        let known: Vec<_> = self.receivers.iter().map(|r| (r.dev_id, r.psk)).collect();
        let radio = self.radio.clone();
        let jobs = self.job_tx.clone();
        tokio::spawn(async move {
            let r = radio.scan(&known, Duration::from_secs(4)).await;
            let _ = jobs.send(Job::ScanDone(r));
        });
    }

    // ------------------------------------------------------------ events ---

    fn link_event(&mut self, e: LinkEvent) {
        let name = self.s.target.clone().unwrap_or_default();
        match e {
            LinkEvent::Connecting { attempt } => {
                self.s.connect_attempt = attempt;
                if attempt == 1 {
                    self.notice(format!("[link] connecting to {name:?}..."));
                } else {
                    log::info!("[link] connect attempt {attempt}");
                }
            }
            LinkEvent::Active => {
                self.router.set_link_up(true);
                self.s.link_up = true;
                self.s.link_detail = None;
                self.s.link_refused = false;
                self.ever_active = true;
                self.notice(format!("[link] connected to {name:?}"));
            }
            LinkEvent::Disconnected(why) => {
                self.router.set_link_up(false);
                let was_up = self.s.link_up;
                self.s.link_up = false;
                self.clear_session_reports();
                self.s.link_detail = Some(why.to_string());
                self.s.link_refused = matches!(
                    why,
                    DisconnectReason::Rejected(hidcast_proto::msg::RejectReason::UnknownDevice | hidcast_proto::msg::RejectReason::NotProvisioned)
                );
                if was_up || why.is_fatal() {
                    self.notice(format!("[link] disconnected: {why}"));
                } else {
                    log::info!("[link] {why}");
                }
                if why.is_fatal() && why != DisconnectReason::Shutdown {
                    self.warn(format!("{name}: {why}"));
                }
            }
            LinkEvent::Leds(v) => {
                if self.s.leds != Some(v) {
                    self.notice(format!("[target] {}", leds_text(v)));
                }
                self.s.leds = Some(v);
            }
            LinkEvent::Status(st) => {
                if self.s.usb != Some(st) {
                    log::info!("[target] {st:?}");
                }
                self.s.usb = Some(st);
                self.usb_tx.send_replace(Some(st));
            }
            LinkEvent::CanWake(on) => self.s.can_wake = on,
            LinkEvent::LinkQuality(rssi) => {
                // Only meaningful for the session it was measured on.
                if self.s.link_up {
                    self.s.rssi = Some(rssi);
                    self.s.rssi_live = true;
                }
            }
            LinkEvent::SyncAck(_) => {}
            LinkEvent::TargetOs(os) => {
                if self.s.target_os != Some(os) {
                    log::info!("[target] OS: {os:?}");
                }
                self.s.target_os = Some(os);
            }
            LinkEvent::Error(e) => self.notice(format!("[link] error: {e}")),
            LinkEvent::Stopped => {
                self.router.set_link_up(false);
                self.s.link_up = false;
                self.clear_session_reports();
                self.s.link_stopped = true;
                if self.s.link_detail.is_none() {
                    self.s.link_detail = Some("link stopped".into());
                }
            }
        }
    }

    fn ctl(&mut self, e: Ctl) {
        let name = self.s.target.clone().unwrap_or_default();
        match e {
            Ctl::Engaged => {
                self.auto_released = None;
                self.notice(format!("== GRABBED: input goes to {name:?} =="));
                if !self.s.link_up {
                    self.notice("   (link is down: input is dropped; releasing in 2 s unless it reconnects)");
                }
            }
            Ctl::Released(r) => {
                let (why, auto) = capture_ext::release_reason(r);
                let forced_why = self.release_reason.take().filter(|_| r == ReleaseReason::Forced);
                let (why, auto) = if let Some(w) = forced_why {
                    self.user_release = false;
                    (w, true)
                } else if std::mem::take(&mut self.user_release) && !auto_by_nature(r) {
                    ("released from the app".to_string(), false)
                } else {
                    (why, auto)
                };
                if auto {
                    self.auto_released = Some((why.clone(), Instant::now() + self.cfg.auto_release_banner));
                }
                self.notice(format!("== RELEASED ({why}): input stays on this computer =="));
                // Both Shift keys stop everything, as every automatic release does.
                if let Some(j) = &self.job
                    && (auto || j.while_captured || r == ReleaseReason::BothShifts)
                {
                    self.notice(format!("[macro] {}: cancelled by the release", j.name));
                    self.cancel_job();
                }
            }
            Ctl::CommandLayer(true) => {
                let os = self.s.effective_os;
                let (del, lock) = (hidcast_macros::del_key(os), hidcast_macros::lock_key(os));
                self.notice(format!(
                    "[cmd] command layer: Esc/hotkey release, Del = {}, L = {} ({}){}",
                    del.label,
                    lock.label,
                    hidcast_macros::chord_name(&lock.keys),
                    if self.cfg.macro_keys { ", 1-9 macros" } else { "" }
                ))
            }
            Ctl::CommandLayer(false) => {}
            // In the target's terms.
            Ctl::Command(Command::SendChord(keys)) => {
                let keys = target::command_chord(self.s.effective_os, keys);
                self.record_use(&keys);
                self.send_chord(keys)
            }
            // Nothing here could confirm the macro, so it must not be left
            // waiting for a confirmation either.
            Ctl::Command(Command::RunMacro(n)) if !self.cfg.macro_keys => self.notice(format!(
                "[cmd] {n}: macros don't run in terminal mode. Release, quit with Ctrl+C, then run: hidcast send --macro {n}"
            )),
            Ctl::Command(Command::RunMacro(n)) => {
                let found = self.visible_macros().find(|m| m.slot == Some(n)).cloned();
                match found {
                    None => self.notice(format!("[cmd] macro {n}: none configured for this target")),
                    Some(m) => {
                        let name = m.name.clone();
                        if self.needs_confirm(&m) {
                            self.notice(format!("[cmd] macro {n} ({name}) needs confirmation in the HIDCast window"));
                            self.s.confirm_request = Some(name);
                        } else {
                            self.run_macro(&name);
                        }
                    }
                }
            }
            Ctl::Command(Command::Cancel) => {
                if let Some(j) = &self.job {
                    self.notice(format!("[cmd] cancelling {}", j.name));
                    self.cancel_job();
                }
            }
            Ctl::GrabFailed(e) => self.warn(format!("Could not take over the keyboard and mouse: {e}")),
        }
    }

    /// The OS session changed (see [`session`]). This records it and says
    /// so; returning control and refusing to take it is done by
    /// [`Core::refresh_local`], on the publish that follows every event.
    ///
    /// What happens to a running macro or "Type text":
    /// - Started while captured: it ends with the forced release, as on any
    ///   automatic release.
    /// - Started from the window while released: a screen lock or a session
    ///   switch does not stop it. It sends a fixed text the user chose and
    ///   takes nothing from this computer's keyboard, and the screen locking
    ///   by itself halfway through a long text is the expected case (nobody
    ///   touches this keyboard meanwhile), not a reason to cut the text off.
    /// - Sleep stops it either way: the link is about to drop, and stopping
    ///   now releases its keys on the target while that can still be sent.
    fn session_event(&mut self, e: SessionEvent) {
        let before = self.session.away();
        self.session.apply(e);
        let after = self.session.away();
        log::info!("[session] {e:?}");
        if e == SessionEvent::PreparingForSleep
            && let Some(j) = &self.job
        {
            self.notice(format!("[macro] {}: cancelled, this computer is going to sleep", j.name));
            self.cancel_job();
        }
        match (before, after) {
            (_, Some(a)) if before != after => self.notice(format!("[session] {}", copy::session_blocked(a, self.cfg.platform))),
            (Some(_), None) => {
                self.notice("[session] this computer is in use again");
                if let Some(why) = self.session_return.take() {
                    self.auto_released = Some((why, Instant::now() + self.cfg.auto_release_banner));
                }
            }
            _ => {}
        }
    }

    fn job(&mut self, j: Job) {
        match j {
            Job::Connector(g, r) if g == self.link_gen => match r {
                Ok(c) => self.start_link(c),
                Err(e) => {
                    self.s.link_detail = Some(e.clone());
                    self.warn(e);
                }
            },
            Job::Connector(..) => {}
            Job::ScanDone(r) => {
                self.s.scanning = false;
                match r {
                    Ok(hits) => {
                        self.scan.clear();
                        self.s.others_in_range.clear();
                        for h in hits {
                            match h.dev_id {
                                Some(id) => {
                                    self.scan.insert(id, h.rssi);
                                }
                                None => self.s.others_in_range.push(h.label),
                            }
                        }
                        self.notice(format!("[scan] {} of your receivers in range", self.scan.len()));
                        // Nothing chosen yet (several are saved): one answer
                        // is the choice. More than one is left to the user.
                        if self.cfg.autoconnect
                            && self.selected.is_none()
                            && let Some(id) = only_in_range(&self.receivers, &self.scan)
                        {
                            self.connect(id);
                        }
                    }
                    Err(e) => self.warn(format!("scan failed: {e}")),
                }
            }
            Job::Progress(id, done, total) => {
                if let (Some(j), Some(p)) = (&self.job, self.s.macro_progress.as_mut())
                    && j.id == id
                {
                    p.done = done;
                    p.total = total;
                }
            }
            Job::TypeProgress(id, done) => {
                if let (Some(j), Some(p)) = (&self.job, self.s.typing.as_mut())
                    && j.id == id
                {
                    p.done = done;
                }
            }
            Job::Done(id, name, r) => {
                if self.job.as_ref().is_some_and(|j| j.id == id) {
                    self.job = None;
                    self.s.macro_progress = None;
                    self.s.typing = None;
                }
                match r {
                    Ok(()) => self.notice(format!("[macro] {name}: done")),
                    Err(JobError::Cancelled) => self.notice(format!("[macro] {name}: cancelled")),
                    Err(JobError::NotConfirmed | JobError::DidNotWake) => self.warn(format!("{name} stopped. {}", copy::not_delivered(self.s.usb))),
                    Err(JobError::Other(e)) => self.warn(format!("{name} failed: {e}")),
                }
            }
            Job::Chord(keys, r, woken) => {
                let name = copy::sent_keys_name(&keys, self.s.effective_os);
                match r {
                    Ok(()) => self.notice(format!("[cmd] sent {keys:?}")),
                    Err(JobError::DidNotWake) => self.warn(format!("{name} was not sent. {}", copy::DID_NOT_WAKE)),
                    // Awake, but not taking keys yet: a computer needs a
                    // moment after its USB ports are back.
                    Err(JobError::NotConfirmed) if woken => self.warn(copy::just_woke(&name)),
                    Err(JobError::NotConfirmed) => self.warn(copy::keys_unconfirmed(&name, self.s.usb)),
                    Err(JobError::Cancelled) => {}
                    Err(JobError::Other(e)) => self.warn(format!("chord failed: {e}")),
                }
            }
            Job::Notice(n) => {
                let _ = self.notice_tx.send(n);
            }
            Job::Error(e) => self.warn(e),
            Job::Detected(d) => {
                self.detecting = false;
                // Ignore polls that finished after a job started.
                if self.local_task.is_none() {
                    if d != self.detected {
                        log::info!("[usb] {d:?}");
                    }
                    self.detected = d;
                }
            }
            Job::LocalStep(id, st) => {
                if self.local_task.as_ref().is_some_and(|t| t.0 == id)
                    && let Some(j) = self.s.local_job.as_mut()
                {
                    match st {
                        local::JobStep::Step(t) => {
                            log::info!("[receiver] {t}");
                            j.step = t;
                            j.percent = None;
                        }
                        local::JobStep::Fraction(f) => j.percent = Some((f.clamp(0., 1.) * 100.).round() as u8),
                    }
                }
            }
            Job::LocalDone(id, r) => {
                if self.local_task.as_ref().is_some_and(|t| t.0 == id) {
                    let task_dev_id = self.local_task.take().and_then(|t| t.1);
                    let set_up = r.is_ok() && self.s.local_job.as_ref().is_some_and(|j| j.kind != LocalJobKind::Update);
                    let before: HashSet<u64> = self.receivers.iter().map(|r| r.dev_id).collect();
                    match &r {
                        Ok(m) => self.notice(format!("[receiver] {m}")),
                        Err(e) => log::warn!("[receiver] {e}"),
                    }
                    if let Some(j) = self.s.local_job.as_mut() {
                        j.percent = None;
                        j.outcome = Some(r);
                        j.finished = Some(Instant::now());
                    }
                    // New key, new firmware: re-read, and reconnect the target.
                    self.reload_receivers();
                    self.detected.clear();
                    self.poll_local();
                    // A receiver just set up (or given a new key) is the one
                    // to use next: its key is known from the start, a new
                    // one's is the entry the setup added.
                    // (In update mode the ID it had is known too, and is
                    // gone from the list once it has a new key.)
                    let saved = |id: &u64| self.receivers.iter().any(|r| r.dev_id == *id);
                    let written = task_dev_id.filter(saved).or_else(|| only_new(&before, &self.receivers));
                    if set_up && let Some(id) = written.filter(saved) {
                        self.connect(id);
                    } else if let Some(id) = self.selected {
                        if self.receivers.iter().any(|r| r.dev_id == id) {
                            self.connect(id);
                        } else {
                            self.disconnect_current();
                            self.selected = None;
                        }
                    } else if self.receivers.len() == 1 {
                        self.connect(self.receivers[0].dev_id);
                    }
                }
            }
            Job::PairLink(id, link) => self.pair_link(id, link),
            Job::KeyStoreSwitched(r) => {
                self.s.key_store.busy = false;
                match r {
                    Ok(n) => self.notice(format!("moved {n} key(s)")),
                    Err(e) => self.warn(format!("Keys not moved: {e}")),
                }
                self.reload_receivers();
            }
            Job::KeysExported(r) => {
                let r = r.map(|(n, file)| format!("Saved {} to “{file}”.", if n == 1 { "1 receiver".to_string() } else { format!("{n} receivers") }));
                self.backup_done(r.map_err(|e| format!("Not saved: {e}.")));
            }
            Job::KeysImported(r) => {
                self.backup_done(r.map_err(|e| format!("Not loaded: {e}.")));
                self.reload_receivers();
            }
        }
    }

    fn ui(&mut self, c: UiCommand) {
        match c {
            UiCommand::Capture => {
                if let Some(why) = self.s.control_blocked.clone() {
                    self.warn(why);
                } else if !self.s.capture.running {
                    self.warn("input capture isn't running (see permissions)");
                } else if self.selected.is_none() {
                    self.warn("choose a receiver first");
                } else if !capture_ext::engage(&self.router, &self.hotkey) {
                    self.warn("could not start capture");
                }
            }
            UiCommand::Release => {
                if self.router.mode() != Mode::Released {
                    self.user_release = true;
                    self.router.force_release();
                }
            }
            UiCommand::SelectReceiver(id) => {
                if self.selected != Some(id) || self.current_link().is_none() {
                    self.connect(id);
                }
            }
            UiCommand::SendSoftKey(keys) => {
                self.record_use(&keys);
                self.send_chord(keys)
            }
            UiCommand::RunMacro(name) => {
                if self.s.confirm_request.as_deref() == Some(name.as_str()) {
                    self.s.confirm_request = None;
                }
                self.run_macro(&name)
            }
            UiCommand::CancelMacro => self.cancel_job(),
            UiCommand::TypeText { text, options, skip_unsupported } => self.type_text(text, options, skip_unsupported),
            UiCommand::SetTypeOptions { dev_id, options } => match self.receivers_src.set_typing(dev_id, options) {
                Ok(()) => self.reload_receivers(),
                Err(e) => self.warn(format!("Could not save the typing options: {e}")),
            },
            UiCommand::SetLayout { dev_id, layout } => match self.receivers_src.set_layout(dev_id, layout) {
                Ok(()) => self.reload_receivers(),
                Err(e) => self.warn(format!("Could not set the layout: {e}")),
            },
            UiCommand::SetHotkey(text) => self.set_hotkey(&text),
            UiCommand::RecordingHotkey(on) => {
                self.recording_hotkey = on;
                self.s.prefs.recording_hotkey = on;
            }
            UiCommand::SetSounds(on) => {
                self.prefs.sounds = on;
                self.s.prefs.sounds = on;
                self.save_prefs();
            }
            UiCommand::SetBothShifts(on) => {
                self.prefs.both_shifts = on;
                self.s.prefs.both_shifts = on;
                self.router.set_both_shifts_release(on.then_some(hidcast_capture::BOTH_SHIFTS_HOLD));
                self.save_prefs();
            }
            UiCommand::SetLaunchAtLogin(on) => {
                if let Err(e) = self.app.set_launch_at_login(on) {
                    self.warn(format!("Could not change “Open at login”: {e}"));
                }
                self.s.prefs.launch_at_login = self.app.launch_at_login();
            }
            UiCommand::ResetUsage => {
                self.usage = usage::Usage::default();
                if let Err(e) = self.app.save_usage(&self.usage) {
                    self.warn(format!("Could not reset the key history: {e}"));
                }
                self.s.prefs.usage_entries = 0;
                self.ranked_for = None;
            }
            UiCommand::ReloadMacros => self.reload_library(),
            UiCommand::SaveMacros(set) => match self.macro_src.save_library(&set) {
                Ok(()) => {
                    self.notice(format!("[macro] saved {} macro(s)", set.macros.len()));
                    self.s.macros_saved = self.s.macros_saved.wrapping_add(1);
                    self.reload_library();
                    self.reload_target_macros();
                }
                Err(e) => self.warn(format!("Macros not saved: {e}")),
            },
            UiCommand::TestMacro(m) => {
                let e = MacroEntry::new(m);
                self.run_entry(e);
            }
            UiCommand::Identify => match self.current_link() {
                Some(l) if l.is_active() => {
                    l.identify();
                    self.notice("Identify sent: the receiver's LED should blink.");
                }
                _ => self.warn("not connected"),
            },
            UiCommand::Rescan => {
                self.reload_receivers();
                self.start_scan();
            }
            UiCommand::RecheckPermissions => {
                self.s.capture.permissions = self.permissions.check();
                self.try_start_capture();
            }
            UiCommand::RequestPermissions => {
                self.s.capture.permissions = self.permissions.request();
                self.try_start_capture();
            }
            UiCommand::DismissConfirm => self.s.confirm_request = None,
            UiCommand::ClearError => self.s.last_error = None,
            UiCommand::SetUpLocal { name, layout } => self.start_local_job(LocalJobKind::SetUp, name, layout),
            UiCommand::AdoptLocal { name, layout } => self.start_local_job(LocalJobKind::Adopt, name, layout),
            UiCommand::UpdateLocal => self.start_local_job(LocalJobKind::Update, String::new(), Layout::default()),
            UiCommand::IdentifyLocal => {
                if let Some(d) = self.s.local_device.as_ref().filter(|d| d.is_running()) {
                    let (usb, serial, jobs) = (self.local.clone(), d.serial.clone(), self.job_tx.clone());
                    tokio::task::spawn_blocking(move || {
                        let j = match usb.identify(serial.as_deref()) {
                            Ok(()) => Job::Notice(Notice { warn: false, text: "Identify sent: the receiver's light should blink.".into() }),
                            Err(e) => Job::Error(format!("Identify failed: {e}")),
                        };
                        let _ = jobs.send(j);
                    });
                }
            }
            UiCommand::RenameLocal(name) => {
                if let Some(id) = self.local_known_id() {
                    let name = name.trim().to_string();
                    let r = if name.is_empty() {
                        Err("the name must not be empty".to_string())
                    } else if self.receivers.iter().any(|r| r.name == name && r.dev_id != id) {
                        Err(format!("a receiver called {name:?} already exists"))
                    } else {
                        self.receivers_src.rename(id, &name)
                    };
                    match r {
                        Ok(()) => self.reload_receivers(),
                        Err(e) => self.warn(format!("Rename failed: {e}")),
                    }
                }
            }
            UiCommand::SetLocalLayout(l) => {
                if let Some(id) = self.local_known_id() {
                    match self.receivers_src.set_layout(id, l) {
                        Ok(()) => self.reload_receivers(),
                        Err(e) => self.warn(format!("Could not set the layout: {e}")),
                    }
                }
            }
            UiCommand::ForgetLocal => {
                if let Some(id) = self.local_known_id() {
                    self.forget(id);
                }
            }
            UiCommand::ForgetReceiver(id) => {
                // A setup or update holds on to keys (the one it replaces,
                // the one it writes) until it knows which the receiver has.
                if self.local_task.is_some() {
                    self.warn("Wait until the receiver setup or update is done, then forget it.");
                } else if !self.receivers.iter().any(|r| r.dev_id == id) {
                    self.warn("That receiver is not saved on this computer any more.");
                } else {
                    self.forget(id);
                }
            }
            UiCommand::DismissLocalJob => {
                if self.s.local_job.as_ref().is_some_and(|j| !j.running()) {
                    self.s.local_job = None;
                }
            }
            UiCommand::SetKeyStore(to) => {
                if self.s.key_store.busy || self.s.key_store.backup_busy || self.s.key_store.backend == Some(to) {
                    return;
                }
                if !self.s.key_store.switchable {
                    self.warn("Where keys are kept can't be changed in this mode.");
                    return;
                }
                self.s.key_store.busy = true;
                let (src, jobs) = (self.receivers_src.clone(), self.job_tx.clone());
                tokio::task::spawn_blocking(move || {
                    let _ = jobs.send(Job::KeyStoreSwitched(src.set_key_store(to)));
                });
            }
            UiCommand::ExportKeys { path, password } => {
                if self.keys_busy() {
                    return;
                }
                self.s.key_store.backup_busy = true;
                self.s.key_store.backup_result = None;
                let (src, jobs) = (self.receivers_src.clone(), self.job_tx.clone());
                tokio::task::spawn_blocking(move || {
                    let file = path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
                    let _ = jobs.send(Job::KeysExported(src.export_keys(&path, &password.0).map(|n| (n, file))));
                });
            }
            UiCommand::ImportKeys { path, password } => {
                if self.keys_busy() {
                    return;
                }
                self.s.key_store.backup_busy = true;
                self.s.key_store.backup_result = None;
                let (src, jobs) = (self.receivers_src.clone(), self.job_tx.clone());
                tokio::task::spawn_blocking(move || {
                    let _ = jobs.send(Job::KeysImported(src.import_keys(&path, &password.0)));
                });
            }
            UiCommand::SetTargetOs { dev_id, os } => match self.receivers_src.set_target_os(dev_id, os) {
                Ok(()) => self.reload_receivers(),
                Err(e) => self.warn(format!("Could not set the target computer: {e}")),
            },
            UiCommand::PairPhone(id) => self.start_pairing(id),
            UiCommand::EndPairing => self.end_pairing(),
            UiCommand::Quit => {}
        }
    }

    // ------------------------------------------------------ pair a phone ---

    /// Show an invite for receiver `id`, and let go of that receiver until
    /// the dialog closes.
    ///
    /// A receiver takes one Bluetooth connection at a time. While this
    /// computer holds it (a receiver that was just set up here is connected
    /// to at once), a phone that scans the invite finds nothing to connect
    /// to. So the link goes for as long as the invite is shown, and comes
    /// back with [`Core::end_pairing`].
    fn start_pairing(&mut self, id: u64) {
        self.end_pairing();
        // A setup or update drops and restarts the link itself, and may be
        // about to change the very key an invite would carry.
        if self.local_task.is_some() {
            self.warn("Wait until the receiver setup or update is done, then pair the phone.");
            return;
        }
        let Some(r) = self.receivers.iter().find(|r| r.dev_id == id).cloned() else {
            self.warn("That receiver is no longer saved on this computer.");
            return;
        };
        let invite = InviteText(hidcast_core::pairing::create_invite(r.dev_id, &r.psk, &r.name));
        let paused = self.selected == Some(id);
        if paused {
            self.disconnect_current();
            self.notice(format!("[pair] disconnected from {:?} while its pairing QR code is shown", r.name));
        }
        self.pairing = Some(Pairing { id: rand_id(), dev_id: id, resume: paused, seen_free: false, asking: false, unanswered: 0 });
        self.s.pairing = Some(PairingView { dev_id: id, name: r.name, invite: Some(invite), link_paused: paused, connected: false });
    }

    /// The dialog closed (or something else needs the receiver): forget the
    /// invite, and connect again if the link was dropped for it.
    fn end_pairing(&mut self) {
        self.s.pairing = None;
        let Some(p) = self.pairing.take() else { return };
        // Still the receiver in use, and still saved here.
        if p.resume && self.selected == Some(p.dev_id) && self.receivers.iter().any(|r| r.dev_id == p.dev_id) {
            // The time without a link was asked for: it is no part of how
            // long the receiver has been searched for.
            self.s.searching_since = None;
            self.connect(p.dev_id);
        }
    }

    /// Ask the receiver being paired what its link does. Only the receiver
    /// can tell that a phone connected, and it can only be asked over USB:
    /// so this works when it is plugged into this computer, which is where
    /// a receiver is when it has just been set up.
    fn poll_pairing(&mut self) {
        let Some(p) = self.pairing.as_mut() else { return };
        if p.asking || p.unanswered >= PAIR_ASK_LIMIT || self.s.pairing.as_ref().is_none_or(|v| v.connected) {
            return;
        }
        let serial = self.detected.iter().find_map(|d| match d {
            Detected::Running { serial, info: Ok(i) } if i.dev_id == Some(p.dev_id) => Some(serial.clone()),
            _ => None,
        });
        let Some(serial) = serial else { return };
        p.asking = true;
        let (usb, jobs, id) = (self.local.clone(), self.job_tx.clone(), p.id);
        tokio::task::spawn_blocking(move || {
            let _ = jobs.send(Job::PairLink(id, usb.link_state(serial.as_deref())));
        });
    }

    /// The receiver's answer. A session counts as the phone's only after
    /// the receiver was seen with nothing connected: until then it may
    /// still be this computer's own, on its way out.
    fn pair_link(&mut self, id: u64, link: Option<LinkState>) {
        let Some(p) = self.pairing.as_mut().filter(|p| p.id == id) else { return };
        p.asking = false;
        let Some(link) = link else {
            p.unanswered += 1;
            return;
        };
        p.unanswered = 0;
        match link {
            LinkState::Advertising => p.seen_free = true,
            LinkState::SessionActive if p.seen_free => {
                if let Some(v) = self.s.pairing.as_mut() {
                    v.connected = true;
                    v.invite = None;
                    let name = v.name.clone();
                    self.notice(format!("[pair] a phone connected to {name:?}"));
                }
            }
            LinkState::SessionActive | LinkState::Connected | LinkState::Idle => {}
        }
    }

    /// The macros offered for the target's effective OS.
    fn visible_macros(&self) -> impl Iterator<Item = &MacroEntry> {
        let os = self.s.effective_os;
        self.macros.iter().filter(move |m| m.applies_to_os(os))
    }

    /// Recompute the OS the app acts on: the selected receiver's setting,
    /// else what it detected.
    fn sync_target_os(&mut self) {
        let os_override = self.selected_rx().and_then(|r| r.os_override);
        self.s.os_override = os_override;
        self.s.effective_os = target::effective_os(os_override, self.s.target_os);
    }

    /// Delete receiver `id`'s key and settings from this computer, and stop
    /// using it if it is the selected one.
    fn forget(&mut self, id: u64) {
        match self.receivers_src.forget(id) {
            Ok(()) => {
                if self.selected == Some(id) {
                    self.disconnect_current();
                    self.selected = None;
                }
                self.reload_receivers();
            }
            Err(e) => self.warn(format!("Forget failed: {e}")),
        }
    }

    /// Cancel the running macro/typing job: it stops at once.
    ///
    /// Nothing is released from here. The job's own end does that: the link
    /// lets go of whatever an unfinished job still held on the target and
    /// then holds again what the user holds (captured input). A
    /// release-all from here would make the link forget those keys, and a
    /// modifier held down across the cancel would be up on the target.
    /// Releases that must let go of everything (the hotkey, both Shift
    /// keys, a lost link) are the router's, and reach the link directly.
    fn cancel_job(&mut self) {
        if let Some(j) = &self.job {
            j.cancel.cancel();
        }
    }

    fn needs_confirm(&self, m: &MacroEntry) -> bool {
        m.confirm || self.selected.is_none_or(|id| !self.used.contains(&(id, m.name.clone())))
    }

    fn active_link(&mut self) -> Option<LinkHandle> {
        match self.current_link() {
            Some(l) if l.is_active() => Some(l),
            _ => {
                self.warn("not connected to the receiver");
                None
            }
        }
    }

    fn send_chord(&mut self, keys: Vec<HidKey>) {
        let Some(l) = self.active_link() else { return };
        // A target the receiver can't reach gets nothing: say so at once
        // instead of a second later, when the receiver has not confirmed.
        if let Some(why) = copy::send_blocked(&self.s) {
            let name = copy::sent_keys_name(&keys, self.s.effective_os);
            self.warn(format!("{name} was not sent. {why}"));
            return;
        }
        // Asleep, and the receiver can wake it: wake it first, as the first
        // key on its own keyboard would, then send.
        let wake = copy::asleep(self.s.usb);
        let mut usb = self.usb_tx.subscribe();
        let jobs = self.job_tx.clone();
        tokio::spawn(async move {
            if wake {
                l.wake();
                let awake = usb.wait_for(|u| u.is_some_and(|u| u.usb_configured && !u.usb_suspended));
                if !matches!(tokio::time::timeout(WAKE_WAIT, awake).await, Ok(Ok(_))) {
                    let _ = jobs.send(Job::Chord(keys, Err(JobError::DidNotWake), true));
                    return;
                }
                tokio::time::sleep(WAKE_SETTLE).await;
            }
            let r = l.send_chord(&keys).await.map_err(JobError::from);
            let _ = jobs.send(Job::Chord(keys, r, wake));
        });
    }

    fn begin_job(&mut self, name: &str, typing: Option<TypingProgress>) -> Option<(u64, CancellationToken, LinkHandle)> {
        if let Some(j) = &self.job {
            let busy = j.name.clone();
            self.warn(format!("{busy} is still running (cancel it first)"));
            return None;
        }
        let l = self.active_link()?;
        // The receiver drops keys for a target that is asleep or not there,
        // and the job would fail at its first key a second later. Only what
        // the receiver reported in this session counts; no report, no refusal.
        if let Some(why) = copy::target_unreachable(self.s.usb) {
            // Text or a macro is not sent into a computer that is only just
            // waking up (it would land in whatever comes up first, a
            // password field for example). Waking it is all this does.
            if copy::send_blocked(&self.s).is_none() {
                l.wake();
                self.warn(format!("Nothing was sent. {}", copy::WAKING));
            } else {
                self.warn(format!("Nothing was sent. {why}"));
            }
            return None;
        }
        let id = rand_id();
        let cancel = CancellationToken::new();
        let while_captured = self.router.mode() != Mode::Released;
        self.job = Some(RunningJob { id, name: name.to_string(), cancel: cancel.clone(), while_captured });
        if typing.is_some() {
            self.s.typing = typing;
        } else {
            self.s.macro_progress = Some(MacroProgress { name: name.to_string(), done: 0, total: 0 });
        }
        Some((id, cancel, l))
    }

    fn run_macro(&mut self, name: &str) {
        let Some(m) = self.visible_macros().find(|m| m.name == name).cloned() else {
            self.warn(format!("no macro called {name:?} for this target"));
            return;
        };
        self.run_entry(m);
    }

    fn run_entry(&mut self, m: MacroEntry) {
        let name = m.name.clone();
        let name = name.as_str();
        let Some(rx) = self.selected_rx().cloned() else { return };
        let Some((id, cancel, l)) = self.begin_job(name, None) else { return };
        self.used.insert((rx.dev_id, m.name.clone()));
        let jobs = self.job_tx.clone();
        let key_delay = self.cfg.key_delay;
        self.notice(format!("[macro] running {name}"));
        tokio::spawn(async move {
            let pj = jobs.clone();
            let r = macros::run(&l, &m, rx.layout, key_delay, &cancel, move |d, t| {
                let _ = pj.send(Job::Progress(id, d, t));
            })
            .await;
            let _ = jobs.send(Job::Done(id, m.name.clone(), r));
        });
    }

    fn type_text(&mut self, text: String, options: TypeOptions, skip_unsupported: bool) {
        let Some(rx) = self.selected_rx().cloned() else {
            self.warn("choose a receiver first");
            return;
        };
        let plan = match typing::plan(&text, rx.layout, &options, skip_unsupported) {
            Ok(p) => p,
            Err(e) => {
                self.warn(e);
                return;
            }
        };
        let total = typing::plan_chars(&plan);
        if total == 0 {
            self.warn("There is nothing to type.");
            return;
        }
        let name = "Type text";
        let progress = TypingProgress { done: 0, total, started: Instant::now(), options };
        let Some((id, cancel, l)) = self.begin_job(name, Some(progress)) else { return };
        self.notice(format!("[type] {total} characters with the {} layout", rx.layout.name()));
        let jobs = self.job_tx.clone();
        tokio::spawn(async move {
            let pj = jobs.clone();
            let r = typing::run(&l, &plan, rx.layout, options.speed.key_delay(), &cancel, move |d| {
                let _ = pj.send(Job::TypeProgress(id, d));
            })
            .await;
            let _ = jobs.send(Job::Done(id, name.to_string(), r));
        });
    }

    // ------------------------------------------------------- preferences ---

    fn save_prefs(&mut self) {
        if let Err(e) = self.app.save_prefs(&self.prefs) {
            self.warn(format!("Could not save the settings: {e}"));
        }
    }

    fn set_hotkey(&mut self, text: &str) {
        let h = match editing::parse_hotkey(text) {
            Ok(h) => h,
            Err(e) => {
                self.warn(e);
                return;
            }
        };
        self.router.set_hotkey(h.clone());
        let p = self.cfg.platform;
        self.s.hotkey_text = banner::hotkey_text(&h, p);
        self.s.hotkey_short = banner::hotkey_short(&h, p);
        self.s.hotkey_caps = copy::hotkey_caps(&h, p);
        self.s.prefs.hotkey = h.to_string();
        self.prefs.hotkey = Some(h.to_string());
        self.notice(format!("hotkey: {h}"));
        self.hotkey = h;
        self.save_prefs();
    }

    /// One use of a soft key or a command-layer chord.
    fn record_use(&mut self, keys: &[HidKey]) {
        self.usage.record(self.s.effective_os, keys, usage::now_secs());
        self.s.prefs.usage_entries = self.usage.entries.len();
        if let Err(e) = self.app.save_usage(&self.usage) {
            log::warn!("usage history not saved: {e}");
        }
    }

    /// Rank the "Send keys" row when the receiver or the target's key set
    /// changed since the last ranking (not on every use).
    fn rerank(&mut self) {
        let key = (self.selected, usage::set_id(self.s.effective_os));
        if self.ranked_for == Some(key) {
            return;
        }
        self.ranked_for = Some(key);
        let keys = macros::soft_keys(self.s.effective_os);
        self.s.send_row = usage::rank(&keys, &self.usage, self.s.effective_os, usage::now_secs());
    }

    fn reload_library(&mut self) {
        match self.macro_src.library() {
            Ok(set) => {
                self.s.macro_library = set.macros;
                self.s.macro_library_error = None;
            }
            Err(e) => {
                self.s.macro_library = Vec::new();
                self.s.macro_library_error = Some(e);
            }
        }
    }

    /// Re-read the selected receiver's macros (after a save).
    fn reload_target_macros(&mut self) {
        if let Some(rx) = self.selected_rx().cloned() {
            match self.macro_src.for_target(&rx) {
                Ok(m) => self.macros = m,
                Err(e) => self.warn(format!("macros: {e}")),
            }
        }
    }

    // ----------------------------------------------------- local receiver ---

    fn poll_local(&mut self) {
        if self.detecting || self.local_task.is_some() {
            return;
        }
        self.detecting = true;
        let (usb, jobs) = (self.local.clone(), self.job_tx.clone());
        tokio::task::spawn_blocking(move || {
            let _ = jobs.send(Job::Detected(usb.detect()));
        });
    }

    /// Recompute the panel model and the take-control block. Cheap; called
    /// on every publish.
    fn refresh_local(&mut self) {
        for d in &self.detected {
            let board = match d {
                Detected::Running { info: Ok(i), .. } => Some(i.board.clone()),
                Detected::Bootloader { board, .. } => board.clone(),
                Detected::Running { .. } => None,
            };
            if let Some(b) = board
                && !self.bundled.contains_key(&b)
            {
                let info = self.local.bundled(&b);
                self.bundled.insert(b, info);
            }
        }
        let bundled = &self.bundled;
        let lookup = |b: &str| bundled.get(b).cloned().flatten();
        self.s.local_device = local::resolve(&self.detected, &self.receivers, self.selected, &lookup, self.cfg.platform);
        // A finished setup / update: keep its result while the dongle
        // restarts, and drop it once the dongle is unplugged. A success
        // also goes by itself a moment after the dongle is back (or never
        // came back); only a failure waits to be dismissed.
        let present = self.s.local_device.is_some();
        let (shown, gone) = (self.cfg.local_done_shown, self.cfg.restart_timeout);
        if let Some(j) = self.s.local_job.as_mut().filter(|j| !j.running()) {
            let age = j.finished.map(|t| t.elapsed()).unwrap_or_default();
            if present {
                j.seen_after = true;
            }
            if (!present && j.seen_after) || (j.succeeded() && ((present && age >= shown) || age >= gone)) {
                self.s.local_job = None;
            }
        }

        let job_on_target = self.local_task.as_ref().is_some_and(|t| t.1.is_some() && t.1 == self.selected);
        // Locked, switched away from or going to sleep: the hotkey must do
        // nothing (the capture backend may still see it), and control goes
        // back. It stays back afterwards: taking it again is the user's call.
        let away = self.session.away();
        let (blocked, by_session) = if self.s.local_device.as_ref().is_some_and(|d| d.is_target) {
            (Some(local::loop_reason(self.cfg.platform)), None)
        } else if job_on_target {
            (Some("This receiver is being updated. Wait until it is done.".to_string()), None)
        } else {
            (away.map(|a| copy::session_blocked(a, self.cfg.platform)), away)
        };
        let allow = blocked.is_none() && !self.recording_hotkey;
        if allow != self.router.engage_allowed() {
            self.router.set_engage_allowed(allow);
        }
        if let Some(why) = &blocked
            && self.router.mode() != Mode::Released
            && self.release_reason.is_none()
        {
            self.notice(format!("releasing: {why}"));
            let reason = match by_session {
                // Read when the user is back, so in the past tense.
                Some(a) => {
                    let r = copy::session_returned(a, self.cfg.platform);
                    self.session_return = Some(r.clone());
                    r
                }
                None => why.clone(),
            };
            self.release_reason = Some(reason);
            self.router.force_release();
        }
        self.s.control_blocked = blocked;
    }

    /// The local receiver's dev_id, when its key is ours.
    fn local_known_id(&mut self) -> Option<u64> {
        match self.s.local_device.as_ref() {
            Some(d) if d.kind == LocalKind::Known => d.dev_id(),
            _ => {
                self.warn("No receiver of yours is plugged into this computer.");
                None
            }
        }
    }

    fn start_local_job(&mut self, kind: LocalJobKind, name: String, layout: Layout) {
        if self.local_task.is_some() {
            self.warn("A receiver setup or update is already running.");
            return;
        }
        // The job takes the link over, and may replace the key.
        self.end_pairing();
        let Some(dev) = self.s.local_device.clone() else {
            self.warn("No receiver is plugged into this computer.");
            return;
        };
        let start = local::pick(&self.detected, self.selected).cloned();
        let (Some(start), Some(board)) = (start, dev.board.clone()) else {
            self.warn("That receiver is gone. Plug it in again.");
            return;
        };
        if dev.bundled.is_none() {
            self.warn(format!("This build of HIDCast has no firmware for the {board} board."));
            return;
        }
        // Something else plugged in that this one could be confused with:
        // don't even ask it to restart.
        if let Some(c) = local::conflict(&self.detected, &start, Some(&board)) {
            self.warn(c.message());
            return;
        }
        let dev_id = dev.dev_id();
        let old = dev_id.and_then(|id| self.receivers.iter().find(|r| r.dev_id == id).cloned());
        // One Bluetooth connection per receiver: drop ours to it first.
        if dev_id.is_some() && dev_id == self.selected {
            self.disconnect_current();
        }
        let id = rand_id();
        let title = match (kind, &dev.kind) {
            (LocalJobKind::Update, _) => "Updating the receiver's firmware",
            (LocalJobKind::Adopt, _) => "Adding the receiver to this computer",
            (LocalJobKind::SetUp, LocalKind::BootKnown) => "Replacing the receiver's key",
            (LocalJobKind::SetUp, LocalKind::Known) => "Replacing the receiver's key",
            (LocalJobKind::SetUp, _) => "Setting up the receiver",
        };
        let device = match (&dev.name, kind) {
            (Some(n), _) => Some(n.clone()),
            (None, LocalJobKind::SetUp | LocalJobKind::Adopt) if !name.trim().is_empty() => Some(name.trim().to_string()),
            _ => None,
        };
        self.s.local_job = Some(LocalJobView {
            kind,
            title: title.into(),
            step: "Starting…".into(),
            percent: None,
            outcome: None,
            device,
            seen_after: false,
            finished: None,
            replaces_key: kind == LocalJobKind::SetUp && matches!(dev.kind, LocalKind::Known | LocalKind::BootKnown),
        });
        let req = local::JobRequest {
            kind,
            start,
            board,
            old,
            name,
            layout,
            link_tweak: self.cfg.link_tweak.clone(),
            bootloader_timeout: self.cfg.bootloader_timeout,
            restart_timeout: self.cfg.restart_timeout,
        };
        let jobs = self.job_tx.clone();
        let pj = jobs.clone();
        let ctx = local::JobCtx {
            usb: self.local.clone(),
            store: self.receivers_src.clone(),
            radio: self.radio.clone(),
            progress: Arc::new(move |st| {
                let _ = pj.send(Job::LocalStep(id, st));
            }),
        };
        self.notice(format!("[receiver] {title}"));
        let task = tokio::spawn(async move {
            let r = local::run_job(ctx, req).await;
            let _ = jobs.send(Job::LocalDone(id, r));
        });
        self.local_task = Some((id, dev_id, task));
    }

    // ----------------------------------------------------------- publish ---

    fn phase(&mut self, now: Instant) -> Phase {
        match self.router.mode() {
            Mode::Grabbed => return Phase::Captured,
            // Not captured yet: the router still passes everything to this
            // computer.
            Mode::PendingGrab => return Phase::Pending,
            Mode::Command => return Phase::CommandLayer,
            Mode::Released => {}
        }
        if let Some((reason, until)) = &self.auto_released {
            if now < *until {
                return Phase::AutoReleased { reason: reason.clone(), until: *until };
            }
            self.auto_released = None;
        }
        if self.selected.is_none() {
            return Phase::NoReceivers;
        }
        if self.s.link_up {
            Phase::Released
        } else if !self.ever_active && self.s.connect_attempt == 1 {
            Phase::Connecting
        } else {
            Phase::Searching
        }
    }

    fn publish(&mut self) {
        let now = Instant::now();
        self.refresh_local();
        self.s.phase = self.phase(now);
        if matches!(self.s.phase, Phase::Searching | Phase::Connecting) {
            let since = *self.s.searching_since.get_or_insert(now);
            // Not while the link is dropped for "Pair a phone": nothing is
            // searching, so nothing is "not found".
            let paused = self.pairing.as_ref().is_some_and(|p| p.resume);
            self.s.search_long = !paused && now.duration_since(since) >= self.cfg.search_long_after;
        } else {
            self.s.searching_since = None;
            self.s.search_long = false;
        }
        let sel = self.selected_rx().cloned();
        self.s.target = sel.as_ref().map(|r| r.name.clone());
        self.s.target_dev_id = sel.as_ref().map(|r| r.dev_id);
        self.s.layout = sel.as_ref().map(|r| r.layout).unwrap_or_default();
        self.s.type_options = sel.as_ref().map(|r| r.typing).unwrap_or_default();
        self.s.receivers = self
            .receivers
            .iter()
            .map(|r| ReceiverView {
                dev_id: r.dev_id,
                name: r.name.clone(),
                layout: r.layout,
                rssi: self.scan.get(&r.dev_id).copied().flatten(),
                // A search can't find the receiver this computer is linked
                // to (it stops advertising while connected), and nothing
                // is more in range than that one.
                in_range: self.scan.contains_key(&r.dev_id) || (Some(r.dev_id) == self.selected && self.s.link_up),
                selected: Some(r.dev_id) == self.selected,
            })
            .collect();
        self.sync_target_os();
        self.rerank();
        let macros: Vec<MacroView> = self
            .visible_macros()
            .map(|m| MacroView {
                name: m.name.clone(),
                slot: m.slot,
                needs_confirm: self.needs_confirm(m),
                description: m.describe(),
                problem: m.problem(self.s.layout),
            })
            .collect();
        self.s.macros = macros;
        self.state_tx.send_if_modified(|cur| {
            if *cur != self.s {
                *cur = self.s.clone();
                true
            } else {
                false
            }
        });
    }

    async fn quit(&mut self) {
        // Release on the target, stop capture, then disconnect.
        self.router.force_release();
        // Let a firmware write finish (an interrupted one can leave the
        // receiver in update mode, which is recoverable, but not half-keyed).
        if let Some((_, _, task)) = self.local_task.take() {
            let _ = tokio::time::timeout(Duration::from_secs(20), task).await;
        }
        if let Some(j) = self.job.take() {
            j.cancel.cancel();
        }
        let _ = self.pump_tx.send(PumpCmd::Quit);
        let l = self.link.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(l) = l {
            l.release_all();
            l.shutdown().await;
        }
        self.s.stopped = true;
        self.s.link_up = false;
        self.clear_session_reports();
        self.publish();
    }
}

/// The one saved receiver the last scan found, if it found exactly one.
fn only_in_range(receivers: &[ReceiverInfo], scan: &HashMap<u64, Option<i16>>) -> Option<u64> {
    let mut found = receivers.iter().map(|r| r.dev_id).filter(|id| scan.contains_key(id));
    match (found.next(), found.next()) {
        (Some(id), None) => Some(id),
        _ => None,
    }
}

/// The one receiver in `now` that wasn't in `before`, if exactly one is new.
fn only_new(before: &HashSet<u64>, now: &[ReceiverInfo]) -> Option<u64> {
    let mut new = now.iter().map(|r| r.dev_id).filter(|id| !before.contains(id));
    match (new.next(), new.next()) {
        (Some(id), None) => Some(id),
        _ => None,
    }
}

/// Reasons that are automatic even when the user also pressed Release.
fn auto_by_nature(r: ReleaseReason) -> bool {
    !matches!(r, ReleaseReason::Forced)
}

fn rand_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(1);
    N.fetch_add(1, Ordering::Relaxed)
}

/// "Caps on, Num off, Scroll off".
pub fn leds_text(v: u8) -> String {
    use hidcast_proto::hid::led;
    let on = |b: u8| if v & b != 0 { "on" } else { "off" };
    format!("Caps {}, Num {}, Scroll {}", on(led::CAPS_LOCK), on(led::NUM_LOCK), on(led::SCROLL_LOCK))
}
