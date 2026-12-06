//! Control mode: BLE `scan`, one-shot `send`, and full KVM `connect` (a text
//! front-end over [`crate::controller::Controller`]), plus the desktop
//! implementations of the controller's injected dependencies.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use hidcast_capture::{HotkeyConfig, RouterConfig, check_permissions, default_backend, parse_chord, secure_input_active};
use hidcast_link::ble::{self, BleConnector, FoundKind};
use hidcast_link::{Connector, Layout, Link, LinkConfig, LinkError, LinkEvent};
use hidcast_proto::crypto::Psk;
use hidcast_proto::hid::led;
use hidcast_proto::msg::DeviceStatus;

use crate::controller::{
    self, Controller, MacroProvider, ControllerConfig, Deps, PermissionProblem, Permissions, Phase, Radio, ReceiverInfo,
    ReceiverSource, ScanHit, SwapSetting, TargetOs, UiState, banner,
};
use crate::controller::macros::MacroEntry;
use crate::controller::typing::{Speed, TypeOptions};
use crate::store::{KeyStore, dev_id_hex};
use hidcast_macros::MacroSet;

#[derive(clap::Args, Debug)]
pub struct ScanArgs {
    /// Seconds to scan.
    #[arg(long, default_value_t = 5.0)]
    pub timeout: f64,
    /// Diagnostics: list every Bluetooth advertiser the OS reports, not just
    /// HIDCast receivers.
    #[arg(long)]
    pub all: bool,
}

#[derive(clap::Args, Debug)]
pub struct ReceiverArg {
    /// Receiver name or dev_id (prefix). Default: the only known receiver.
    #[arg(long, short)]
    pub receiver: Option<String>,
}

#[derive(clap::Args, Debug)]
#[command(group(clap::ArgGroup::new("what").required(true).args(["text", "chord", "keys", "identify"])))]
pub struct SendArgs {
    #[command(flatten)]
    pub sel: ReceiverArg,
    /// Type this text on the target (needs the target's --layout).
    #[arg(long)]
    pub text: Option<String>,
    /// Press and release one chord, e.g. "Ctrl+Alt+Del" or "Win+R".
    #[arg(long)]
    pub chord: Option<String>,
    /// Space-separated chords/keys pressed one after another, e.g. "Win+R Esc Enter".
    #[arg(long)]
    pub keys: Option<String>,
    /// Blink the receiver's LED.
    #[arg(long)]
    pub identify: bool,
    /// Target keyboard layout for --text.
    #[arg(long, default_value = "en-US")]
    pub layout: String,
    /// Pause after each key press and release while typing, in ms.
    #[arg(long, default_value_t = 10)]
    pub key_delay: u64,
    /// Wait this many seconds after connecting before sending (to focus a field).
    #[arg(long, default_value_t = 0)]
    pub delay: u64,
    /// Give up connecting after this many seconds.
    #[arg(long, default_value_t = 30)]
    pub connect_timeout: u64,
}

#[derive(clap::Args, Debug)]
pub struct ConnectArgs {
    #[command(flatten)]
    pub sel: ReceiverArg,
    /// Grab toggle: "double-tap RAlt" (default), "double-tap RCtrl", or a chord like "Ctrl+Alt+Space".
    #[arg(long)]
    pub hotkey: Option<String>,
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().context("starting tokio")
}

fn ble_hint(e: LinkError) -> anyhow::Error {
    let mut msg = format!("{e}");
    if cfg!(target_os = "macos") {
        msg.push_str(
            "\n(on macOS, allow Bluetooth for this app or the terminal running it in \
             System Settings → Privacy & Security → Bluetooth)",
        );
    } else if cfg!(target_os = "linux") {
        msg.push_str("\n(on Linux, BlueZ must be running and the adapter powered: `bluetoothctl power on`)");
    }
    anyhow!(msg)
}

struct Picked {
    dev_id: u64,
    psk: Psk,
    name: String,
}

fn pick(store: &KeyStore, sel: &ReceiverArg) -> Result<Picked> {
    let meta = match &sel.receiver {
        Some(s) => store.find(s)?,
        None => {
            let mut all = store.list()?;
            match all.len() {
                0 => bail!("no receivers in the key store; provision one with `hidcast flash`"),
                1 => all.pop().unwrap(),
                n => {
                    let names: Vec<_> = all.iter().map(|r| r.name.as_str()).collect();
                    bail!("{n} receivers known ({}); choose one with --receiver", names.join(", "))
                }
            }
        }
    };
    let dev_id = meta.dev_id()?;
    let psk = store
        .psk(dev_id)?
        .ok_or_else(|| anyhow!("no key for receiver {:?} in {}", meta.name, store.describe()))?;
    Ok(Picked { dev_id, psk, name: meta.name })
}

// -------------------------------------------------------------------- scan ---

pub fn scan(a: &ScanArgs, store: &KeyStore) -> Result<()> {
    let metas = store.list()?;
    let mut known = Vec::new();
    for m in &metas {
        let id = m.dev_id()?;
        match store.psk(id)? {
            Some(psk) => known.push((id, psk)),
            None => eprintln!("warning: no key for {:?} ({}); it can't be recognised", m.name, m.dev_id),
        }
    }
    let secs = a.timeout.max(0.5);
    if a.all {
        eprintln!("Scanning for every Bluetooth advertiser for {secs:.1} s...");
        let all = runtime()?.block_on(ble::scan_raw(Duration::from_secs_f64(secs))).map_err(ble_hint)?;
        println!("{} advertiser(s) seen", all.len());
        for d in &all {
            let tag = match (d.hidcast_service, d.hidcast_mfg) {
                (true, true) => "  <- HIDCast (service + data)",
                (true, false) => "  <- HIDCast service, NO manufacturer data (scan response missing?)",
                (false, true) => "  <- HIDCast data, NO service UUID",
                _ => "",
            };
            let mfg: Vec<String> = d.manufacturer.iter().map(|(c, n)| format!("{c:04x}:{n}B")).collect();
            println!(
                "  {:<17} {:>4} dBm  {:<20} services={} mfg=[{}]{tag}",
                d.address,
                d.rssi.map(|r| r.to_string()).unwrap_or_else(|| "?".into()),
                d.name.as_deref().unwrap_or("-"),
                d.services.len(),
                mfg.join(" ")
            );
        }
        return Ok(());
    }
    eprintln!("Scanning for HIDCast receivers for {secs:.1} s...");
    let found = runtime()?.block_on(ble::scan(&known, Duration::from_secs_f64(secs))).map_err(ble_hint)?;
    let rssi = |r: Option<i16>| r.map(|v| format!("{v} dBm")).unwrap_or_else(|| "? dBm".into());
    let mut mine: Vec<_> = Vec::new();
    let mut other = Vec::new();
    for f in &found {
        match f.kind {
            FoundKind::Known { dev_id } => mine.push((dev_id, f)),
            _ => other.push(f),
        }
    }
    println!("Your receivers:");
    if mine.is_empty() {
        println!("  (none in range)");
    }
    for (id, f) in &mine {
        let name = metas.iter().find(|m| m.dev_id == dev_id_hex(*id)).map(|m| m.name.as_str()).unwrap_or("?");
        println!("  {name:<24} dev_id {}  RSSI {}", dev_id_hex(*id), rssi(f.rssi));
    }
    if !other.is_empty() {
        println!("Other HIDCast receivers (not in your key store):");
        for f in other {
            let what = match f.kind {
                FoundKind::Unprovisioned => "unprovisioned".to_string(),
                FoundKind::Unknown { proto: Some(p) } if p != hidcast_proto::PROTO_VERSION => {
                    format!("protocol v{p} (this app speaks v{})", hidcast_proto::PROTO_VERSION)
                }
                FoundKind::Unknown { .. } => "unknown key".to_string(),
                FoundKind::Known { .. } => unreachable!(),
            };
            println!("  {:<24} {what}  RSSI {}", f.local_name.as_deref().unwrap_or("(no name)"), rssi(f.rssi));
        }
    }
    Ok(())
}

// -------------------------------------------------------------------- send ---

/// What the link reported while a one-shot command ran, for its error
/// messages.
#[derive(Default)]
pub(crate) struct LinkSeen {
    /// Why the link last went down.
    disconnect: Option<String>,
    /// The target's USB state as the receiver last reported it.
    usb: Option<DeviceStatus>,
}

/// Prints connection progress and collects what error messages need.
pub(crate) fn spawn_event_logger(
    rt: &tokio::runtime::Runtime,
    mut events: tokio::sync::mpsc::UnboundedReceiver<LinkEvent>,
) -> Arc<Mutex<LinkSeen>> {
    let seen = Arc::new(Mutex::new(LinkSeen::default()));
    let s = seen.clone();
    rt.spawn(async move {
        while let Some(e) = events.recv().await {
            match &e {
                LinkEvent::Connecting { attempt } if *attempt > 1 => eprintln!("  retrying (attempt {attempt})..."),
                LinkEvent::Disconnected(r) => {
                    log::info!("link: {r}");
                    let mut s = s.lock().unwrap();
                    s.disconnect = Some(r.to_string());
                    // Reported per session.
                    s.usb = None;
                }
                LinkEvent::Status(st) => {
                    log::info!("target: {st:?}");
                    s.lock().unwrap().usb = Some(*st);
                }
                LinkEvent::Error(e) => eprintln!("  link error: {e}"),
                LinkEvent::Leds(v) => log::info!("target LEDs: {}", leds(*v)),
                other => log::debug!("link event {other:?}"),
            }
        }
    });
    seen
}

/// A failed send, as the user should read it. The receiver answers a Sync
/// only once the keys before it reached the target, so a Sync that timed
/// out means they did not: say why, when the receiver reported a reason
/// (the target is asleep, or nothing is on its USB side), not just that a
/// wait ran out.
pub(crate) fn send_error(e: anyhow::Error, seen: &Mutex<LinkSeen>) -> anyhow::Error {
    let link = e.downcast_ref::<LinkError>().or_else(|| match e.downcast_ref::<hidcast_macros::MacroError>() {
        Some(hidcast_macros::MacroError::Link(l)) => Some(l),
        _ => None,
    });
    match link {
        Some(LinkError::Timeout(_)) => anyhow!("Sending stopped. {}", controller::copy::not_delivered(seen.lock().unwrap().usb)),
        _ => e,
    }
}

pub fn send(a: &SendArgs, store: &KeyStore) -> Result<()> {
    let p = pick(store, &a.sel)?;
    let layout: Layout = a.layout.parse()?;
    // Validate everything before touching the radio.
    if let Some(t) = &a.text {
        layout.strokes(t)?;
    }
    let chord = a.chord.as_deref().map(parse_chord_arg).transpose()?;
    let seq: Option<Vec<_>> =
        a.keys.as_deref().map(|k| k.split_whitespace().map(parse_chord_arg).collect::<Result<_>>()).transpose()?;

    let rt = runtime()?;
    let mut cfg = LinkConfig::new(p.dev_id, p.psk);
    cfg.key_delay = Duration::from_millis(a.key_delay);
    eprintln!("Connecting to {:?} ({})...", p.name, dev_id_hex(p.dev_id));
    rt.block_on(async {
        let connector = BleConnector::new(p.dev_id, p.psk).await.map_err(ble_hint)?;
        let (link, events) = Link::spawn(connector, cfg, None);
        let seen = spawn_event_logger(&rt, events);
        let r = async {
            if let Err(e) = link.wait_active(Duration::from_secs(a.connect_timeout)).await {
                let why = seen.lock().unwrap().disconnect.clone();
                return Err(match why {
                    Some(w) => anyhow!("could not connect: {e} (last: {w})"),
                    None => anyhow!("could not connect: {e}"),
                });
            }
            eprintln!("Connected; session active.");
            for left in (1..=a.delay).rev() {
                eprint!("\rsending in {left}s... focus the target field ");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            if a.delay > 0 {
                eprintln!();
            }
            if a.identify {
                link.identify();
                link.sync().await?;
                println!("Identify sent: the receiver's LED should blink.");
            }
            if let Some(c) = &chord {
                link.send_chord(c).await?;
                println!("Sent chord {}.", a.chord.as_deref().unwrap_or(""));
            }
            if let Some(seq) = &seq {
                for c in seq {
                    link.send_chord(c).await?;
                }
                println!("Sent {} key(s).", seq.len());
            }
            if let Some(t) = &a.text {
                link.type_text(t, layout).await?;
                println!("Typed {} character(s).", t.chars().count());
            }
            anyhow::Ok(())
        }
        .await;
        link.shutdown().await;
        r.map_err(|e| send_error(e, &seen))
    })
}

#[derive(clap::Args, Debug)]
pub struct LinkTestArgs {
    #[command(flatten)]
    pub sel: ReceiverArg,
    /// Stay connected this many seconds.
    #[arg(long, default_value_t = 10)]
    pub seconds: u64,
    /// Give up connecting after this many seconds.
    #[arg(long, default_value_t = 30)]
    pub connect_timeout: u64,
}

/// `link-test`: connect, print the receiver's link-quality (RSSI) reports
/// and status for a while, disconnect. Sends nothing but the handshake and
/// heartbeats, so nothing reaches the target.
pub fn link_test(a: &LinkTestArgs, store: &KeyStore) -> Result<()> {
    let p = pick(store, &a.sel)?;
    let rt = runtime()?;
    eprintln!("Connecting to {:?} ({})...", p.name, dev_id_hex(p.dev_id));
    rt.block_on(async {
        let connector = BleConnector::new(p.dev_id, p.psk).await.map_err(ble_hint)?;
        let (link, mut events) = Link::spawn(connector, LinkConfig::new(p.dev_id, p.psk), None);
        let start = tokio::time::Instant::now();
        let mut active_at = None;
        let mut reports = 0u32;
        let connect_by = start + Duration::from_secs(a.connect_timeout);
        loop {
            let until = match active_at {
                Some(t) => t + Duration::from_secs(a.seconds),
                None => connect_by,
            };
            let e = match tokio::time::timeout_at(until, events.recv()).await {
                Ok(Some(e)) => e,
                Ok(None) => break,
                Err(_) if active_at.is_none() => {
                    link.shutdown().await;
                    bail!("could not connect within {} s", a.connect_timeout);
                }
                Err(_) => break,
            };
            let t = start.elapsed().as_secs_f64();
            match e {
                LinkEvent::Active => {
                    active_at = Some(tokio::time::Instant::now());
                    println!("[{t:6.2}s] session active; listening for {} s", a.seconds);
                }
                LinkEvent::LinkQuality(rssi) => {
                    reports += 1;
                    println!("[{t:6.2}s] link quality: {rssi} dBm ({}/4 bars)", controller::rssi_bars(rssi));
                }
                LinkEvent::Status(st) => println!("[{t:6.2}s] receiver USB status: {st:?}"),
                LinkEvent::Leds(v) => println!("[{t:6.2}s] target LEDs: {}", leds(v)),
                LinkEvent::Disconnected(r) => println!("[{t:6.2}s] disconnected: {r}"),
                LinkEvent::Error(m) => println!("[{t:6.2}s] link error: {m}"),
                LinkEvent::Stopped => break,
                other => log::debug!("link event {other:?}"),
            }
        }
        link.shutdown().await;
        if reports == 0 {
            println!("No link-quality reports (receiver firmware too old?).");
        }
        anyhow::Ok(())
    })
}

fn parse_chord_arg(s: &str) -> Result<Vec<hidcast_capture::HidKey>> {
    parse_chord(s).ok_or_else(|| anyhow!("can't parse key/chord {s:?} (examples: \"Ctrl+Alt+Del\", \"Win+R\", \"F12\")"))
}

fn leds(v: u8) -> String {
    let on = |b: u8| if v & b != 0 { "on" } else { "off" };
    format!("Caps {}, Num {}, Scroll {}", on(led::CAPS_LOCK), on(led::NUM_LOCK), on(led::SCROLL_LOCK))
}

// ----------------------------------------------------------------- connect ---

fn check_capture_permissions() -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let p = hidcast_capture::mac_permissions();
        if !p.granted() {
            let p = hidcast_capture::mac_request_permissions();
            if !p.granted() {
                bail!(
                    "HIDCast needs to capture your keyboard and mouse.\n\
                     Open System Settings → Privacy & Security and enable this app (or your terminal) under:\n\
                     {}{}\
                     Then quit and restart it (macOS applies these permissions on restart).",
                    if p.input_monitoring { "" } else { "  • Input Monitoring\n" },
                    if p.accessibility { "" } else { "  • Accessibility\n" },
                );
            }
        }
    }
    check_permissions().map_err(|e| {
        let extra = if cfg!(target_os = "linux") {
            "\nAdd yourself to the `input` group (`sudo usermod -aG input $USER`, then log in again) \
             or install the HIDCast udev rule. Note this grants keylogger-level access."
        } else {
            ""
        };
        anyhow!("cannot capture input: {e}{extra}")
    })
}

/// `hidcast connect`: a text front-end over the [`Controller`].
pub fn connect(a: &ConnectArgs, store: &KeyStore) -> Result<()> {
    let p = pick(store, &a.sel)?;
    let hotkey = match &a.hotkey {
        Some(s) => HotkeyConfig::parse(s).map_err(|e| anyhow!("bad --hotkey {s:?}: {e}"))?,
        None => HotkeyConfig::default(),
    };
    check_capture_permissions()?;
    let meta = store.find_by_dev_id(p.dev_id)?;
    let rx = ReceiverInfo {
        dev_id: p.dev_id,
        psk: p.psk,
        name: p.name.clone(),
        layout: meta.as_ref().map(layout_for).unwrap_or_default(),
        os_override: meta.as_ref().and_then(crate::store::os_override),
        swap: SwapSetting::from_stored(meta.as_ref().and_then(|m| m.swap_cmd_ctrl)),
        typing: meta.as_ref().map(typing_for).unwrap_or_default(),
    };
    let backend = default_backend();
    let backend_name = backend.name();
    let deps = Deps {
        backend: Some(backend),
        permissions: Arc::new(DesktopPermissions),
        session: desktop_session(),
        radio: Arc::new(BleRadio),
        receivers: Arc::new(FixedReceivers(vec![rx])),
        // No macros here (see `macro_keys` below), so none are loaded.
        macros: Arc::new(controller::NoMacros),
        // Refuses to take control while this receiver is on our own USB.
        local: Arc::new(crate::dongle::DesktopUsb::default()),
        app: Arc::new(controller::NoAppStore),
    };
    let cfg = ControllerConfig {
        router: RouterConfig { hotkey: hotkey.clone(), ..Default::default() },
        initial: Some(p.dev_id),
        hotkey_from_args: true,
        // A macro needs a confirmation before it first runs, and this
        // front-end reads nothing but Ctrl+C: it could never give one.
        // `hidcast send --macro` asks on the terminal instead.
        macro_keys: false,
        ..Default::default()
    };
    let mut ctl = Controller::spawn(cfg, deps).context("starting the controller")?;
    let mut notices = ctl.take_notices().expect("notices");
    let mut state = ctl.subscribe();

    println!("HIDCast control mode: target {:?} ({}), capture {backend_name}", p.name, dev_id_hex(p.dev_id));
    println!("  {hotkey}            grab: keyboard and mouse go to the target");
    println!("  while grabbed, {hotkey} enters the command layer, then:");
    println!("    {hotkey} / Esc / wait 1.5 s   release");
    println!("    Del or Backspace         send Ctrl+Alt+Del (Force Quit on a Mac target)");
    println!("    L                        lock the target (Win+L, or Ctrl+Cmd+Q on a Mac)");
    println!("  {}", hidcast_capture::Router::emergency_help());
    println!("  Ctrl+C (while released)    quit");
    println!("  Macros don't run in this mode. Use `hidcast send --macro NAME|SLOT`, or the HIDCast window.");

    let fatal = ctl.runtime().block_on(async {
        let mut last_phase: Option<std::mem::Discriminant<Phase>> = None;
        loop {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => return None,
                Some(n) = notices.recv() => {
                    if n.warn { eprintln!("{}", n.text) } else { println!("{}", n.text) }
                }
                r = state.changed() => {
                    if r.is_err() {
                        return None;
                    }
                    let s = state.borrow_and_update().clone();
                    let d = std::mem::discriminant(&s.phase);
                    if last_phase != Some(d) {
                        last_phase = Some(d);
                        if let Some(line) = status_line(&s) {
                            println!("{line}");
                        }
                    }
                    if s.link_stopped || s.stopped {
                        return s.link_detail.clone();
                    }
                }
            }
        }
    });

    println!("Shutting down: releasing everything on the target...");
    ctl.shutdown();
    println!("Bye.");
    match fatal {
        Some(why) => bail!("link stopped: {why}"),
        None => Ok(()),
    }
}

/// One `[status]` line per phase for the CLI (grab/release have their own
/// `==` lines from the controller).
fn status_line(s: &UiState) -> Option<String> {
    banner::status_text(s).map(|t| format!("[status] {t}"))
}

// ---------------------------------------------------- desktop controller deps ---

/// BLE via btleplug.
pub struct BleRadio;

#[async_trait::async_trait]
impl Radio for BleRadio {
    async fn connector(&self, rx: &ReceiverInfo) -> Result<Box<dyn Connector>, String> {
        let c = BleConnector::new(rx.dev_id, rx.psk).await.map_err(|e| format!("{:#}", ble_hint(e)))?;
        Ok(Box::new(c))
    }

    async fn scan(&self, known: &[(u64, Psk)], dur: Duration) -> Result<Vec<ScanHit>, String> {
        let found = ble::scan(known, dur).await.map_err(|e| format!("{:#}", ble_hint(e)))?;
        Ok(found.into_iter().filter_map(|f| scan_hit(f.kind, f.local_name, f.rssi)).collect())
    }
}

/// What the window lists for one peripheral a search turned up.
///
/// One that sent no HIDCast advertising data is left out. That is not
/// another receiver: the OS also reports the receiver this computer is
/// connected to, from its cache and without that data, and it would show
/// up as a nearby receiver with an unknown key (seen on macOS).
fn scan_hit(kind: FoundKind, name: Option<String>, rssi: Option<i16>) -> Option<ScanHit> {
    let name = name.unwrap_or_else(|| "(no name)".into());
    Some(match kind {
        FoundKind::Known { dev_id } => ScanHit { dev_id: Some(dev_id), rssi, label: name },
        FoundKind::Unprovisioned => ScanHit { dev_id: None, rssi, label: format!("{name} (unprovisioned)") },
        FoundKind::Unknown { proto: None } => return None,
        FoundKind::Unknown { proto: Some(_) } => ScanHit { dev_id: None, rssi, label: format!("{name} (not in your key store)") },
    })
}

/// This OS's capture permission checks.
pub struct DesktopPermissions;

impl Permissions for DesktopPermissions {
    fn check(&self) -> Vec<PermissionProblem> {
        #[cfg(target_os = "macos")]
        {
            let p = hidcast_capture::mac_permissions();
            let mut v = Vec::new();
            if !p.input_monitoring {
                v.push(PermissionProblem::InputMonitoring);
            }
            if !p.accessibility {
                v.push(PermissionProblem::Accessibility);
            }
            v
        }
        #[cfg(not(target_os = "macos"))]
        match check_permissions() {
            Ok(()) => vec![],
            Err(e) => vec![PermissionProblem::Other(format!(
                "{e}{}",
                if cfg!(target_os = "linux") {
                    ". Add yourself to the `input` group (`sudo usermod -aG input $USER`, then log in again) \
                     or install the HIDCast udev rule. Note this grants keylogger-level access."
                } else {
                    ""
                }
            ))],
        }
    }

    fn request(&self) -> Vec<PermissionProblem> {
        #[cfg(target_os = "macos")]
        hidcast_capture::mac_request_permissions();
        self.check()
    }

    fn secure_input_active(&self) -> bool {
        secure_input_active()
    }
}

/// This OS's watcher for screen lock, session switches and sleep.
///
/// Only Linux has one. Its capture backend reads the input devices
/// themselves, below the lock screen and across sessions, so nothing else
/// would stop the hotkey or a running capture there. On macOS and Windows
/// the lock screen and other users' sessions are kept apart from a
/// session's event tap or keyboard hook by the OS. A watcher for them is
/// another [`controller::session::SessionSource`] returned here (macOS: the
/// `com.apple.screenIsLocked` / `screenIsUnlocked` distributed
/// notifications and NSWorkspace's session and sleep notifications;
/// Windows: `WTSRegisterSessionNotification` and `WM_POWERBROADCAST`).
pub fn desktop_session() -> Arc<dyn controller::session::SessionSource> {
    #[cfg(target_os = "linux")]
    return Arc::new(crate::session_linux::LogindSession);
    #[cfg(not(target_os = "linux"))]
    return Arc::new(controller::session::NoSessionEvents);
}

/// A fixed receiver list.
pub struct FixedReceivers(pub Vec<ReceiverInfo>);

impl ReceiverSource for FixedReceivers {
    fn list(&self) -> Result<Vec<ReceiverInfo>, String> {
        Ok(self.0.clone())
    }
}

/// The key store, re-read on every `list()` (so `Rescan` sees new receivers).
pub struct StoreReceivers {
    pub config_dir: Option<std::path::PathBuf>,
    pub keystore_file: Option<std::path::PathBuf>,
}

impl StoreReceivers {
    fn with<T>(&self, f: impl FnOnce(&KeyStore) -> Result<T>) -> Result<T, String> {
        KeyStore::open(self.config_dir.clone(), self.keystore_file.clone()).and_then(|s| f(&s)).map_err(|e| format!("{e:#}"))
    }
    fn config_dir(&self) -> Result<std::path::PathBuf> {
        match &self.config_dir {
            Some(d) => Ok(d.clone()),
            None => crate::store::default_config_dir(),
        }
    }
}

impl ReceiverSource for StoreReceivers {
    fn list(&self) -> Result<Vec<ReceiverInfo>, String> {
        self.with(load_receivers)
    }
    fn add(&self, rx: &ReceiverInfo, board: &str) -> Result<(), String> {
        self.with(|s| s.add(rx.dev_id, &rx.psk, &rx.name, board).map(|_| ()))
    }
    fn forget(&self, dev_id: u64) -> Result<(), String> {
        self.with(|s| s.forget(&dev_id_hex(dev_id)).map(|_| ()))
    }
    fn rename(&self, dev_id: u64, name: &str) -> Result<(), String> {
        self.with(|s| s.rename(&dev_id_hex(dev_id), name).map(|_| ()))
    }
    fn set_layout(&self, dev_id: u64, layout: Layout) -> Result<(), String> {
        self.with(|s| s.set_layout(&dev_id_hex(dev_id), layout).map(|_| ()))
    }
    fn set_target_os(&self, dev_id: u64, os: Option<TargetOs>) -> Result<(), String> {
        self.with(|s| s.set_target_os(&dev_id_hex(dev_id), os).map(|_| ()))
    }
    fn set_swap(&self, dev_id: u64, swap: SwapSetting) -> Result<(), String> {
        self.with(|s| s.set_swap(&dev_id_hex(dev_id), swap.to_stored()).map(|_| ()))
    }
    fn set_typing(&self, dev_id: u64, opts: TypeOptions) -> Result<(), String> {
        let t = (opts != TypeOptions::default()).then(|| crate::store::TypingMeta {
            speed: (opts.speed != Speed::Normal).then(|| opts.speed.id().to_string()),
            skip_blank_lines: opts.skip_blank_lines,
            line_wait_ms: opts.line_wait_ms,
        });
        self.with(|s| s.set_typing(&dev_id_hex(dev_id), t).map(|_| ()))
    }
    fn key_store(&self) -> controller::KeyStoreView {
        use crate::store::{KeyStoreKind, Settings};
        let dir = match self.config_dir() {
            Ok(d) => d,
            Err(e) => return controller::KeyStoreView { detail: format!("{e:#}"), ..Default::default() },
        };
        if let Some(f) = &self.keystore_file {
            return controller::KeyStoreView {
                backend: Some(controller::KeyBackend::File),
                switchable: false,
                detail: format!("{} (--keystore-file)", f.display()),
                ..Default::default()
            };
        }
        let kind = Settings::load(&dir).map(|s| s.key_store).unwrap_or_default();
        controller::KeyStoreView {
            backend: Some(match kind {
                KeyStoreKind::File => controller::KeyBackend::File,
                KeyStoreKind::Keychain => controller::KeyBackend::Keychain,
            }),
            switchable: true,
            detail: match kind {
                KeyStoreKind::File => format!("{}, readable only by you", dir.join("keys.json").display()),
                KeyStoreKind::Keychain => "The system keychain may ask for your password.".into(),
            },
            ..Default::default()
        }
    }
    fn set_key_store(&self, to: controller::KeyBackend) -> Result<usize, String> {
        if self.keystore_file.is_some() {
            return Err("a --keystore-file is in use".into());
        }
        let kind = match to {
            controller::KeyBackend::File => crate::store::KeyStoreKind::File,
            controller::KeyBackend::Keychain => crate::store::KeyStoreKind::Keychain,
        };
        self.config_dir().and_then(|d| crate::store::switch_key_store(&d, kind)).map_err(|e| format!("{e:#}"))
    }
    fn export_keys(&self, path: &std::path::Path, password: &str) -> Result<usize, String> {
        self.with(|s| crate::backup::export_to(s, path, password))
    }
    fn import_keys(&self, path: &std::path::Path, password: &str) -> Result<String, String> {
        self.with(|s| crate::backup::import_from(s, path, password).map(|r| r.sentence()))
    }
}

/// Every receiver in the store that has a key.
pub fn load_receivers(store: &KeyStore) -> Result<Vec<ReceiverInfo>> {
    let mut v = Vec::new();
    for m in store.list()? {
        let dev_id = m.dev_id()?;
        match store.psk(dev_id)? {
            Some(psk) => v.push(ReceiverInfo {
                dev_id,
                psk,
                name: m.name.clone(),
                layout: layout_for(&m),
                os_override: crate::store::os_override(&m),
                swap: SwapSetting::from_stored(m.swap_cmd_ctrl),
                typing: typing_for(&m),
            }),
            None => log::warn!("no key for {:?} ({}); skipping it", m.name, m.dev_id),
        }
    }
    Ok(v)
}

/// The receiver's "Type text" options.
pub fn typing_for(meta: &crate::store::ReceiverMeta) -> TypeOptions {
    match &meta.typing {
        None => TypeOptions::default(),
        Some(t) => TypeOptions {
            speed: t.speed.as_deref().and_then(Speed::from_id).unwrap_or_default(),
            skip_blank_lines: t.skip_blank_lines,
            line_wait_ms: t.line_wait_ms.min(controller::typing::MAX_LINE_WAIT_MS),
        },
    }
}

/// The receiver's target keyboard layout.
pub fn layout_for(meta: &crate::store::ReceiverMeta) -> Layout {
    crate::store::effective_layout(meta)
}

/// Macros from `<config dir>/macros.toml` (built-in examples when missing),
/// re-read whenever a receiver is selected.
pub struct ConfigMacros {
    pub config_dir: Option<std::path::PathBuf>,
}

impl ConfigMacros {
    fn path(&self) -> Result<std::path::PathBuf, String> {
        match &self.config_dir {
            Some(d) => Ok(d.join("macros.toml")),
            None => hidcast_macros::default_path().map_err(|e| e.to_string()),
        }
    }
    fn load(&self) -> Result<MacroSet, String> {
        let p = self.path()?;
        if p.exists() { MacroSet::load(&p) } else { Ok(MacroSet::builtin()) }.map_err(|e| e.to_string())
    }
}

impl MacroProvider for ConfigMacros {
    fn for_target(&self, rx: &ReceiverInfo) -> Result<Vec<MacroEntry>, String> {
        Ok(controller::macros::for_target(&self.load()?, &rx.name))
    }
    fn library(&self) -> Result<MacroSet, String> {
        self.load()
    }
    fn save_library(&self, set: &MacroSet) -> Result<(), String> {
        set.save(&self.path()?).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Cli, Cmd};
    use clap::Parser;

    fn store(tag: &str) -> (KeyStore, std::path::PathBuf) {
        let d = std::env::temp_dir().join(format!("hidcast-control-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        (KeyStore::open(Some(d.clone()), Some(d.join("keys.json"))).unwrap(), d)
    }

    #[test]
    fn scan_hits_for_the_window() {
        let hit = |k| scan_hit(k, Some("HIDCast".into()), Some(-50));
        let h = hit(FoundKind::Known { dev_id: 7 }).unwrap();
        assert_eq!((h.dev_id, h.label.as_str()), (Some(7), "HIDCast"));
        assert_eq!(hit(FoundKind::Unprovisioned).unwrap().label, "HIDCast (unprovisioned)");
        assert_eq!(hit(FoundKind::Unknown { proto: Some(2) }).unwrap().label, "HIDCast (not in your key store)");
        // No advertising data: the OS's cached entry for a connected receiver.
        assert!(hit(FoundKind::Unknown { proto: None }).is_none());
        assert_eq!(scan_hit(FoundKind::Unprovisioned, None, None).unwrap().label, "(no name) (unprovisioned)");
    }

    #[test]
    fn pick_default_and_by_name() {
        let (s, d) = store("pick");
        assert!(pick(&s, &ReceiverArg { receiver: None }).is_err());
        s.add(0xAB, &[1; 32], "line-3", "nicenano").unwrap();
        let p = pick(&s, &ReceiverArg { receiver: None }).unwrap();
        assert_eq!((p.dev_id, p.psk, p.name.as_str()), (0xAB, [1; 32], "line-3"));
        s.add(0xCD, &[2; 32], "press-7", "nicenano").unwrap();
        assert!(pick(&s, &ReceiverArg { receiver: None }).is_err(), "ambiguous default");
        assert_eq!(pick(&s, &ReceiverArg { receiver: Some("press-7".into()) }).unwrap().dev_id, 0xCD);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn send_args() {
        assert!(Cli::try_parse_from(["hidcast", "send"]).is_err(), "needs something to send");
        assert!(Cli::try_parse_from(["hidcast", "send", "--text", "a", "--chord", "Win+R"]).is_err());
        let c = Cli::try_parse_from(["hidcast", "send", "-r", "x", "--chord", "Ctrl+Alt+Del"]).unwrap();
        assert!(matches!(c.cmd, Cmd::Send(ref a) if a.chord.as_deref() == Some("Ctrl+Alt+Del")));
        let c = Cli::try_parse_from(["hidcast", "connect", "--hotkey", "double-tap RCtrl"]).unwrap();
        assert!(matches!(c.cmd, Cmd::Connect(_)));
        let c = Cli::try_parse_from(["hidcast", "scan", "--timeout", "2"]).unwrap();
        assert!(matches!(c.cmd, Cmd::Scan(ref a) if a.timeout == 2.0));
    }

    #[test]
    fn send_validates_before_connecting() {
        let (s, d) = store("validate");
        s.add(0xAB, &[1; 32], "rx", "nicenano").unwrap();
        let a = |text: Option<&str>, chord: Option<&str>| SendArgs {
            sel: ReceiverArg { receiver: None },
            text: text.map(Into::into),
            chord: chord.map(Into::into),
            keys: None,
            identify: false,
            layout: "en-US".into(),
            key_delay: 10,
            delay: 0,
            connect_timeout: 1,
        };
        let e = send(&a(Some("naïve"), None), &s).unwrap_err();
        assert!(format!("{e:#}").contains("cannot be typed"), "{e:#}");
        let e = send(&a(None, Some("Ctrl+Bogus")), &s).unwrap_err();
        assert!(format!("{e:#}").contains("can't parse"), "{e:#}");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn unanswered_sync_is_explained() {
        let seen = Mutex::new(LinkSeen::default());
        let timeout = || anyhow::Error::from(LinkError::Timeout("receiver did not acknowledge Sync"));
        // Nothing reported about the target: what is known, and what to do.
        let e = send_error(timeout(), &seen).to_string();
        assert!(e.starts_with("Sending stopped. The receiver did not confirm"), "{e}");
        assert!(!e.contains("timed out"), "{e}");
        seen.lock().unwrap().usb = Some(DeviceStatus { usb_configured: true, boot_protocol: false, usb_suspended: true });
        let e = send_error(timeout(), &seen).to_string();
        assert!(e.contains("The target computer is asleep. Wake it"), "{e}");
        // A macro reports the same failure wrapped in its own error.
        let e = send_error(hidcast_macros::MacroError::Link(LinkError::Timeout("x")).into(), &seen).to_string();
        assert!(e.contains("The target computer is asleep"), "{e}");
        seen.lock().unwrap().usb = Some(DeviceStatus::default());
        let e = send_error(timeout(), &seen).to_string();
        assert!(e.contains("isn't connected to a running computer"), "{e}");
        // Anything else is passed on as it is.
        let e = send_error(LinkError::NotActive.into(), &seen).to_string();
        assert_eq!(e, "link is not active");
        let e = send_error(hidcast_macros::MacroError::Cancelled.into(), &seen).to_string();
        assert_eq!(e, "macro cancelled");
        let e = send_error(anyhow!("could not connect: timed out"), &seen).to_string();
        assert_eq!(e, "could not connect: timed out");
    }

    #[test]
    fn led_text() {
        assert_eq!(leds(led::CAPS_LOCK), "Caps on, Num off, Scroll off");
    }
}
