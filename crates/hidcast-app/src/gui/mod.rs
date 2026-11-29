//! The HIDCast window (eframe/egui). A front-end over
//! [`crate::controller::Controller`]: it renders the [`UiState`] snapshot and
//! sends [`UiCommand`]s. Sound, the clipboard and the overlay window live
//! here; all state logic lives in the controller.
//!
//! No tray icon and no hidden mode (PLAN.md §5c): closing the window quits
//! and releases everything.

mod app;
pub mod audio;
mod shot;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use hidcast_capture::{HotkeyConfig, RouterConfig, default_backend};
use hidcast_link::Layout;

use crate::control::{BleRadio, ConfigMacros, DesktopPermissions, StoreReceivers};
use crate::controller::{
    CaptureView, Controller, ControllerConfig, Deps, KeyPlatform, MacroProgress, MacroView, Phase,
    PermissionProblem, ReceiverView, UiState, banner, capture_ext,
};
use crate::store::KeyStore;

/// `hidcast [gui]` options.
#[derive(clap::Parser, Debug)]
#[command(name = "hidcast", about = "HIDCast: open the app window (see `hidcast --help` for the CLI)")]
pub struct GuiArgs {
    /// Plain-text key store file instead of the OS keychain (testing only).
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
    /// Grab toggle: "double-tap RAlt" (default), "double-tap RCtrl", or a chord.
    #[arg(long)]
    pub hotkey: Option<String>,
    /// Development: show the window with canned state (no Bluetooth, no
    /// capture, no key store) and exit. Value: the phase to show
    /// (released, captured, command, auto, searching, permissions).
    #[arg(long, hide = true, num_args = 0..=1, default_missing_value = "released", require_equals = true)]
    pub gui_smoke_test: Option<String>,
    /// With --gui-smoke-test: seconds before exiting (default 2).
    #[arg(long, hide = true, default_value_t = 2.0)]
    pub gui_smoke_secs: f64,
    /// With --gui-smoke-test: save PNGs of this app's own windows here.
    #[arg(long, hide = true, value_name = "DIR")]
    pub gui_smoke_shot: Option<PathBuf>,
}

/// Where the window gets its state from.
pub enum Source {
    Live(crate::controller::ControllerHandle),
    /// Canned state; commands are ignored.
    Demo(Box<UiState>),
}

pub fn run(a: GuiArgs) -> Result<()> {
    let hotkey = match &a.hotkey {
        Some(s) => HotkeyConfig::parse(s).map_err(|e| anyhow!("bad --hotkey {s:?}: {e}"))?,
        None => HotkeyConfig::default(),
    };
    let demo = a.gui_smoke_test.clone();
    let initial = match (&demo, &a.receiver) {
        (None, Some(sel)) => {
            let store = KeyStore::open(a.config_dir.clone(), a.keystore_file.clone())?;
            Some(store.find(sel)?.dev_id()?)
        }
        _ => None,
    };
    let quit_after = demo.as_ref().map(|_| Duration::from_secs_f64(a.gui_smoke_secs.max(0.2)));
    let shot = match (&demo, &a.gui_smoke_shot) {
        (Some(phase), Some(dir)) => Some((dir.clone(), phase.clone())),
        _ => None,
    };

    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("HIDCast")
            .with_app_id("hidcast")
            .with_inner_size([780.0, 860.0])
            .with_min_inner_size([520.0, 480.0])
            .with_position([120.0, 90.0])
            // glow picks one GL config for every window: it must allow alpha
            // for the transparent overlay. The panels paint an opaque background.
            .with_transparent(true),
        ..Default::default()
    };
    let config_dir = a.config_dir.clone();
    let keystore_file = a.keystore_file.clone();
    eframe::run_native(
        "HIDCast",
        options,
        Box::new(move |cc| {
            let source = match &demo {
                Some(phase) => Source::Demo(Box::new(demo_state(phase, &hotkey))),
                None => {
                    let ctx = cc.egui_ctx.clone();
                    let deps = Deps {
                        backend: Some(default_backend()),
                        permissions: Arc::new(DesktopPermissions),
                        radio: Arc::new(BleRadio),
                        receivers: Arc::new(StoreReceivers { config_dir: config_dir.clone(), keystore_file }),
                        macros: Arc::new(ConfigMacros { config_dir }),
                    };
                    let cfg = ControllerConfig {
                        router: RouterConfig { hotkey: hotkey.clone(), ..Default::default() },
                        initial,
                        repaint: Some(Arc::new(move || ctx.request_repaint())),
                        ..Default::default()
                    };
                    Source::Live(Controller::spawn(cfg, deps)?)
                }
            };
            Ok(Box::new(app::HidcastApp::new(cc, source, quit_after.map(|d| Instant::now() + d), shot)))
        }),
    )
    .map_err(|e| anyhow!("window: {e}"))
}

/// Canned state for `--gui-smoke-test=<phase>`.
fn demo_state(phase: &str, hotkey: &HotkeyConfig) -> UiState {
    let p = KeyPlatform::current();
    let mut s = UiState {
        phase: Phase::Released,
        target: Some("bench-1".into()),
        target_dev_id: Some(0xA1B2_C3D4_E5F6_0718),
        link_up: true,
        rssi: Some(-58),
        leds: Some(hidcast_proto::hid::led::NUM_LOCK),
        layout: Layout::EnUs,
        receivers: vec![
            ReceiverView {
                dev_id: 0xA1B2_C3D4_E5F6_0718,
                name: "bench-1".into(),
                layout: Layout::EnUs,
                rssi: Some(-58),
                in_range: true,
                selected: true,
            },
            ReceiverView {
                dev_id: 0x0102_0304_0506_0708,
                name: "press-7".into(),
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
        emergency_text: capture_ext::emergency_help(),
        ..Default::default()
    };
    match phase {
        "captured" => s.phase = Phase::Captured,
        "command" => s.phase = Phase::CommandLayer,
        "auto" => {
            s.phase = Phase::AutoReleased {
                reason: "the link to the receiver was lost".into(),
                until: Instant::now() + Duration::from_secs(3600),
            }
        }
        "searching" => {
            s.phase = Phase::Searching;
            s.link_up = false;
            s.leds = None;
        }
        "permissions" => {
            s.capture.running = false;
            s.capture.permissions = vec![PermissionProblem::InputMonitoring, PermissionProblem::Accessibility];
        }
        "macro" => s.macro_progress = Some(MacroProgress { name: "Login".into(), done: 1, total: 3 }),
        _ => {}
    }
    s
}
