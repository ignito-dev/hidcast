//! Control mode: BLE `scan`, one-shot `send`, and full KVM `connect`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use hidcast_capture::{
    Command, EventSink, HotkeyConfig, Output, ReleaseReason, Router, RouterConfig, check_permissions,
    default_backend, parse_chord, secure_input_active,
};
use hidcast_link::ble::{self, BleConnector, FoundKind};
use hidcast_link::{Layout, Link, LinkConfig, LinkError, LinkEvent, LinkHandle, MouseSource};
use hidcast_proto::crypto::Psk;
use hidcast_proto::hid::led;

use crate::store::{KeyStore, dev_id_hex};

#[derive(clap::Args, Debug)]
pub struct ScanArgs {
    /// Seconds to scan.
    #[arg(long, default_value_t = 5.0)]
    pub timeout: f64,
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

/// Collects the most recent disconnect reason for error messages.
fn spawn_event_logger(
    rt: &tokio::runtime::Runtime,
    mut events: tokio::sync::mpsc::UnboundedReceiver<LinkEvent>,
) -> Arc<Mutex<Option<String>>> {
    let last = Arc::new(Mutex::new(None));
    let l = last.clone();
    rt.spawn(async move {
        while let Some(e) = events.recv().await {
            match &e {
                LinkEvent::Connecting { attempt } if *attempt > 1 => eprintln!("  retrying (attempt {attempt})..."),
                LinkEvent::Disconnected(r) => {
                    log::info!("link: {r}");
                    *l.lock().unwrap() = Some(r.to_string());
                }
                LinkEvent::Error(e) => eprintln!("  link error: {e}"),
                LinkEvent::Leds(v) => log::info!("target LEDs: {}", leds(*v)),
                other => log::debug!("link event {other:?}"),
            }
        }
    });
    last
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
        let last = spawn_event_logger(&rt, events);
        let r = async {
            if let Err(e) = link.wait_active(Duration::from_secs(a.connect_timeout)).await {
                let why = last.lock().unwrap().clone();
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
        r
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

pub fn connect(a: &ConnectArgs, store: &KeyStore) -> Result<()> {
    let p = pick(store, &a.sel)?;
    let hotkey = match &a.hotkey {
        Some(s) => HotkeyConfig::parse(s).map_err(|e| anyhow!("bad --hotkey {s:?}: {e}"))?,
        None => HotkeyConfig::default(),
    };
    check_capture_permissions()?;
    if secure_input_active() {
        eprintln!("warning: Secure Event Input is on (a password field or terminal setting); keys won't be captured");
    }

    let rt = runtime()?;
    let (router, outputs) = Router::new(RouterConfig { hotkey: hotkey.clone(), ..Default::default() });
    // Until the link is up, a grab auto-releases after the link-down timeout.
    router.set_link_up(false);
    let mouse: Arc<dyn MouseSource> = Arc::new(router.mouse());

    let connector = rt.block_on(BleConnector::new(p.dev_id, p.psk)).map_err(ble_hint)?;
    let link: LinkHandle;
    let mut events;
    {
        let _g = rt.enter();
        (link, events) = Link::spawn(connector, LinkConfig::new(p.dev_id, p.psk), Some(mouse));
    }

    let quit = Arc::new(AtomicBool::new(false));
    {
        let q = quit.clone();
        rt.spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                q.store(true, Ordering::Release);
            }
        });
    }
    {
        let r = router.clone();
        let q = quit.clone();
        let name = p.name.clone();
        rt.spawn(async move {
            let mut last_leds = None;
            while let Some(e) = events.recv().await {
                match e {
                    LinkEvent::Connecting { attempt: 1 } => println!("[link] connecting to {name:?}..."),
                    LinkEvent::Connecting { attempt } => log::info!("[link] connect attempt {attempt}"),
                    LinkEvent::Active => {
                        r.set_link_up(true);
                        println!("[link] connected to {name:?}");
                    }
                    LinkEvent::Disconnected(why) => {
                        r.set_link_up(false);
                        println!("[link] disconnected: {why}");
                    }
                    LinkEvent::Leds(v) => {
                        if last_leds != Some(v) {
                            println!("[target] {}", leds(v));
                            last_leds = Some(v);
                        }
                    }
                    LinkEvent::Status(s) => log::info!("[target] {s:?}"),
                    LinkEvent::SyncAck(_) => {}
                    LinkEvent::Error(e) => println!("[link] error: {e}"),
                    LinkEvent::Stopped => {
                        r.set_link_up(false);
                        q.store(true, Ordering::Release);
                        break;
                    }
                }
            }
        });
    }

    let mut backend = default_backend();
    backend
        .start(router.clone() as Arc<dyn EventSink>)
        .map_err(|e| anyhow!("capture backend {} failed to start: {e}", backend.name()))?;

    println!("HIDCast control mode: target {:?} ({}), capture {}", p.name, dev_id_hex(p.dev_id), backend.name());
    println!("  {hotkey}            grab: keyboard and mouse go to the target");
    println!("  while grabbed, {hotkey} enters the command layer, then:");
    println!("    {hotkey} / Esc / wait 1.5 s   release");
    println!("    Del or Backspace         send Ctrl+Alt+Del");
    println!("    L                        send Win+L");
    println!("    1-9                      macro 1-9");
    println!("  Ctrl+C (while released)    quit");

    let handle = |o: Output, backend: &mut Box<dyn hidcast_capture::CaptureBackend>| match o {
        Output::Engaged => {
            if let Err(e) = backend.set_grab(true) {
                eprintln!("grab failed: {e}");
                router.force_release();
            }
            println!("== GRABBED: input goes to {:?} ==", p.name);
            if !link.is_active() {
                println!("   (link is down: input is dropped; releasing in 2 s unless it reconnects)");
            }
        }
        Output::Released(why) => {
            let _ = backend.set_grab(false);
            let why = match why {
                ReleaseReason::Hotkey | ReleaseReason::Escape => "hotkey".to_string(),
                ReleaseReason::CommandTimeout => "command layer timed out".to_string(),
                ReleaseReason::LinkDown => "link down".to_string(),
                other => format!("{other:?}"),
            };
            println!("== RELEASED ({why}): input stays on this computer ==");
        }
        Output::Keyboard(r) => link.set_keyboard(r),
        Output::MouseDirty => link.mouse_dirty(),
        Output::Consumer(u) => link.set_consumer(u),
        Output::System(u) => link.set_system(u),
        Output::ReleaseAll => link.release_all(),
        Output::Command(Command::SendChord(keys)) => {
            let l = link.clone();
            rt.spawn(async move {
                match l.send_chord(&keys).await {
                    Ok(()) => println!("[cmd] sent {keys:?}"),
                    Err(e) => println!("[cmd] chord failed: {e}"),
                }
            });
        }
        Output::Command(Command::RunMacro(n)) => println!("[cmd] macro {n}: macros not configured yet"),
        Output::Command(Command::Cancel) => log::debug!("command layer: cancel"),
        Output::CommandLayer(on) => {
            if on {
                println!("[cmd] command layer: Esc/hotkey release, Del = Ctrl+Alt+Del, L = Win+L, 1-9 macros");
            }
        }
    };

    let tick = Duration::from_millis(50);
    let mut last_tick = Instant::now();
    while !quit.load(Ordering::Acquire) {
        match outputs.recv_timeout(tick) {
            Ok(o) => handle(o, &mut backend),
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }
        if last_tick.elapsed() >= tick {
            router.tick(Instant::now());
            last_tick = Instant::now();
        }
    }

    println!("Shutting down: releasing everything on the target...");
    router.force_release();
    while let Ok(o) = outputs.try_recv() {
        handle(o, &mut backend);
    }
    let _ = backend.set_grab(false);
    backend.stop();
    link.release_all();
    rt.block_on(link.shutdown());
    rt.shutdown_timeout(Duration::from_secs(1));
    println!("Bye.");
    Ok(())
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
    fn led_text() {
        assert_eq!(leds(led::CAPS_LOCK), "Caps on, Num off, Scroll off");
    }
}
