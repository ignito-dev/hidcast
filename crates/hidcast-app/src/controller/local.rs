//! A receiver plugged into THIS computer: detection, the "receiver panel"
//! view, and the setup / update / replace-key jobs.
//!
//! UI-agnostic like the rest of the controller: the USB side (detection,
//! bootloader entry, writing firmware) is injected through [`LocalUsb`], the
//! key store through [`super::ReceiverSource`], and Bluetooth through
//! [`super::Radio`]. Blocking [`LocalUsb`] calls run on tokio's blocking pool.

use std::sync::Arc;
use std::time::Duration;

use hidcast_link::{Connector, Layout, Link, LinkConfig, LinkEvent};
use hidcast_proto::crypto::Psk;
use hidcast_proto::keypage::KeyPage;
use hidcast_proto::usb::{Flavor, ResetInfo};

use super::{KeyPlatform, Radio, ReceiverInfo, ReceiverSource, copy};

// ------------------------------------------------------------- detection ---

/// What a running receiver says about itself (USB `GET_INFO`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FwInfo {
    /// `None`: blank key page (never set up).
    pub dev_id: Option<u64>,
    pub version: (u8, u8, u8),
    /// `None`: firmware too old to say.
    pub flavor: Option<Flavor>,
    pub board: String,
    pub last_reset: ResetInfo,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootloaderKind {
    /// Adafruit UF2: a USB drive (nice!nano and clones).
    Uf2,
    /// Nordic Open USB bootloader: a serial port (PCA10059).
    NordicDfu,
}

/// One thing found on this computer's USB.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Detected {
    /// HIDCast firmware running. `info` is `Err` when `GET_INFO` failed.
    Running { serial: Option<String>, info: Result<FwInfo, String> },
    /// A bootloader. `board` = the board profile name when recognised;
    /// `location` = drive path or serial port (opaque, for the flasher).
    Bootloader { kind: BootloaderKind, location: String, board: Option<String>, model: Option<String> },
}

/// The firmware bundled with the app for one board.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundledInfo {
    pub version: Option<(u8, u8, u8)>,
    pub flavor: Option<Flavor>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UsbBootloaderError {
    /// The firmware stalled the request (release firmware does).
    Refused,
    Failed(String),
}

/// What to write.
#[derive(Clone, Debug)]
pub enum WriteMode {
    /// Firmware only; the key on the board is kept.
    Update,
    /// Firmware plus this key.
    Provision(KeyPage),
    /// This key alone; the firmware on the board is kept (UF2 only).
    KeyOnly(KeyPage),
}

impl WriteMode {
    pub fn key(&self) -> Option<&KeyPage> {
        match self {
            WriteMode::Update => None,
            WriteMode::Provision(k) | WriteMode::KeyOnly(k) => Some(k),
        }
    }
}

/// A new key can be written without the firmware when the board already
/// runs exactly the firmware we would write (same version and flavor) and
/// its bootloader is UF2, which writes only the blocks it receives. Nordic
/// DFU needs a whole application image; outdated or unreadable firmware gets
/// the full image too (pure, tested).
pub fn key_only(running: Option<&FwInfo>, bundled: Option<&BundledInfo>, bootloader: BootloaderKind) -> bool {
    let (Some(r), Some(b)) = (running, bundled) else { return false };
    bootloader == BootloaderKind::Uf2
        && b.version == Some(r.version)
        && b.flavor.is_some()
        && b.flavor == r.flavor
}

/// This computer's USB, for receivers plugged into it.
pub trait LocalUsb: Send + Sync + 'static {
    /// One cheap poll. Called about every 1.5 s, never on the UI thread.
    fn detect(&self) -> Vec<Detected>;
    /// The bundled firmware for `board`, if this build has one.
    fn bundled(&self, board: &str) -> Option<BundledInfo>;
    /// Blink a running receiver's light (USB request).
    fn identify(&self, serial: Option<&str>) -> Result<(), String>;
    /// USB `ENTER_BOOTLOADER` (dev firmware only).
    fn enter_bootloader_usb(&self, serial: Option<&str>) -> Result<(), UsbBootloaderError>;
    /// Wait for a bootloader (for `board`, if given) to appear.
    fn wait_bootloader(&self, board: Option<&str>, timeout: Duration) -> Result<Detected, String>;
    /// Write the bundled firmware for `board` to the bootloader `target`.
    /// `progress` gets 0.0..=1.0.
    fn write(&self, target: &Detected, board: &str, mode: &WriteMode, progress: &mut dyn FnMut(f32)) -> Result<(), String>;
    /// Wait for a HIDCast receiver to start, and read it.
    fn wait_running(&self, timeout: Duration) -> Result<FwInfo, String>;
}

/// No USB access (tests).
#[cfg(test)]
pub struct NoLocalUsb;

#[cfg(test)]
impl LocalUsb for NoLocalUsb {
    fn detect(&self) -> Vec<Detected> {
        Vec::new()
    }
    fn bundled(&self, _: &str) -> Option<BundledInfo> {
        None
    }
    fn identify(&self, _: Option<&str>) -> Result<(), String> {
        Err(NO_USB.into())
    }
    fn enter_bootloader_usb(&self, _: Option<&str>) -> Result<(), UsbBootloaderError> {
        Err(UsbBootloaderError::Failed(NO_USB.into()))
    }
    fn wait_bootloader(&self, _: Option<&str>, _: Duration) -> Result<Detected, String> {
        Err(NO_USB.into())
    }
    fn write(&self, _: &Detected, _: &str, _: &WriteMode, _: &mut dyn FnMut(f32)) -> Result<(), String> {
        Err(NO_USB.into())
    }
    fn wait_running(&self, _: Duration) -> Result<FwInfo, String> {
        Err(NO_USB.into())
    }
}

#[cfg(test)]
const NO_USB: &str = "no USB access in this mode";

// ------------------------------------------------------------------ view ---

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalKind {
    /// In its bootloader, board recognised: a new or blank dongle, ready to
    /// set up.
    New(BootloaderKind),
    /// In a bootloader, but not a board HIDCast knows.
    UnsupportedBoard,
    /// Running HIDCast, its key is in this computer's key store.
    Known,
    /// Running HIDCast with a key this computer doesn't have (set up on
    /// another computer).
    UnknownKey,
    /// Running HIDCast with no key (never set up).
    NoKey,
    /// Running HIDCast, but `GET_INFO` failed.
    Unreadable(String),
}

/// How the app gets a running receiver into its bootloader for an update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdatePath {
    /// USB request (dev firmware).
    Usb,
    /// USB request, then the sealed Bluetooth request if refused (flavor
    /// unknown, key known).
    UsbThenBle,
    /// The sealed `EnterBootloader` over Bluetooth (release firmware, key
    /// known). Safe: the receiver is on this computer's USB.
    Ble,
    /// Neither works: double-tap the reset pads.
    Manual,
    /// Already in the bootloader.
    Ready,
}

/// Pick the bootloader entry for a running receiver (pure, tested).
pub fn update_path(flavor: Option<Flavor>, key_known: bool) -> UpdatePath {
    match (flavor, key_known) {
        (Some(Flavor::Dev), _) => UpdatePath::Usb,
        (None, true) => UpdatePath::UsbThenBle,
        (None, false) => UpdatePath::Usb,
        (Some(Flavor::Release), true) => UpdatePath::Ble,
        (Some(Flavor::Release), false) => UpdatePath::Manual,
    }
}

/// The receiver panel's model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalDevice {
    pub kind: LocalKind,
    /// Board profile name ("nicenano").
    pub board: Option<String>,
    pub serial: Option<String>,
    pub fw: Option<FwInfo>,
    /// Its name in the key store (Known).
    pub name: Option<String>,
    pub layout: Option<Layout>,
    /// Its "Target computer" setting (Known).
    pub os_override: Option<super::TargetOs>,
    /// Its "Swap ⌘ and Ctrl" setting (Known).
    pub swap: super::SwapSetting,
    /// It is the receiver selected for control: taking control would loop.
    pub is_target: bool,
    /// One line: what is plugged in.
    pub summary: String,
    /// `None`: this build has no firmware for the board.
    pub bundled: Option<BundledInfo>,
    /// The bundled firmware differs (version or flavor) from what runs.
    pub update_recommended: bool,
    pub update_path: UpdatePath,
    /// The last reset was a crash, watchdog or lockup.
    pub reset_problem: bool,
    /// Default name for a new receiver ("HIDCast", "HIDCast 2", …).
    pub default_name: String,
    /// More HIDCast dongles plugged in than this one.
    pub others: usize,
}

impl LocalDevice {
    pub fn dev_id(&self) -> Option<u64> {
        self.fw.as_ref().and_then(|f| f.dev_id)
    }
    pub fn is_running(&self) -> bool {
        matches!(self.kind, LocalKind::Known | LocalKind::UnknownKey | LocalKind::NoKey | LocalKind::Unreadable(_))
    }
    /// Setup / update need bundled firmware for a known board.
    pub fn can_write(&self) -> bool {
        self.bundled.is_some() && !matches!(self.kind, LocalKind::UnsupportedBoard | LocalKind::Unreadable(_))
    }
    pub fn bundled_text(&self) -> String {
        match &self.bundled {
            Some(b) => fw_text(b.version, b.flavor),
            None => "none in this build".into(),
        }
    }
    pub fn fw_text(&self) -> Option<String> {
        self.fw.as_ref().map(|f| fw_text(Some(f.version), f.flavor))
    }
    pub fn reset_text(&self) -> Option<String> {
        self.fw.as_ref().map(|f| cap(f.last_reset.describe()))
    }
}

/// "0.1.0 (release)".
pub fn fw_text(v: Option<(u8, u8, u8)>, flavor: Option<Flavor>) -> String {
    let v = v.map(|(a, b, c)| format!("{a}.{b}.{c}")).unwrap_or_else(|| "?".into());
    match flavor {
        Some(f) => format!("{v} ({})", f.name()),
        None => v,
    }
}

fn cap(s: &str) -> String {
    super::banner::cap_first(s)
}

/// "HIDCast", or "HIDCast 2", "HIDCast 3"… when taken (case-insensitive).
pub fn default_receiver_name<'a>(taken: impl IntoIterator<Item = &'a str>) -> String {
    let taken: Vec<String> = taken.into_iter().map(str::to_lowercase).collect();
    (1u32..)
        .map(|n| if n == 1 { "HIDCast".to_string() } else { format!("HIDCast {n}") })
        .find(|c| !taken.contains(&c.to_lowercase()))
        .unwrap_or_else(|| "HIDCast".into())
}

/// The device the panel shows: a running receiver that is the selected
/// target first, then other running ones, then bootloaders.
pub fn pick(found: &[Detected], selected: Option<u64>) -> Option<&Detected> {
    let rank = |d: &Detected| match d {
        Detected::Running { info: Ok(i), .. } if i.dev_id.is_some() && i.dev_id == selected => 0,
        Detected::Running { .. } => 1,
        Detected::Bootloader { board: Some(_), .. } => 2,
        Detected::Bootloader { .. } => 3,
    };
    found.iter().min_by_key(|d| rank(d))
}

/// Turn a poll into the panel model (pure, tested). A running receiver that
/// is the selected target comes first, then other running ones, then
/// bootloaders.
pub fn resolve(
    found: &[Detected],
    receivers: &[ReceiverInfo],
    selected: Option<u64>,
    bundled: &dyn Fn(&str) -> Option<BundledInfo>,
    platform: KeyPlatform,
) -> Option<LocalDevice> {
    let d = pick(found, selected)?;
    let default_name = default_receiver_name(receivers.iter().map(|r| r.name.as_str()));
    let host = copy::host(platform);
    let mut dev = match d {
        Detected::Bootloader { kind, board, model, .. } => {
            let label = model.clone().unwrap_or_else(|| "A board".into());
            match board {
                Some(b) => LocalDevice {
                    kind: LocalKind::New(*kind),
                    board: Some(b.clone()),
                    serial: None,
                    fw: None,
                    name: None,
                    layout: None,
                    os_override: None,
                    swap: Default::default(),
                    is_target: false,
                    summary: format!("{label} is plugged into {host}, ready to be set up."),
                    bundled: bundled(b),
                    update_recommended: false,
                    update_path: UpdatePath::Ready,
                    reset_problem: false,
                    default_name,
                    others: 0,
                },
                None => LocalDevice {
                    kind: LocalKind::UnsupportedBoard,
                    board: None,
                    serial: None,
                    fw: None,
                    name: None,
                    layout: None,
                    os_override: None,
                    swap: Default::default(),
                    is_target: false,
                    summary: format!("{label} in update mode is plugged into {host}, but HIDCast doesn't support this board."),
                    bundled: None,
                    update_recommended: false,
                    update_path: UpdatePath::Manual,
                    reset_problem: false,
                    default_name,
                    others: 0,
                },
            }
        }
        Detected::Running { serial, info: Err(e) } => LocalDevice {
            kind: LocalKind::Unreadable(e.clone()),
            board: None,
            serial: serial.clone(),
            fw: None,
            name: None,
            layout: None,
            os_override: None,
            swap: Default::default(),
            is_target: false,
            summary: format!("A HIDCast receiver is plugged into {host}, but it can't be read: {e}"),
            bundled: None,
            update_recommended: false,
            update_path: UpdatePath::Manual,
            reset_problem: false,
            default_name,
            others: 0,
        },
        Detected::Running { serial, info: Ok(i) } => {
            let known = i.dev_id.and_then(|id| receivers.iter().find(|r| r.dev_id == id));
            let kind = match (i.dev_id, known) {
                (None, _) => LocalKind::NoKey,
                (Some(_), Some(_)) => LocalKind::Known,
                (Some(_), None) => LocalKind::UnknownKey,
            };
            let b = bundled(&i.board);
            let update_recommended =
                b.as_ref().is_some_and(|b| b.version.is_some_and(|v| v != i.version) || (b.flavor.is_some() && b.flavor != i.flavor));
            let r = i.last_reset;
            let summary = match (&kind, known) {
                (LocalKind::Known, Some(k)) => format!("{} is plugged into {host}.", copy::target_label(&k.name)),
                (LocalKind::NoKey, _) => format!("A HIDCast receiver that isn't set up is plugged into {host}."),
                _ => format!("A HIDCast receiver set up on another computer is plugged into {host}."),
            };
            LocalDevice {
                update_path: update_path(i.flavor, known.is_some()),
                kind,
                board: Some(i.board.clone()),
                serial: serial.clone(),
                fw: Some(i.clone()),
                name: known.map(|k| k.name.clone()),
                layout: known.map(|k| k.layout),
                os_override: known.and_then(|k| k.os_override),
                swap: known.map(|k| k.swap).unwrap_or_default(),
                is_target: known.is_some() && i.dev_id == selected,
                summary,
                bundled: b,
                update_recommended,
                reset_problem: r.panic || r.resetreas & (ResetInfo::DOG | ResetInfo::LOCKUP) != 0,
                default_name,
                others: 0,
            }
        }
    };
    dev.others = found.len() - 1;
    Some(dev)
}

/// Why take control is off while `d` is plugged in here.
pub fn loop_reason(p: KeyPlatform) -> String {
    format!("This receiver is plugged into {}. Plug it into the computer you want to control.", copy::host(p))
}

pub const MANUAL_BOOTLOADER: &str = "Double-tap the reset pads (RST to GND) to put it in update mode.";

pub const REPLACE_KEY_WARNING: &str = "Any other computer paired with this receiver will stop working with it.";

// ------------------------------------------------------------------- jobs ---

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalJobKind {
    /// New key + firmware (new dongle, "Set up again", "Replace key").
    SetUp,
    /// Firmware only, key kept.
    Update,
}

/// A setup or update in progress, or its result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalJobView {
    pub kind: LocalJobKind,
    /// "Setting up the receiver".
    pub title: String,
    /// What it is doing now.
    pub step: String,
    /// Writing progress in percent, `None` while waiting.
    pub percent: Option<u8>,
    /// `Some` once finished: Ok(message) or Err(error).
    pub outcome: Option<Result<String, String>>,
    /// The receiver's name for the USB view while it re-enumerates (its
    /// stored name, or the name it is being set up with).
    pub device: Option<String>,
    /// The dongle was seen on USB again after the job finished; when it
    /// then goes away, the result is cleared (it was unplugged).
    pub seen_after: bool,
}

impl LocalJobView {
    pub fn running(&self) -> bool {
        self.outcome.is_none()
    }
}

/// Progress from a job to the controller.
#[derive(Clone, Debug)]
pub enum JobStep {
    Step(String),
    Fraction(f32),
}

/// A job request, resolved by the controller from the panel state.
#[derive(Clone)]
pub struct JobRequest {
    pub kind: LocalJobKind,
    /// What the panel saw when the user clicked.
    pub start: Detected,
    pub board: String,
    /// The key in our store for this receiver (it is replaced on SetUp).
    pub old: Option<ReceiverInfo>,
    pub old_board: String,
    /// SetUp: name and layout for the new key.
    pub name: String,
    pub layout: Layout,
    /// Adjust the temporary Bluetooth link (tests).
    pub link_tweak: Option<super::LinkTweak>,
    pub bootloader_timeout: Duration,
    pub restart_timeout: Duration,
}

pub struct JobCtx {
    pub usb: Arc<dyn LocalUsb>,
    pub store: Arc<dyn ReceiverSource>,
    pub radio: Arc<dyn Radio>,
    pub progress: Arc<dyn Fn(JobStep) + Send + Sync>,
}

impl JobCtx {
    fn step(&self, s: impl Into<String>) {
        (self.progress)(JobStep::Step(s.into()))
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.map_err(|e| format!("internal: {e}"))
}

/// Open a session with `connector` and send the sealed `EnterBootloader`.
/// Shared by `hidcast bootloader` / `flash --update` and the window.
pub async fn enter_bootloader_over_link(
    connector: Box<dyn Connector>,
    cfg: LinkConfig,
    log: impl Fn(String) + Send + 'static,
) -> Result<(), String> {
    let (link, mut events) = Link::spawn(super::DynConnector(connector), cfg, None);
    let logger = tokio::spawn(async move {
        while let Some(e) = events.recv().await {
            match e {
                LinkEvent::Connecting { attempt } if attempt > 1 => log(format!("retrying (attempt {attempt})...")),
                LinkEvent::Disconnected(r) => log::info!("link: {r}"),
                LinkEvent::Error(m) => log(format!("link: {m}")),
                _ => {}
            }
        }
    });
    let r = async {
        link.wait_active(Duration::from_secs(30))
            .await
            .map_err(|e| format!("could not open a Bluetooth session to the receiver: {e}"))?;
        link.enter_bootloader().await.map_err(|e| format!("EnterBootloader over Bluetooth: {e}"))
    }
    .await;
    link.shutdown().await;
    logger.abort();
    r
}

/// Put a running receiver into its bootloader, by the path [`update_path`]
/// picks, and wait for the bootloader. Returns it unchanged if it already is
/// one.
async fn ensure_bootloader(ctx: &JobCtx, req: &JobRequest) -> Result<Detected, String> {
    let (serial, info) = match &req.start {
        Detected::Bootloader { .. } => return Ok(req.start.clone()),
        Detected::Running { serial, info } => (serial.clone(), info.clone()),
    };
    let flavor = info.as_ref().ok().and_then(|i| i.flavor);
    let key = req.old.as_ref().map(|o| (o.dev_id, o.psk));
    let path = update_path(flavor, key.is_some());
    let try_ble = |why: String| async move {
        let Some((dev_id, psk)) = key else { return Err(format!("{why}. {MANUAL_BOOTLOADER}")) };
        ctx.step("Asking the receiver over Bluetooth to restart in update mode…");
        ble_enter_bootloader(ctx, dev_id, psk, req.link_tweak.clone()).await.map_err(|e| format!("{e}. {MANUAL_BOOTLOADER}"))
    };
    match path {
        UpdatePath::Ready => {}
        UpdatePath::Manual => return Err(MANUAL_BOOTLOADER.into()),
        UpdatePath::Ble => try_ble("release firmware".into()).await?,
        UpdatePath::Usb | UpdatePath::UsbThenBle => {
            ctx.step("Restarting the receiver in update mode…");
            let usb = ctx.usb.clone();
            let s = serial.clone();
            match blocking(move || usb.enter_bootloader_usb(s.as_deref())).await? {
                Ok(()) => {}
                Err(UsbBootloaderError::Refused) => try_ble("The receiver refused the USB request".into()).await?,
                Err(UsbBootloaderError::Failed(e)) => try_ble(format!("USB request failed: {e}")).await?,
            }
        }
    }
    ctx.step("Waiting for update mode…");
    let usb = ctx.usb.clone();
    let (board, t) = (req.board.clone(), req.bootloader_timeout);
    blocking(move || usb.wait_bootloader(Some(&board), t))
        .await?
        .map_err(|e| format!("The receiver didn't reach update mode ({e}). {MANUAL_BOOTLOADER}"))
}

async fn ble_enter_bootloader(ctx: &JobCtx, dev_id: u64, psk: Psk, tweak: Option<super::LinkTweak>) -> Result<(), String> {
    let rx = ReceiverInfo { dev_id, psk, ..Default::default() };
    let c = ctx.radio.connector(&rx).await?;
    let mut cfg = LinkConfig::new(dev_id, psk);
    cfg.reconnect = false;
    if let Some(t) = tweak {
        t(&mut cfg);
    }
    match enter_bootloader_over_link(c, cfg, |m| log::info!("{m}")).await {
        Ok(()) => Ok(()),
        // The ack can be lost when the receiver resets first: the caller
        // looks for the bootloader anyway.
        Err(e) if e.contains("acknowledge") => {
            log::info!("{e}; looking for the bootloader anyway");
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// Undoes the key-store change of a failed setup: removes the new key and
/// puts the old one back. Dropping it armed (the job was cancelled before
/// the write started) rolls back too.
struct Rollback {
    store: Arc<dyn ReceiverSource>,
    new_id: u64,
    old: Option<(ReceiverInfo, String)>,
    armed: bool,
}

impl Rollback {
    fn run(&mut self) {
        if !std::mem::take(&mut self.armed) {
            return;
        }
        if let Err(e) = self.store.forget(self.new_id) {
            log::warn!("rollback: could not remove the unused key {:016x}: {e}", self.new_id);
        }
        if let Some((o, board)) = &self.old {
            let r = self.store.add(o, board).and_then(|()| save_prefs(&*self.store, o));
            if let Err(e) = r {
                log::warn!("rollback: could not restore {:?}: {e}", o.name);
            }
        }
    }
}

/// Store `rx`'s layout, and its target OS and swap settings when not automatic.
fn save_prefs(store: &dyn ReceiverSource, rx: &ReceiverInfo) -> Result<(), String> {
    store.set_layout(rx.dev_id, rx.layout)?;
    if rx.os_override.is_some() {
        store.set_target_os(rx.dev_id, rx.os_override)?;
    }
    if rx.swap != super::SwapSetting::Auto {
        store.set_swap(rx.dev_id, rx.swap)?;
    }
    if rx.typing != super::typing::TypeOptions::default() {
        store.set_typing(rx.dev_id, rx.typing)?;
    }
    Ok(())
}

impl Drop for Rollback {
    fn drop(&mut self) {
        self.run();
    }
}

fn new_key() -> Result<KeyPage, String> {
    let mut psk = [0u8; 32];
    getrandom::fill(&mut psk).map_err(|e| format!("random number generator failed: {e}"))?;
    let dev_id = getrandom::u64().map_err(|e| format!("random number generator failed: {e}"))?;
    Ok(KeyPage { dev_id, psk })
}

/// Run a setup or update to the end. Ok = the message for the panel.
pub async fn run_job(ctx: JobCtx, req: JobRequest) -> Result<String, String> {
    let target = ensure_bootloader(&ctx, &req).await?;
    let is_dfu = matches!(target, Detected::Bootloader { kind: BootloaderKind::NordicDfu, .. });

    let mut rollback = None;
    let mode = match req.kind {
        LocalJobKind::Update if is_dfu => {
            // The DFU bootloader erases the key page: re-send the known key.
            let o = req.old.as_ref().ok_or("A firmware-only update of this board needs its key. Set it up again instead.")?;
            WriteMode::Provision(KeyPage { dev_id: o.dev_id, psk: o.psk })
        }
        LocalJobKind::Update => WriteMode::Update,
        LocalJobKind::SetUp => {
            let k = new_key()?;
            let name = req.name.trim();
            if name.is_empty() {
                return Err("Give the receiver a name.".into());
            }
            // Store the key BEFORE writing, so a written board is never
            // orphaned; roll back if the write fails.
            let mut rb = Rollback {
                store: ctx.store.clone(),
                new_id: k.dev_id,
                old: req.old.clone().map(|o| (o, req.old_board.clone())),
                armed: true,
            };
            if let Some(o) = &req.old {
                ctx.store.forget(o.dev_id).map_err(|e| format!("Could not replace the old key: {e}"))?;
            }
            // A new key for a known receiver keeps its target settings.
            let old = req.old.as_ref();
            let rx = ReceiverInfo {
                dev_id: k.dev_id,
                psk: k.psk,
                name: name.to_string(),
                layout: req.layout,
                os_override: old.and_then(|o| o.os_override),
                swap: old.map(|o| o.swap).unwrap_or_default(),
                typing: old.map(|o| o.typing).unwrap_or_default(),
            };
            let saved = ctx.store.add(&rx, &req.board).and_then(|()| save_prefs(&*ctx.store, &rx));
            if let Err(e) = saved {
                rb.run();
                return Err(format!("Could not save the key: {e}"));
            }
            rollback = Some(rb);
            let running = match &req.start {
                Detected::Running { info: Ok(i), .. } => Some(i),
                _ => None,
            };
            let kind = match &target {
                Detected::Bootloader { kind, .. } => *kind,
                Detected::Running { .. } => BootloaderKind::Uf2,
            };
            if key_only(running, ctx.usb.bundled(&req.board).as_ref(), kind) {
                WriteMode::KeyOnly(k)
            } else {
                WriteMode::Provision(k)
            }
        }
    };

    ctx.step(if matches!(mode, WriteMode::KeyOnly(_)) { "Writing the new key…" } else { "Writing firmware…" });
    (ctx.progress)(JobStep::Fraction(0.));
    // From here a cancelled job keeps the key: the board may have it.
    if let Some(rb) = rollback.as_mut() {
        rb.armed = false;
    }
    let usb = ctx.usb.clone();
    let progress = ctx.progress.clone();
    let p2 = progress.clone();
    let (t2, board, m2) = (target.clone(), req.board.clone(), mode.clone());
    let written = blocking(move || usb.write(&t2, &board, &m2, &mut |f| p2(JobStep::Fraction(f)))).await.and_then(|r| r);
    if let Err(e) = written {
        if let Some(rb) = rollback.as_mut() {
            rb.armed = true;
            rb.run();
        }
        return Err(format!("Writing failed: {e}"));
    }

    progress(JobStep::Step("Waiting for the receiver to restart…".into()));
    let usb = ctx.usb.clone();
    let t = req.restart_timeout;
    let info = match blocking(move || usb.wait_running(t)).await? {
        Ok(i) => i,
        Err(e) => return Err(format!("The firmware was written, but the receiver didn't start: {e}")),
    };
    match mode.key() {
        Some(k) if info.dev_id != Some(k.dev_id) => {
            if let Some(rb) = rollback.as_mut() {
                rb.armed = true;
                rb.run();
            }
            Err("The receiver restarted without the new key. Try again.".into())
        }
        _ => Ok(match req.kind {
            LocalJobKind::SetUp => "Done. Unplug it and plug it into the computer you want to control.".into(),
            LocalJobKind::Update => format!("Updated to {}.", fw_text(Some(info.version), info.flavor)),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rx(id: u64, name: &str) -> ReceiverInfo {
        ReceiverInfo { dev_id: id, psk: [1; 32], name: name.into(), layout: Layout::EnGb, ..Default::default() }
    }
    fn running(id: Option<u64>, flavor: Flavor, v: (u8, u8, u8)) -> Detected {
        Detected::Running {
            serial: Some("S1".into()),
            info: Ok(FwInfo { dev_id: id, version: v, flavor: Some(flavor), board: "nicenano".into(), last_reset: ResetInfo::default() }),
        }
    }
    fn bundled(_: &str) -> Option<BundledInfo> {
        Some(BundledInfo { version: Some((0, 2, 0)), flavor: Some(Flavor::Release) })
    }

    #[test]
    fn names() {
        assert_eq!(default_receiver_name([]), "HIDCast");
        assert_eq!(default_receiver_name(["bench-1"]), "HIDCast");
        assert_eq!(default_receiver_name(["HIDCast"]), "HIDCast 2");
        assert_eq!(default_receiver_name(["hidcast", "HIDCast 2", "HIDCast 4"]), "HIDCast 3");
    }

    #[test]
    fn paths() {
        assert_eq!(update_path(Some(Flavor::Dev), false), UpdatePath::Usb);
        assert_eq!(update_path(Some(Flavor::Dev), true), UpdatePath::Usb);
        assert_eq!(update_path(Some(Flavor::Release), true), UpdatePath::Ble);
        assert_eq!(update_path(Some(Flavor::Release), false), UpdatePath::Manual);
        assert_eq!(update_path(None, true), UpdatePath::UsbThenBle);
        assert_eq!(update_path(None, false), UpdatePath::Usb);
    }

    #[test]
    fn resolve_kinds() {
        let p = KeyPlatform::Mac;
        let rs = [rx(5, "HIDCast"), rx(6, "Line 4")];
        assert!(resolve(&[], &rs, None, &bundled, p).is_none());

        let d = resolve(&[running(Some(5), Flavor::Release, (0, 2, 0))], &rs, Some(5), &bundled, p).unwrap();
        assert_eq!(d.kind, LocalKind::Known);
        assert!(d.is_target);
        assert!(!d.update_recommended);
        assert_eq!(d.update_path, UpdatePath::Ble);
        assert_eq!(d.name.as_deref(), Some("HIDCast"));
        assert_eq!(d.layout, Some(Layout::EnGb));
        assert_eq!(d.default_name, "HIDCast 2");
        assert_eq!(d.summary, "HIDCast receiver is plugged into this Mac.");

        // Another receiver selected: not the target.
        let d = resolve(&[running(Some(5), Flavor::Dev, (0, 2, 0))], &rs, Some(6), &bundled, p).unwrap();
        assert!(!d.is_target);
        assert!(d.update_recommended, "flavor differs");

        let d = resolve(&[running(Some(9), Flavor::Release, (0, 1, 0))], &rs, Some(9), &bundled, p).unwrap();
        assert_eq!(d.kind, LocalKind::UnknownKey);
        assert!(!d.is_target, "an unknown key can't be the selected target");
        assert!(d.update_recommended);
        assert_eq!(d.update_path, UpdatePath::Manual);

        let d = resolve(&[running(None, Flavor::Dev, (0, 2, 0))], &rs, None, &bundled, p).unwrap();
        assert_eq!(d.kind, LocalKind::NoKey);

        let boot = Detected::Bootloader { kind: BootloaderKind::Uf2, location: "/Volumes/NICENANO".into(), board: Some("nicenano".into()), model: Some("nice!nano".into()) };
        let d = resolve(std::slice::from_ref(&boot), &rs, None, &bundled, p).unwrap();
        assert_eq!(d.kind, LocalKind::New(BootloaderKind::Uf2));
        assert!(d.can_write());
        let d = resolve(std::slice::from_ref(&boot), &rs, None, &|_| None, p).unwrap();
        assert!(!d.can_write(), "no bundled firmware");

        let other = Detected::Bootloader { kind: BootloaderKind::Uf2, location: "/Volumes/X".into(), board: None, model: None };
        let d = resolve(std::slice::from_ref(&other), &rs, None, &bundled, p).unwrap();
        assert_eq!(d.kind, LocalKind::UnsupportedBoard);

        // The target wins over the others.
        let d = resolve(&[boot, running(Some(6), Flavor::Release, (0, 2, 0)), other], &rs, Some(6), &bundled, p).unwrap();
        assert!(d.is_target);
        assert_eq!(d.others, 2);
    }

    #[test]
    fn key_only_when_firmware_is_current() {
        let fw = |v, f| FwInfo { dev_id: Some(5), version: v, flavor: f, board: "nicenano".into(), last_reset: ResetInfo::default() };
        let b = BundledInfo { version: Some((0, 2, 0)), flavor: Some(Flavor::Release) };
        let uf2 = BootloaderKind::Uf2;
        assert!(key_only(Some(&fw((0, 2, 0), Some(Flavor::Release))), Some(&b), uf2));
        assert!(!key_only(Some(&fw((0, 1, 0), Some(Flavor::Release))), Some(&b), uf2), "outdated");
        assert!(!key_only(Some(&fw((0, 2, 0), Some(Flavor::Dev))), Some(&b), uf2), "other flavor");
        assert!(!key_only(Some(&fw((0, 2, 0), None)), Some(&b), uf2), "flavor unknown");
        assert!(!key_only(Some(&fw((0, 2, 0), Some(Flavor::Release))), Some(&b), BootloaderKind::NordicDfu), "DFU needs the app");
        assert!(!key_only(None, Some(&b), uf2), "already in the bootloader: firmware unknown");
        assert!(!key_only(Some(&fw((0, 2, 0), Some(Flavor::Release))), None, uf2));
        let nb = BundledInfo { version: None, flavor: Some(Flavor::Release) };
        assert!(!key_only(Some(&fw((0, 2, 0), Some(Flavor::Release))), Some(&nb), uf2), "bundled version unknown");
    }

    #[test]
    fn reset_problems() {
        let mut d = running(Some(5), Flavor::Release, (0, 2, 0));
        if let Detected::Running { info: Ok(i), .. } = &mut d {
            i.last_reset = ResetInfo { resetreas: ResetInfo::DOG, panic: false };
        }
        let v = resolve(&[d], &[rx(5, "a")], None, &bundled, KeyPlatform::Other).unwrap();
        assert!(v.reset_problem);
        assert!(v.reset_text().unwrap().starts_with("Watchdog"));
    }
}
