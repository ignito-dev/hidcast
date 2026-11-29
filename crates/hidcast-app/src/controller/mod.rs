//! The HIDCast controller: everything between the OS capture backend, the
//! router, the BLE link and a front-end (GUI window or `hidcast connect`).
//!
//! No UI toolkit, audio, clipboard or OS-specific code lives here: the
//! capture backend, permission checks, radio and receiver list are injected
//! ([`Deps`]), so this module can later move into a shared core crate.
//!
//! Threads:
//! - a tokio runtime (owned by [`ControllerHandle`]) runs the controller task
//!   and the link actor;
//! - a "pump" thread owns the [`CaptureBackend`], drains the router's
//!   outputs and forwards input to the link without ever blocking (the same
//!   hot path as the original CLI), ticks the router every 50 ms, and tells
//!   the controller about grab/release/commands.
//!
//! Front-ends read one [`UiState`] snapshot (a `watch` channel, plus an
//! optional repaint callback) and send [`UiCommand`]s.

// The banner wording (and its colours) predate the GPUI window, which uses
// `copy`; kept for the CLI front-end and as tested reference.
#[allow(dead_code)]
pub mod banner;
pub mod capture_ext;
pub mod copy;
pub mod macros;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use hidcast_capture::{CaptureBackend, Command, EventSink, HidKey, HotkeyConfig, Mode, Output, ReleaseReason, Router, RouterConfig};
use hidcast_link::{Connection, Connector, DisconnectReason, Layout, Link, LinkConfig, LinkEvent, LinkHandle, MouseSource};
use hidcast_proto::crypto::Psk;
use hidcast_proto::msg::DeviceStatus;
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

pub use banner::KeyPlatform;
use macros::MacroEntry;

// ------------------------------------------------------------------ inputs ---

/// A receiver the controller can connect to.
#[derive(Clone)]
pub struct ReceiverInfo {
    pub dev_id: u64,
    pub psk: Psk,
    pub name: String,
    /// Target keyboard layout (for typing text).
    pub layout: Layout,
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

/// The known receivers (the key store on desktop).
pub trait ReceiverSource: Send + Sync + 'static {
    fn list(&self) -> Result<Vec<ReceiverInfo>, String>;
}

/// Macros configured per target.
pub trait MacroProvider: Send + Sync + 'static {
    fn for_target(&self, rx: &ReceiverInfo) -> Result<Vec<MacroEntry>, String>;
}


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
    pub radio: Arc<dyn Radio>,
    pub receivers: Arc<dyn ReceiverSource>,
    pub macros: Arc<dyn MacroProvider>,
}

pub type LinkTweak = Arc<dyn Fn(&mut LinkConfig) + Send + Sync>;

pub struct ControllerConfig {
    pub router: RouterConfig,
    /// Receiver to select at start (dev_id). Default: the only known one.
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
    /// Called after every new [`UiState`] (e.g. `egui::Context::request_repaint`).
    pub repaint: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Adjust each link's config (tests: faster timeouts).
    pub link_tweak: Option<LinkTweak>,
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
            repaint: None,
            link_tweak: None,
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
    /// Input goes to the target.
    Captured,
    /// Captured, and the next key is a command.
    CommandLayer,
    /// The grab ended on its own (link loss, emergency, …); shown until `until`.
    AutoReleased { reason: String, until: Instant },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceiverView {
    pub dev_id: u64,
    pub name: String,
    pub layout: Layout,
    /// RSSI from the last scan; `Some` = in range then.
    pub rssi: Option<i16>,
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
    pub emergency_text: String,
    /// The grab toggle as keycaps (see [`copy::hotkey_caps`]).
    pub hotkey_caps: copy::HotkeyCaps,
    /// The link actor gave up (fatal rejection); a new selection restarts it.
    pub link_stopped: bool,
    /// The controller has shut down.
    pub stopped: bool,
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

impl Default for KeyPlatform {
    fn default() -> Self {
        KeyPlatform::current()
    }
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
    /// Type this text on the target (the UI reads the clipboard).
    TypeClipboard(String),
    Identify,
    /// Reload the receiver list and scan.
    Rescan,
    /// Check capture permissions again; start capture once granted.
    RecheckPermissions,
    DismissConfirm,
    ClearError,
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
    pub fn spawn(cfg: ControllerConfig, deps: Deps) -> std::io::Result<ControllerHandle> {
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
            emergency_text: capture_ext::emergency_help(),
            capture: CaptureView { backend: backend_name, ..Default::default() },
            ..Default::default()
        };
        let (state_tx, state_rx) = watch::channel(init.clone());
        let (done_tx, done_rx) = oneshot::channel();
        let core = Core {
            hotkey: cfg.router.hotkey.clone(),
            cfg,
            permissions: deps.permissions,
            radio: deps.radio,
            receivers_src: deps.receivers,
            macro_src: deps.macros,
            router: router.clone(),
            link,
            link_gen: 0,
            link_tx,
            job_tx,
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
            Output::Engaged => {
                if let Some(b) = backend.as_mut()
                    && let Err(e) = b.set_grab(true)
                {
                    let _ = ctl.send(Ctl::GrabFailed(e.to_string()));
                    router.force_release();
                }
                let _ = ctl.send(Ctl::Engaged);
            }
            Output::Released(r) => {
                if let Some(b) = backend.as_mut() {
                    let _ = b.set_grab(false);
                }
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
    Done(u64, String, Result<(), String>),
    Notice(Notice),
    Error(String),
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
struct DynConnector(Box<dyn Connector>);
#[async_trait]
impl Connector for DynConnector {
    async fn connect(&mut self) -> hidcast_link::Result<Connection> {
        self.0.connect().await
    }
    fn session_failed(&mut self) {
        self.0.session_failed()
    }
}

struct Core {
    cfg: ControllerConfig,
    hotkey: HotkeyConfig,
    permissions: Arc<dyn Permissions>,
    radio: Arc<dyn Radio>,
    receivers_src: Arc<dyn ReceiverSource>,
    macro_src: Arc<dyn MacroProvider>,
    router: Arc<Router>,
    link: SharedLink,
    link_gen: u64,
    link_tx: mpsc::UnboundedSender<(u64, LinkEvent)>,
    job_tx: mpsc::UnboundedSender<Job>,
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
        self.startup();
        self.publish();
        let mut tick = tokio::time::interval(self.cfg.tick);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                c = ui.recv() => match c {
                    Some(UiCommand::Quit) | None => break,
                    Some(c) => self.ui(c),
                },
                Some(e) = ctl.recv() => self.ctl(e),
                Some((g, e)) = link_rx.recv() => if g == self.link_gen { self.link_event(e) },
                Some(j) = jobs.recv() => self.job(j),
                _ = tick.tick() => {}
            }
            self.publish();
        }
        self.quit().await;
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
        self.s.usb = None;
        self.clear_rssi();
        self.s.connect_attempt = 0;
        self.s.link_detail = None;
        self.s.link_stopped = false;
        self.ever_active = false;
    }

    fn clear_rssi(&mut self) {
        self.s.rssi = None;
        self.s.rssi_live = false;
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
                self.ever_active = true;
                self.notice(format!("[link] connected to {name:?}"));
            }
            LinkEvent::Disconnected(why) => {
                self.router.set_link_up(false);
                let was_up = self.s.link_up;
                self.s.link_up = false;
                self.clear_rssi();
                self.s.link_detail = Some(why.to_string());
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
            }
            LinkEvent::LinkQuality(rssi) => {
                // Only meaningful for the session it was measured on.
                if self.s.link_up {
                    self.s.rssi = Some(rssi);
                    self.s.rssi_live = true;
                }
            }
            LinkEvent::SyncAck(_) => {}
            LinkEvent::Error(e) => self.notice(format!("[link] error: {e}")),
            LinkEvent::Stopped => {
                self.router.set_link_up(false);
                self.s.link_up = false;
                self.clear_rssi();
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
                let (why, auto) = if std::mem::take(&mut self.user_release) && !auto_by_nature(r) {
                    ("released from the app".to_string(), false)
                } else {
                    (why, auto)
                };
                if auto {
                    self.auto_released = Some((why.clone(), Instant::now() + self.cfg.auto_release_banner));
                }
                self.notice(format!("== RELEASED ({why}): input stays on this computer =="));
                if let Some(j) = &self.job
                    && (auto || j.while_captured)
                {
                    self.notice(format!("[macro] {}: cancelled by the release", j.name));
                    self.cancel_job();
                }
            }
            Ctl::CommandLayer(true) => {
                self.notice("[cmd] command layer: Esc/hotkey release, Del = Ctrl+Alt+Del, L = Win+L, 1-9 macros")
            }
            Ctl::CommandLayer(false) => {}
            Ctl::Command(Command::SendChord(keys)) => self.send_chord(keys),
            Ctl::Command(Command::RunMacro(n)) => match self.macros.iter().find(|m| m.slot == Some(n)) {
                None => self.notice(format!("[cmd] macro {n}: none configured for this target")),
                Some(m) => {
                    let name = m.name.clone();
                    if self.needs_confirm(m) {
                        self.notice(format!("[cmd] macro {n} ({name}) needs confirmation in the HIDCast window"));
                        self.s.confirm_request = Some(name);
                    } else {
                        self.run_macro(&name);
                    }
                }
            },
            Ctl::Command(Command::Cancel) => {
                if let Some(j) = &self.job {
                    self.notice(format!("[cmd] cancelling {}", j.name));
                    self.cancel_job();
                }
            }
            Ctl::GrabFailed(e) => self.warn(format!("grab failed: {e}")),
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
            Job::Done(id, name, r) => {
                if self.job.as_ref().is_some_and(|j| j.id == id) {
                    self.job = None;
                    self.s.macro_progress = None;
                }
                match r {
                    Ok(()) => self.notice(format!("[macro] {name}: done")),
                    Err(e) if e == macros::CANCELLED => self.notice(format!("[macro] {name}: cancelled")),
                    Err(e) => self.warn(format!("{name} failed: {e}")),
                }
            }
            Job::Notice(n) => {
                let _ = self.notice_tx.send(n);
            }
            Job::Error(e) => self.warn(e),
        }
    }

    fn ui(&mut self, c: UiCommand) {
        match c {
            UiCommand::Capture => {
                if !self.s.capture.running {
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
            UiCommand::SendSoftKey(keys) => self.send_chord(keys),
            UiCommand::RunMacro(name) => {
                if self.s.confirm_request.as_deref() == Some(name.as_str()) {
                    self.s.confirm_request = None;
                }
                self.run_macro(&name)
            }
            UiCommand::CancelMacro => self.cancel_job(),
            UiCommand::TypeClipboard(text) => self.type_text(text),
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
            UiCommand::DismissConfirm => self.s.confirm_request = None,
            UiCommand::ClearError => self.s.last_error = None,
            UiCommand::Quit => {}
        }
    }

    /// Cancel the running macro/typing job (it stops at once) and release
    /// everything on the target.
    fn cancel_job(&mut self) {
        if let Some(j) = &self.job {
            j.cancel.cancel();
            if let Some(l) = self.current_link() {
                l.release_all();
            }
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
        let jobs = self.job_tx.clone();
        tokio::spawn(async move {
            let j = match l.send_chord(&keys).await {
                Ok(()) => Job::Notice(Notice { warn: false, text: format!("[cmd] sent {keys:?}") }),
                Err(e) => Job::Error(format!("chord failed: {e}")),
            };
            let _ = jobs.send(j);
        });
    }

    fn begin_job(&mut self, name: &str) -> Option<(u64, CancellationToken, LinkHandle)> {
        if let Some(j) = &self.job {
            let busy = j.name.clone();
            self.warn(format!("{busy} is still running (cancel it first)"));
            return None;
        }
        let l = self.active_link()?;
        let id = rand_id();
        let cancel = CancellationToken::new();
        let while_captured = self.router.mode() != Mode::Released;
        self.job = Some(RunningJob { id, name: name.to_string(), cancel: cancel.clone(), while_captured });
        self.s.macro_progress = Some(MacroProgress { name: name.to_string(), done: 0, total: 0 });
        Some((id, cancel, l))
    }

    fn run_macro(&mut self, name: &str) {
        let Some(m) = self.macros.iter().find(|m| m.name == name).cloned() else {
            self.warn(format!("no macro called {name:?} for this target"));
            return;
        };
        let Some(rx) = self.selected_rx().cloned() else { return };
        let Some((id, cancel, l)) = self.begin_job(name) else { return };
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

    fn type_text(&mut self, text: String) {
        let Some(rx) = self.selected_rx().cloned() else {
            self.warn("choose a receiver first");
            return;
        };
        if let Err(e) = rx.layout.strokes(&text) {
            self.warn(format!("can't type that on a {} keyboard: {e}", rx.layout.name()));
            return;
        }
        let name = "Type clipboard";
        let Some((id, cancel, l)) = self.begin_job(name) else { return };
        let jobs = self.job_tx.clone();
        tokio::spawn(async move {
            let chars: Vec<char> = text.chars().collect();
            let total = chars.len();
            let mut r = Ok(());
            let mut buf = [0u8; 4];
            for (i, c) in chars.iter().enumerate() {
                if cancel.is_cancelled() {
                    l.release_all();
                    r = Err(macros::CANCELLED.to_string());
                    break;
                }
                let typed = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => None,
                    r = l.type_text(c.encode_utf8(&mut buf), rx.layout) => Some(r),
                };
                match typed {
                    None => {
                        l.release_all();
                        r = Err(macros::CANCELLED.to_string());
                        break;
                    }
                    Some(Err(e)) => {
                        r = Err(e.to_string());
                        break;
                    }
                    Some(Ok(())) => {}
                }
                if i % 4 == 3 || i + 1 == total {
                    let _ = jobs.send(Job::Progress(id, i + 1, total));
                }
            }
            let _ = jobs.send(Job::Done(id, name.to_string(), r));
        });
    }

    // ----------------------------------------------------------- publish ---

    fn phase(&mut self, now: Instant) -> Phase {
        match self.router.mode() {
            Mode::Grabbed | Mode::PendingGrab => return Phase::Captured,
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
        self.s.phase = self.phase(now);
        let sel = self.selected_rx().cloned();
        self.s.target = sel.as_ref().map(|r| r.name.clone());
        self.s.target_dev_id = sel.as_ref().map(|r| r.dev_id);
        self.s.layout = sel.as_ref().map(|r| r.layout).unwrap_or_default();
        self.s.receivers = self
            .receivers
            .iter()
            .map(|r| ReceiverView {
                dev_id: r.dev_id,
                name: r.name.clone(),
                layout: r.layout,
                rssi: self.scan.get(&r.dev_id).copied().flatten(),
                in_range: self.scan.contains_key(&r.dev_id),
                selected: Some(r.dev_id) == self.selected,
            })
            .collect();
        let macros: Vec<MacroView> = self
            .macros
            .iter()
            .map(|m| MacroView {
                name: m.name.clone(),
                slot: m.slot,
                needs_confirm: self.needs_confirm(m),
                description: m.describe(),
                problem: m.problem(self.s.layout),
            })
            .collect();
        self.s.macros = macros;
        let changed = self.state_tx.send_if_modified(|cur| {
            if *cur != self.s {
                *cur = self.s.clone();
                true
            } else {
                false
            }
        });
        if changed && let Some(r) = &self.cfg.repaint {
            r();
        }
    }

    async fn quit(&mut self) {
        // Release on the target, stop capture, then disconnect.
        self.router.force_release();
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
        self.clear_rssi();
        self.publish();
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
