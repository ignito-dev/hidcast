//! The HIDCast window, built with GPUI (Zed's UI framework) and
//! gpui-component (Longbridge's GPUI Kit). A front-end over
//! [`crate::controller::Controller`]: it renders the [`UiState`] snapshot and
//! sends [`UiCommand`](crate::controller::UiCommand)s. Sound, the clipboard
//! and the overlay window live here; all state logic lives in the controller.
//!
//! No tray icon and no hidden mode: closing the window quits
//! and releases everything.

mod app;
mod assets;
pub mod audio;
mod editor;
mod help;
mod native;
mod overlay;
mod pairing;
mod panel;
mod route;
mod settings;
mod shot;
mod theme;
mod typetext;
mod widgets;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use gpui_kit::*;
use hidcast_capture::{HotkeyConfig, RouterConfig, default_backend};
use hidcast_link::Layout;

use crate::control::{BleRadio, ConfigMacros, DesktopPermissions, StoreReceivers};
use crate::controller::local::{self, BootKey, BootloaderKind, BundledInfo, Detected, FwInfo, LocalJobKind, LocalJobView};
use crate::controller::{
    CaptureView, Controller, ControllerConfig, Deps, KeyBackend, KeyPlatform, KeyStoreView, MacroProgress, MacroView, Phase,
    PermissionProblem, PrefsView, ReceiverInfo, ReceiverView, TargetOs, UiState, banner, capture_ext, copy, target,
};
use crate::controller::typing::TypingProgress;
use hidcast_proto::usb::{Flavor, ResetInfo};
use crate::store::KeyStore;
use app::{Cmd, HidcastView, Mode};

/// `hidcast [gui]` options.
#[derive(clap::Parser, Debug)]
#[command(name = "hidcast", about = "HIDCast: open the app window (see `hidcast --help` for the CLI)")]
pub struct GuiArgs {
    /// Use this key file instead of the default one in the config directory
    /// (testing, CI, headless setups).
    #[arg(long, value_name = "PATH")]
    pub keystore_file: Option<PathBuf>,
    /// Directory for receivers.toml.
    #[arg(long, value_name = "DIR")]
    pub config_dir: Option<PathBuf>,
    #[arg(short, long, action = clap::ArgAction::Count)]
    pub verbose: u8,
    /// Receiver to select at start (name or dev_id prefix).
    #[arg(long, short)]
    pub receiver: Option<String>,
    /// Grab toggle for this run: "double-tap RAlt" (default), "double-tap
    /// RCtrl", or a chord. Without it, the one chosen in Settings.
    #[arg(long)]
    pub hotkey: Option<String>,
    /// Development: show the window with canned state (no Bluetooth, no
    /// capture, no key store) and exit. Value: the phase to show
    /// (released, captured, command, auto, searching, permissions, empty,
    /// macro, usb-new, usb-known, usb-flashing, …; see `shot::PHASES`).
    #[arg(long, hide = true, num_args = 0..=1, default_missing_value = "released", require_equals = true)]
    pub gui_smoke_test: Option<String>,
    /// With --gui-smoke-test: seconds before exiting (default 2).
    #[arg(long, hide = true, default_value_t = 2.0)]
    pub gui_smoke_secs: f64,
    /// Development (feature `gui-shots`): render every canned state, light
    /// and dark, to PNGs in DIR offscreen, then exit. No window is shown.
    #[arg(long, hide = true, value_name = "DIR")]
    pub gui_shots: Option<PathBuf>,
}

actions!(hidcast, [Quit, FocusNext, FocusPrev, Help]);

pub fn run(a: GuiArgs) -> Result<()> {
    let hotkey_from_args = a.hotkey.is_some();
    let hotkey = match &a.hotkey {
        Some(s) => HotkeyConfig::parse(s).map_err(|e| anyhow!("bad --hotkey {s:?}: {e}"))?,
        None => HotkeyConfig::default(),
    };
    if let Some(dir) = &a.gui_shots {
        #[cfg(feature = "gui-shots")]
        return shot::render_all(dir, &hotkey);
        #[cfg(not(feature = "gui-shots"))]
        return Err(anyhow!("--gui-shots {}: rebuild with `--features gui-shots`", dir.display()));
    }
    let demo = a.gui_smoke_test.clone();
    let initial = match (&demo, &a.receiver) {
        (None, Some(sel)) => {
            let store = KeyStore::open(a.config_dir.clone(), a.keystore_file.clone())?;
            Some(store.find(sel)?.dev_id()?)
        }
        _ => None,
    };
    let quit_after = demo.as_ref().map(|_| Duration::from_secs_f64(a.gui_smoke_secs.max(0.2)));

    // One window per user: a second launch brings this one to the front.
    let (show_tx, show_rx) = std::sync::mpsc::channel::<()>();
    let _instance = match &demo {
        Some(_) => None,
        None => {
            let dir = match &a.config_dir {
                Some(d) => d.clone(),
                None => crate::store::default_config_dir()?,
            };
            match crate::desktop::single_instance(&dir, move || {
                let _ = show_tx.send(());
            }) {
                crate::desktop::Launch::First(i) => Some(i),
                crate::desktop::Launch::Second => {
                    log::info!("HIDCast is already running; showing its window");
                    return Ok(());
                }
            }
        }
    };

    // The controller (and its runtime) lives outside GPUI so that quitting
    // always reaches `shutdown`, which releases every key on the target.
    let handle = Rc::new(RefCell::new(None));
    let (state, cmd, rx) = match &demo {
        Some(phase) => (demo_state(phase, &hotkey), Cmd::default(), None),
        None => {
            let deps = Deps {
                backend: Some(default_backend()),
                permissions: Arc::new(DesktopPermissions),
                session: crate::control::desktop_session(),
                radio: Arc::new(BleRadio),
                receivers: Arc::new(StoreReceivers { config_dir: a.config_dir.clone(), keystore_file: a.keystore_file.clone() }),
                macros: Arc::new(ConfigMacros { config_dir: a.config_dir.clone() }),
                local: Arc::new(crate::dongle::DesktopUsb::default()),
                app: Arc::new(crate::desktop::DesktopApp {
                    config_dir: match &a.config_dir {
                        Some(d) => d.clone(),
                        None => crate::store::default_config_dir()?,
                    },
                }),
            };
            let cfg = ControllerConfig {
                router: RouterConfig { hotkey: hotkey.clone(), ..Default::default() },
                initial,
                packaged: crate::desktop::packaged(),
                hotkey_from_args,
                ..Default::default()
            };
            let h = Controller::spawn(cfg, deps)?;
            let rx = h.subscribe();
            if let Some(mut n) = h.take_notices() {
                // Notices go to the log (`-v`).
                h.runtime().spawn(async move {
                    while let Some(n) = n.recv().await {
                        if n.warn { log::warn!("{}", n.text) } else { log::info!("{}", n.text) }
                    }
                });
            }
            let s = h.state();
            *handle.borrow_mut() = Some(h);
            (s, Cmd::live(handle.clone()), Some(rx))
        }
    };
    let mode = if demo.is_some() { Mode::Demo } else { Mode::Live };

    let shutdown = {
        let handle = handle.clone();
        move || {
            if let Some(mut h) = handle.borrow_mut().take() {
                h.shutdown();
            }
        }
    };
    let quit_hook = shutdown.clone();
    gpui_kit::application().with_assets(assets::HidcastAssets).run(move |cx: &mut App| {
        gpui_kit::init(cx);
        native::set_app_icon();
        theme::apply(app::is_dark(cx.window_appearance()), cx);
        cx.bind_keys([KeyBinding::new(if cfg!(target_os = "macos") { "cmd-q" } else { "ctrl-q" }, Quit, None)]);
        cx.bind_keys([KeyBinding::new("tab", FocusNext, None), KeyBinding::new("shift-tab", FocusPrev, None)]);
        cx.bind_keys([KeyBinding::new("f1", Help, None)]);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.set_menus(vec![Menu::new("HIDCast").items([MenuItem::action("Quit HIDCast", Quit)])]);

        let opts = WindowOptions {
            titlebar: Some(TitlebarOptions { title: Some("HIDCast".into()), ..Default::default() }),
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(520.), px(660.)), cx))),
            window_min_size: Some(size(px(480.), px(600.))),
            app_id: Some("hidcast".into()),
            focus: true,
            show: true,
            ..Default::default()
        };
        let opened = gpui_kit::open_window(opts, cx, |window, cx| {
            cx.new(|cx| {
                let mut v = HidcastView::new(cmd, state, mode, window, cx);
                if let Some(rx) = rx {
                    v.watch(rx, cx);
                }
                v
            })
        });
        let (win, _view) = match opened {
            Ok(w) => w,
            Err(e) => {
                eprintln!("error: window: {e:#}");
                cx.quit();
                return;
            }
        };
        let main_id = win.window_id();
        // Closing the window quits HIDCast (and releases everything).
        cx.on_window_closed(move |cx, id| {
            if id == main_id {
                cx.quit();
            }
        })
        .detach();
        let hook = quit_hook.clone();
        cx.on_app_quit(move |_| {
            hook();
            async {}
        })
        .detach();
        // A second launch: show this window.
        let win_any: AnyWindowHandle = win;
        cx.spawn(async move |cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(250)).await;
                let mut asked = false;
                while show_rx.try_recv().is_ok() {
                    asked = true;
                }
                if asked {
                    cx.update(|cx| {
                        cx.activate(true);
                        let _ = win_any.update(cx, |_, window, _| window.activate_window());
                    });
                }
            }
        })
        .detach();
        if let Some(d) = quit_after {
            cx.spawn(async move |cx| {
                cx.background_executor().timer(d).await;
                cx.update(|cx| cx.quit());
            })
            .detach();
        }
        cx.activate(true);
    });
    // In case the event loop returned without the quit hook.
    shutdown();
    Ok(())
}

/// What the receiver detected and the user set, with the derived fields
/// computed the way the controller does.
fn with_os(s: &mut UiState, detected: Option<TargetOs>, set: Option<TargetOs>) {
    s.target_os = detected;
    s.os_override = set;
    s.effective_os = target::effective_os(set, detected);
}

fn auto(reason: &str) -> Phase {
    Phase::AutoReleased { reason: reason.into(), until: Instant::now() + Duration::from_secs(3600) }
}

/// Canned state for `--gui-smoke-test=<phase>`.
fn demo_state(phase: &str, hotkey: &HotkeyConfig) -> UiState {
    let p = KeyPlatform::current();
    let mut s = UiState {
        phase: Phase::Released,
        target: Some("HIDCast".into()),
        target_dev_id: Some(0xA1B2_C3D4_E5F6_0718),
        link_up: true,
        rssi: Some(-58),
        leds: Some(hidcast_proto::hid::led::NUM_LOCK),
        layout: Layout::EnUs,
        receivers: vec![
            ReceiverView {
                dev_id: 0xA1B2_C3D4_E5F6_0718,
                name: "HIDCast".into(),
                layout: Layout::EnUs,
                rssi: Some(-58),
                in_range: true,
                selected: true,
            },
            ReceiverView {
                dev_id: 0x0102_0304_0506_0708,
                name: "HIDCast 2".into(),
                layout: Layout::EnGb,
                rssi: None,
                in_range: false,
                selected: false,
            },
        ],
        capture: CaptureView { backend: "demo".into(), running: true, ..Default::default() },
        macros: vec![
            MacroView {
                name: "Login".into(),
                slot: Some(1),
                needs_confirm: true,
                description: vec!["chord Ctrl+Alt+Del".into(), "wait 1500 ms".into(), "type \"operator\"".into()],
                problem: None,
            },
            MacroView { name: "Reboot to BIOS".into(), slot: Some(2), needs_confirm: true, description: vec!["chord Win+R".into()], problem: None },
        ],
        platform: p,
        hotkey_text: banner::hotkey_text(hotkey, p),
        hotkey_short: banner::hotkey_short(hotkey, p),
        hotkey_caps: copy::hotkey_caps(hotkey, p),
        key_store: KeyStoreView {
            backend: Some(KeyBackend::File),
            switchable: true,
            detail: "~/Library/Application Support/hidcast/keys.json, readable only by you".into(),
            ..Default::default()
        },
        prefs: PrefsView { hotkey: hotkey.to_string(), sounds: true, both_shifts: true, launch_at_login: Some(false), usage_entries: 0, recording_hotkey: false },
        macro_library: demo_library(),
        packaged: true,
        ..Default::default()
    };
    // A dongle on this computer's USB, through the controller's own resolver.
    let receivers: Vec<ReceiverInfo> = s
        .receivers
        .iter()
        .map(|r| ReceiverInfo { dev_id: r.dev_id, psk: [0; 32], name: r.name.clone(), layout: r.layout, ..Default::default() })
        .collect();
    let plugged = |d: Detected, bundled: Option<BundledInfo>| {
        local::resolve(&[d], &receivers, Some(0xA1B2_C3D4_E5F6_0718), &move |_: &str| bundled.clone(), p)
    };
    let release = Some(BundledInfo { version: Some((0, 2, 0)), flavor: Some(Flavor::Release) });
    let running = |id: u64, v: (u8, u8, u8), flavor: Flavor, last_reset: ResetInfo| Detected::Running {
        serial: Some("A1B2C3".into()),
        info: Ok(FwInfo { dev_id: Some(id), version: v, flavor: Some(flavor), board: "nicenano".into(), last_reset }),
    };
    let job = |kind: LocalJobKind, step: &str, percent: Option<u8>, outcome: Option<Result<String, String>>| LocalJobView {
        kind,
        title: String::new(),
        step: step.into(),
        percent,
        outcome,
        device: Some("HIDCast 2".into()),
        seen_after: true,
        finished: None,
        replaces_key: false,
    };
    // Receiver 2 ("HIDCast 2", not the selected one) on this Mac's USB.
    let known = |v: (u8, u8, u8), flavor: Flavor, reset: ResetInfo| plugged(running(0x0102_0304_0506_0708, v, flavor, reset), release.clone());
    match phase {
        "captured" => s.phase = Phase::Captured,
        "pending" => s.phase = Phase::Pending,
        "command" => s.phase = Phase::CommandLayer,
        "auto" => s.phase = auto("the link to the receiver was lost"),
        // The other auto-release reasons (shots check the banner text wraps).
        "auto-limit" => s.phase = auto("maximum capture time reached"),
        "auto-os" => s.phase = auto("the OS turned input capture off"),
        "auto-forced" => s.phase = auto("released by HIDCast (error or shutdown)"),
        "auto-locked" => s.phase = auto(&copy::session_returned(crate::controller::session::Away::Locked, p)),
        "auto-pending" => s.phase = auto(capture_ext::PENDING_TIMEOUT),
        "locked" => s.control_blocked = Some(copy::session_blocked(crate::controller::session::Away::Locked, p)),
        "auto-watchdog" => s.phase = auto("the receiver's watchdog fired (firmware hung) and it released every key; please report this"),
        // A 24-character receiver name.
        "long-name" | "long-name-auto" => {
            let long = "Line 4 Packaging Station";
            s.target = Some(long.into());
            s.receivers[0].name = long.into();
            s.phase = if phase == "long-name" { Phase::Captured } else { auto("the link to the receiver was lost") };
        }
        // A key that was not sent, one whose arrival is not known, and a
        // notice long enough to wrap.
        "key-failed" => s.last_error = Some(format!("Screenshot was not sent. {}", copy::DID_NOT_WAKE)),
        "key-unconfirmed" => s.last_error = Some(copy::keys_unconfirmed("Screenshot", None)),
        "job-unconfirmed" => s.last_error = Some(format!("Type text stopped. {}", copy::not_delivered(None))),
        // The target is asleep and the receiver can't wake it: nothing can be sent.
        "target-asleep" => {
            s.usb = Some(hidcast_proto::msg::DeviceStatus { usb_configured: true, usb_suspended: true, boot_protocol: false });
        }
        "searching" | "searching-long" | "searching-refused" => {
            s.phase = Phase::Searching;
            s.link_up = false;
            s.leds = None;
            s.rssi = None;
            s.link_detail = Some("receiver not found (is it powered and in range?)".into());
            s.search_long = phase == "searching-long";
            if phase == "searching-refused" {
                s.link_detail = Some("receiver rejected the handshake: NotProvisioned".into());
                s.link_refused = true;
            }
        }
        "usb-new" => {
            let d = Detected::Bootloader {
                kind: BootloaderKind::Uf2,
                location: "/Volumes/NICENANO".into(),
                board: Some("nicenano".into()),
                model: Some("nice!nano".into()),
                key: BootKey::Blank,
            };
            s.local_device = plugged(d, release.clone());
        }
        // A board with Nordic's bootloader (a serial port, no key to read).
        "usb-new-dfu" => {
            let d = Detected::Bootloader {
                kind: BootloaderKind::NordicDfu,
                location: "/dev/cu.usbmodemE5EB7FAED9701".into(),
                board: Some("pca10059".into()),
                model: Some("An nRF52840 dongle".into()),
                key: BootKey::Unknown,
            };
            s.local_device = plugged(d, release.clone());
        }
        "usb-known" => s.local_device = known((0, 2, 0), Flavor::Release, ResetInfo::default()),
        "usb-known-update" => s.local_device = known((0, 1, 0), Flavor::Dev, ResetInfo::default()),
        "usb-crash" => s.local_device = known((0, 2, 0), Flavor::Release, ResetInfo { resetreas: ResetInfo::DOG, panic: false }),
        // An app built from source: its firmware is a development build.
        "usb-dev-firmware" => {
            let dev = Some(BundledInfo { version: Some((0, 3, 0)), flavor: Some(Flavor::Dev) });
            s.local_device = plugged(running(0x0102_0304_0506_0708, (0, 2, 0), Flavor::Release, ResetInfo::default()), dev);
        }
        "usb-unknown" => {
            s.local_device = plugged(running(0x7777_0000_1111_2222, (0, 1, 0), Flavor::Dev, ResetInfo::default()), release.clone());
        }
        // Release firmware and a key this computer doesn't have: only the
        // receiver's button gets it into update mode.
        "usb-unknown-button" => {
            s.local_device = plugged(running(0x7777_0000_1111_2222, (0, 2, 0), Flavor::Release, ResetInfo::default()), release.clone());
        }
        // In update mode, where the key on the board can be read: a
        // receiver from another computer, and one of this computer's.
        "usb-boot-other" | "usb-boot-known" => {
            let id = if phase == "usb-boot-known" { 0x0102_0304_0506_0708 } else { 0x7777_0000_1111_2222 };
            let d = Detected::Bootloader {
                kind: BootloaderKind::Uf2,
                location: "/Volumes/UF2BOOT".into(),
                board: Some("nicenano".into()),
                model: Some("nice!nano".into()),
                key: BootKey::Id(id),
            };
            s.local_device = plugged(d, release.clone());
        }
        "usb-adopted" => {
            s.local_device = known((0, 2, 0), Flavor::Release, ResetInfo::default());
            s.local_job = Some(job(LocalJobKind::Adopt, "", None, Some(Ok(local::ADOPTED.into()))));
        }
        "usb-flashing" => {
            s.local_device = known((0, 1, 0), Flavor::Dev, ResetInfo::default());
            s.local_job = Some(job(LocalJobKind::Update, "Writing firmware…", Some(42), None));
        }
        "usb-done" => {
            s.local_device = known((0, 2, 0), Flavor::Release, ResetInfo::default());
            s.local_job = Some(job(
                LocalJobKind::SetUp,
                "",
                None,
                Some(Ok("Done. Unplug it and plug it into the computer you want to control.".into())),
            ));
        }
        "permissions" => {
            s.capture.running = false;
            s.capture.permissions = vec![PermissionProblem::InputMonitoring, PermissionProblem::Accessibility];
        }
        "empty" => {
            s.phase = Phase::NoReceivers;
            s.receivers.clear();
            s.target = None;
            s.target_dev_id = None;
            s.link_up = false;
            s.leds = None;
            s.rssi = None;
            s.macros.clear();
        }
        "macro" => s.macro_progress = Some(MacroProgress { name: "Login".into(), done: 1, total: 3 }),
        // Detected target OS.
        "released-windows" => with_os(&mut s, Some(TargetOs::Windows), None),
        "released-mac" => with_os(&mut s, Some(TargetOs::MacOs), None),
        "released-bios" => {
            with_os(&mut s, Some(TargetOs::Bios), None);
            s.usb = Some(hidcast_proto::msg::DeviceStatus { usb_configured: true, usb_suspended: false, boot_protocol: true });
        }
        // "Pair a phone", with an invite for a made-up key.
        "pair-qr" => {
            use crate::controller::{InviteText, PairingView};
            let (dev_id, name) = (s.target_dev_id.unwrap_or_default(), s.target.clone().unwrap_or_default());
            let invite = InviteText(hidcast_core::pairing::create_invite(dev_id, &[0x11; 32], &name));
            s.pairing = Some(PairingView { dev_id, name, invite: Some(invite), link_paused: true, connected: false });
        }
        // The same from the view of a receiver plugged in here, and what it
        // shows once the phone has connected.
        "usb-pair" | "usb-pair-connected" => {
            use crate::controller::{InviteText, PairingView};
            s.local_device = known((0, 2, 0), Flavor::Release, ResetInfo::default());
            let (dev_id, name) = (0x0102_0304_0506_0708, "HIDCast 2".to_string());
            let connected = phase == "usb-pair-connected";
            // The controller drops the invite once a phone has connected.
            // The window was open before that and remembers how big the QR
            // code was; a shot has no before, so it gets the invite to go by.
            let invite = Some(InviteText(hidcast_core::pairing::create_invite(dev_id, &[0x11; 32], &name)));
            s.pairing = Some(PairingView { dev_id, name, invite, link_paused: true, connected });
        }
        "settings-backup" => s.key_store.backup_result = Some(Ok("Added 2 receivers. 1 receiver was already saved here.".into())),
        "settings-target" => with_os(&mut s, Some(TargetOs::Windows), None),
        // Saved receivers that are long gone, one with a name too long for its row.
        "receivers" => {
            let gone = ["Workshop PC", "Line 3 controller in the old packing hall (previous key)", "HIDCast 3", "Test bench", "HIDCast 4"];
            s.receivers.extend(gone.iter().enumerate().map(|(i, name)| ReceiverView {
                dev_id: 0x5000 + i as u64,
                name: name.to_string(),
                layout: Layout::EnUs,
                rssi: None,
                in_range: false,
                selected: false,
            }));
        }
        "send-keys-recent" => {
            with_os(&mut s, Some(TargetOs::Windows), None);
            let now = crate::controller::usage::now_secs();
            let mut u = crate::controller::usage::Usage::default();
            for (chord, n, ago) in [("Alt+F4", 6, 3600), ("F5", 2, 60), ("Ctrl+Alt+Del", 9, 86_400 * 2), ("Win+E", 1, 600)] {
                for _ in 0..n {
                    u.record(TargetOs::Windows, &hidcast_capture::parse_chord(chord).unwrap_or_default(), now - ago);
                }
            }
            s.prefs.usage_entries = u.entries.len();
            s.send_row = crate::controller::usage::rank(&crate::controller::macros::soft_keys(TargetOs::Windows), &u, TargetOs::Windows, now);
        }
        "type-text-sending" => {
            s.typing = Some(TypingProgress {
                done: 1_240,
                total: 5_310,
                started: Instant::now() - Duration::from_secs(62),
                options: Default::default(),
            });
        }
        _ => {}
    }
    if s.send_row.is_empty() {
        s.send_row = crate::controller::usage::rank(&crate::controller::macros::soft_keys(s.effective_os), &Default::default(), s.effective_os, 0);
    }
    s
}

/// The canned macro library (the editor shots): a login macro first.
fn demo_library() -> Vec<crate::controller::Macro> {
    let login = r#"
[[macro]]
name = "Login"
slot = 4
os = ["windows"]
confirm = true
steps = [{ chord = "Ctrl+Alt+Del" }, { delay_ms = 1500 }, { type = "opérateur" }, { chord = "Enter" }]
"#;
    let mut v = hidcast_macros::MacroSet::from_toml(login, "demo").map(|s| s.macros).unwrap_or_default();
    v.extend(hidcast_macros::MacroSet::builtin().macros);
    v
}
