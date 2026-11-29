//! Controller state machine against the mock receiver and a fake capture
//! backend that injects RawEvents.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use hidcast_capture::{CaptureBackend, EventSink, HidKey, OsKey, RawEvent, RouterConfig, parse_chord};
use hidcast_link::mock::MockReceiver;
use hidcast_link::{Connector, Layout};
use hidcast_proto::crypto::Psk;
use hidcast_proto::hid::{modifier, usage};
use hidcast_proto::msg::{DeviceMsg, HostMsg};

use super::*;

const ID: u64 = 0x1234_5678_9ABC_DEF0;
const PSK: Psk = [7; 32];

#[derive(Clone, Default)]
struct FakeBackend {
    sink: Arc<Mutex<Option<Arc<dyn EventSink>>>>,
    grabs: Arc<Mutex<Vec<bool>>>,
    stopped: Arc<Mutex<bool>>,
}

impl CaptureBackend for FakeBackend {
    fn name(&self) -> &'static str {
        "fake"
    }
    fn start(&mut self, sink: Arc<dyn EventSink>) -> hidcast_capture::Result<()> {
        *self.sink.lock().unwrap() = Some(sink);
        Ok(())
    }
    fn set_grab(&mut self, grab: bool) -> hidcast_capture::Result<()> {
        let mut g = self.grabs.lock().unwrap();
        if g.last() != Some(&grab) {
            g.push(grab);
        }
        Ok(())
    }
    fn stop(&mut self) {
        *self.stopped.lock().unwrap() = true;
    }
}

impl FakeBackend {
    fn key(&self, u: u8, down: bool) {
        let s = self.sink.lock().unwrap().clone().expect("backend started");
        s.on_event(RawEvent::Key { code: OsKey::Hid(HidKey::Keyboard(u)), down, repeat: false });
    }
    fn tap(&self, u: u8) {
        self.key(u, true);
        std::thread::sleep(Duration::from_millis(5));
        self.key(u, false);
    }
    fn double_tap_ralt(&self) {
        self.tap(usage::RIGHT_ALT);
        std::thread::sleep(Duration::from_millis(20));
        self.tap(usage::RIGHT_ALT);
    }
    fn grabs(&self) -> Vec<bool> {
        self.grabs.lock().unwrap().clone()
    }
}

struct MockRadio(MockReceiver);
#[async_trait]
impl Radio for MockRadio {
    async fn connector(&self, _rx: &ReceiverInfo) -> Result<Box<dyn Connector>, String> {
        Ok(Box::new(self.0.connector()))
    }
    async fn scan(&self, _known: &[(u64, Psk)], _dur: Duration) -> Result<Vec<ScanHit>, String> {
        Ok(vec![ScanHit { dev_id: Some(ID), rssi: Some(-55), label: "bench-1".into() }])
    }
}

struct Fixed(Vec<ReceiverInfo>);
impl ReceiverSource for Fixed {
    fn list(&self) -> Result<Vec<ReceiverInfo>, String> {
        Ok(self.0.clone())
    }
}

struct Granted;
impl Permissions for Granted {
    fn check(&self) -> Vec<PermissionProblem> {
        vec![]
    }
}

struct Denied;
impl Permissions for Denied {
    fn check(&self) -> Vec<PermissionProblem> {
        vec![PermissionProblem::InputMonitoring]
    }
}

struct TestMacros(Vec<MacroEntry>);
impl MacroProvider for TestMacros {
    fn for_target(&self, _rx: &ReceiverInfo) -> Result<Vec<MacroEntry>, String> {
        Ok(self.0.clone())
    }
}

struct Rig {
    h: ControllerHandle,
    mock: MockReceiver,
    be: FakeBackend,
}

fn rig_with(perm: Arc<dyn Permissions>, macros: Vec<MacroEntry>, prep: impl FnOnce(&MockReceiver)) -> Rig {
    let mock = MockReceiver::new(ID, PSK);
    prep(&mock);
    let be = FakeBackend::default();
    let deps = Deps {
        backend: Some(Box::new(be.clone())),
        permissions: perm,
        radio: Arc::new(MockRadio(mock.clone())),
        receivers: Arc::new(Fixed(vec![ReceiverInfo { dev_id: ID, psk: PSK, name: "bench-1".into(), layout: Layout::EnUs }])),
        macros: Arc::new(TestMacros(macros)),
    };
    let cfg = ControllerConfig {
        router: RouterConfig {
            link_down_release: Duration::from_millis(300),
            emergency_hold: Duration::from_millis(300),
            defer_grab_until_idle: false,
            ..Default::default()
        },
        key_delay: Duration::from_millis(1),
        auto_release_banner: Duration::from_millis(600),
        platform: KeyPlatform::Other,
        link_tweak: Some(Arc::new(|c: &mut LinkConfig| {
            c.backoff_min = Duration::from_millis(20);
            c.backoff_max = Duration::from_millis(50);
            c.chord_hold = Duration::from_millis(5);
        })),
        ..Default::default()
    };
    Rig { h: Controller::spawn(cfg, deps).unwrap(), mock, be }
}

fn rig() -> Rig {
    rig_with(Arc::new(Granted), vec![], |_| {})
}

fn wait(h: &ControllerHandle, what: &str, pred: impl Fn(&UiState) -> bool) -> UiState {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let s = h.state();
        if pred(&s) {
            return s;
        }
        if Instant::now() > end {
            panic!("timed out waiting for {what}; state: {s:#?}");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn keyboards(m: &MockReceiver) -> Vec<hidcast_proto::hid::KeyboardReport> {
    m.received().into_iter().filter_map(|m| if let HostMsg::Keyboard(r) = m { Some(r) } else { None }).collect()
}

#[test]
fn searching_to_captured_to_command_to_released() {
    // Two refused connects first: we must see "searching" before "released".
    let r = rig_with(Arc::new(Granted), vec![], |m| m.fail_next_connects(2));
    let s = wait(&r.h, "searching", |s| s.phase == Phase::Searching);
    assert_eq!(s.target.as_deref(), Some("bench-1"));
    assert!(s.capture.running);
    let s = wait(&r.h, "released", |s| s.phase == Phase::Released);
    assert!(s.link_up);
    assert_eq!(banner::banner(&s).tone, banner::Tone::Released);

    r.be.double_tap_ralt();
    wait(&r.h, "captured", |s| s.phase == Phase::Captured);
    assert_eq!(r.be.grabs(), [true]);

    // Keys go to the target.
    r.mock.clear_log();
    r.be.key(0x04, true);
    let end = Instant::now() + Duration::from_secs(2);
    while !keyboards(&r.mock).iter().any(|k| k.keys[0] == 0x04) {
        assert!(Instant::now() < end, "A never reached the target: {:?}", r.mock.received());
        std::thread::sleep(Duration::from_millis(5));
    }
    r.be.key(0x04, false);

    r.be.double_tap_ralt();
    let s = wait(&r.h, "command layer", |s| s.phase == Phase::CommandLayer);
    assert_eq!(banner::banner(&s).tone, banner::Tone::Command);

    r.be.tap(usage::ESCAPE);
    let s = wait(&r.h, "released", |s| s.phase == Phase::Released);
    assert!(!matches!(s.phase, Phase::AutoReleased { .. }));
    assert_eq!(r.be.grabs(), [true, false]);
    assert!(r.mock.received().contains(&HostMsg::ReleaseAll));
}

#[test]
fn capture_and_release_buttons() {
    let r = rig();
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    r.h.send(UiCommand::Capture);
    wait(&r.h, "captured", |s| s.phase == Phase::Captured);
    r.h.send(UiCommand::Release);
    // A user release is blue, not the yellow auto-release.
    let s = wait(&r.h, "released", |s| s.phase != Phase::Captured);
    assert_eq!(s.phase, Phase::Released);
    assert_eq!(r.be.grabs(), [true, false]);
}

#[test]
fn link_drop_auto_releases() {
    let r = rig();
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    r.h.send(UiCommand::Capture);
    wait(&r.h, "captured", |s| s.phase == Phase::Captured);
    r.mock.fail_next_connects(1000);
    r.mock.drop_link();
    let s = wait(&r.h, "link down while captured", |s| !s.link_up);
    assert_eq!(s.phase, Phase::Captured, "still captured during the grace period");
    assert!(banner::banner(&s).body.contains("link is down"));
    let s = wait(&r.h, "auto-released", |s| matches!(s.phase, Phase::AutoReleased { .. }));
    let Phase::AutoReleased { reason, .. } = &s.phase else { unreachable!() };
    assert!(reason.contains("link"), "{reason}");
    assert_eq!(banner::banner(&s).tone, banner::Tone::Warning);
    assert_eq!(r.be.grabs(), [true, false]);
    // The yellow banner times out into "searching".
    wait(&r.h, "searching", |s| s.phase == Phase::Searching);
}

#[test]
fn soft_key_reaches_target() {
    let r = rig();
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    r.mock.clear_log();
    r.h.send(UiCommand::SendSoftKey(parse_chord("Win+R").unwrap()));
    let end = Instant::now() + Duration::from_secs(2);
    loop {
        let k = keyboards(&r.mock);
        if k.iter().any(|k| k.modifiers == modifier::LEFT_GUI && k.keys[0] == 0x15) && k.last().unwrap().keys[0] == 0 {
            break;
        }
        assert!(Instant::now() < end, "Win+R not sent: {k:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
    // Not grabbed by a soft key.
    assert!(r.be.grabs().is_empty());
}

#[test]
fn macro_runs_and_cancels() {
    let quick = MacroEntry::test("quick", Some(1), false, &["Win+R"], 0);
    let slow = MacroEntry::test("slow", Some(2), false, &["Win+R", "Win+R", "Win+R"], 2000);
    let confirm = MacroEntry::test("careful", Some(3), true, &["Win+R"], 0);
    let r = rig_with(Arc::new(Granted), vec![quick, slow, confirm], |_| {});
    let s = wait(&r.h, "released", |s| s.phase == Phase::Released);
    assert_eq!(s.macros.len(), 3);
    assert!(s.macros.iter().all(|m| m.needs_confirm), "first use on a target needs confirmation");

    r.h.send(UiCommand::RunMacro("quick".into()));
    let s = wait(&r.h, "quick done", |s| s.macro_progress.is_none() && !s.macros[0].needs_confirm);
    assert!(s.macros[2].needs_confirm, "confirm = true always asks");

    r.h.send(UiCommand::RunMacro("slow".into()));
    wait(&r.h, "slow running", |s| s.macro_progress.as_ref().is_some_and(|p| p.done >= 2));
    let t = Instant::now();
    r.h.send(UiCommand::CancelMacro);
    wait(&r.h, "slow cancelled", |s| s.macro_progress.is_none());
    assert!(t.elapsed() < Duration::from_millis(1500), "cancel interrupts the delay");
    assert!(r.h.state().last_error.is_none(), "{:?}", r.h.state().last_error);

    // Command layer slot 3 asks for confirmation in the window.
    r.be.double_tap_ralt();
    wait(&r.h, "captured", |s| s.phase == Phase::Captured);
    r.be.double_tap_ralt();
    wait(&r.h, "command", |s| s.phase == Phase::CommandLayer);
    r.be.tap(0x20); // "3"
    wait(&r.h, "confirm request", |s| s.confirm_request.as_deref() == Some("careful"));
}

#[test]
fn type_clipboard_validates_layout() {
    let r = rig();
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    r.h.send(UiCommand::TypeClipboard("naïve".into()));
    let s = wait(&r.h, "error", |s| s.last_error.is_some());
    assert!(s.last_error.unwrap().contains("can't type"));
    r.h.send(UiCommand::ClearError);
    r.mock.clear_log();
    r.h.send(UiCommand::TypeClipboard("ab".into()));
    wait(&r.h, "typed", |s| s.macro_progress.is_none() && keyboards(&r.mock).len() >= 4);
}

#[test]
fn leds_and_permissions() {
    let r = rig_with(Arc::new(Denied), vec![], |_| {});
    let s = wait(&r.h, "released", |s| s.phase == Phase::Released);
    assert_eq!(s.capture.permissions, [PermissionProblem::InputMonitoring]);
    assert!(!s.capture.running, "no capture without permission");
    r.h.send(UiCommand::Capture);
    wait(&r.h, "error", |s| s.last_error.is_some());
    assert!(r.be.grabs().is_empty());

    assert!(r.mock.notify(&DeviceMsg::Leds(hidcast_proto::hid::led::CAPS_LOCK)));
    let s = wait(&r.h, "leds", |s| s.leds.is_some());
    assert_eq!(leds_text(s.leds.unwrap()), "Caps on, Num off, Scroll off");
}

#[test]
fn shutdown_releases_and_stops_backend() {
    let mut r = rig();
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    r.h.send(UiCommand::Capture);
    wait(&r.h, "captured", |s| s.phase == Phase::Captured);
    let mut watch = r.h.subscribe();
    r.h.shutdown();
    assert_eq!(r.be.grabs(), [true, false]);
    assert!(*r.be.stopped.lock().unwrap());
    assert!(r.mock.received().contains(&HostMsg::ReleaseAll));
    assert!(watch.borrow_and_update().stopped);
}

#[test]
fn rescan_marks_in_range() {
    let r = rig();
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    r.h.send(UiCommand::Rescan);
    let s = wait(&r.h, "scan", |s| s.receivers.first().is_some_and(|v| v.in_range));
    assert_eq!(s.receivers[0].rssi, Some(-55));
    // The scan RSSI is for the picker only; the top bar waits for the live value.
    assert!(!s.rssi_live);
}

#[test]
fn live_rssi_follows_the_session() {
    let r = rig();
    wait(&r.h, "link up", |s| s.link_up);
    let s = r.h.state();
    assert_eq!((s.rssi, s.rssi_live, s.signal_bars()), (None, false, None));
    assert_eq!(s.signal_tip(), "Signal strength not reported yet");
    assert!(r.mock.notify(&DeviceMsg::LinkQuality { rssi: -58 }));
    let s = wait(&r.h, "live rssi", |s| s.rssi == Some(-58));
    assert!(s.rssi_live);
    assert_eq!(s.signal_bars(), Some(4));
    assert_eq!(s.signal_tip(), "Signal \u{2212}58 dBm");
    assert!(r.mock.notify(&DeviceMsg::LinkQuality { rssi: -83 }));
    let s = wait(&r.h, "weaker", |s| s.rssi == Some(-83));
    assert_eq!(s.signal_bars(), Some(1));
    r.mock.fail_next_connects(1000);
    r.mock.drop_link();
    let s = wait(&r.h, "cleared", |s| !s.link_up);
    assert_eq!((s.rssi, s.rssi_live, s.signal_bars()), (None, false, None));
}

#[test]
fn rssi_bar_thresholds() {
    let cases = [(0, 4), (-60, 4), (-61, 3), (-70, 3), (-71, 2), (-80, 2), (-81, 1), (-90, 1), (-91, 0), (-127, 0)];
    for (rssi, bars) in cases {
        assert_eq!(rssi_bars(rssi), bars, "{rssi} dBm");
    }
}

fn slow_macro() -> MacroEntry {
    MacroEntry::test("slow", Some(2), false, &["Win+R", "Win+R", "Win+R"], 2000)
}

fn wait_running(r: &Rig) {
    wait(&r.h, "macro running", |s| s.macro_progress.as_ref().is_some_and(|p| p.done >= 1));
}

/// After the job ends nothing may press a key any more.
fn assert_stopped_sending(r: &Rig) {
    wait(&r.h, "macro cancelled", |s| s.macro_progress.is_none());
    assert!(r.mock.received().contains(&HostMsg::ReleaseAll));
    r.mock.clear_log();
    std::thread::sleep(Duration::from_millis(300));
    let pressed: Vec<_> = keyboards(&r.mock).into_iter().filter(|k| k.modifiers != 0 || k.keys[0] != 0).collect();
    assert!(pressed.is_empty(), "kept sending after release: {pressed:?}");
}

/// Run "slow" from the command layer (slot 2), already confirmed once.
fn start_from_command_layer(r: &Rig) {
    r.h.send(UiCommand::RunMacro("slow".into()));
    wait_running(r);
    r.h.send(UiCommand::CancelMacro);
    wait(&r.h, "first run cancelled", |s| s.macro_progress.is_none());
    r.be.double_tap_ralt();
    wait(&r.h, "captured", |s| s.phase == Phase::Captured);
    r.be.double_tap_ralt();
    wait(&r.h, "command", |s| s.phase == Phase::CommandLayer);
    r.be.tap(0x1F); // "2"
    wait(&r.h, "back to captured", |s| s.phase == Phase::Captured);
    wait_running(r);
}

#[test]
fn emergency_release_cancels_macro() {
    let r = rig_with(Arc::new(Granted), vec![slow_macro()], |_| {});
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    // Started from the panel while released: only an automatic release stops it.
    r.h.send(UiCommand::RunMacro("slow".into()));
    wait_running(&r);
    r.h.send(UiCommand::Capture);
    wait(&r.h, "captured", |s| s.phase == Phase::Captured);
    r.be.key(usage::LEFT_SHIFT, true);
    r.be.key(usage::RIGHT_SHIFT, true);
    let s = wait(&r.h, "emergency release", |s| matches!(s.phase, Phase::AutoReleased { .. }));
    r.be.key(usage::LEFT_SHIFT, false);
    r.be.key(usage::RIGHT_SHIFT, false);
    let Phase::AutoReleased { reason, .. } = &s.phase else { unreachable!() };
    assert!(reason.contains("emergency"), "{reason}");
    assert_stopped_sending(&r);
}

#[test]
fn link_loss_auto_release_cancels_macro() {
    let r = rig_with(Arc::new(Granted), vec![slow_macro()], |_| {});
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    r.h.send(UiCommand::RunMacro("slow".into()));
    wait_running(&r);
    r.h.send(UiCommand::Capture);
    wait(&r.h, "captured", |s| s.phase == Phase::Captured);
    r.mock.fail_next_connects(1000);
    r.mock.drop_link();
    wait(&r.h, "auto-released", |s| matches!(s.phase, Phase::AutoReleased { .. }));
    wait(&r.h, "macro cancelled", |s| s.macro_progress.is_none());
}

#[test]
fn forced_release_cancels_macro() {
    // `force_release` (screen lock, errors) is automatic too.
    let r = rig_with(Arc::new(Granted), vec![slow_macro()], |_| {});
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    r.h.send(UiCommand::RunMacro("slow".into()));
    wait_running(&r);
    r.h.send(UiCommand::Capture);
    wait(&r.h, "captured", |s| s.phase == Phase::Captured);
    r.h.router.force_release();
    wait(&r.h, "auto-released", |s| matches!(s.phase, Phase::AutoReleased { .. }));
    assert_stopped_sending(&r);
}

#[test]
fn hotkey_release_cancels_macro_started_while_captured() {
    let r = rig_with(Arc::new(Granted), vec![slow_macro()], |_| {});
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    start_from_command_layer(&r);
    r.be.double_tap_ralt();
    wait(&r.h, "command", |s| s.phase == Phase::CommandLayer);
    r.be.tap(usage::ESCAPE);
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    assert_stopped_sending(&r);
}

#[test]
fn release_button_cancels_macro_started_while_captured() {
    let r = rig_with(Arc::new(Granted), vec![slow_macro()], |_| {});
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    start_from_command_layer(&r);
    r.h.send(UiCommand::Release);
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    assert_stopped_sending(&r);
}

#[test]
fn user_release_keeps_panel_macro_running() {
    let r = rig_with(Arc::new(Granted), vec![slow_macro()], |_| {});
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    r.h.send(UiCommand::RunMacro("slow".into()));
    wait_running(&r);
    r.h.send(UiCommand::Capture);
    wait(&r.h, "captured", |s| s.phase == Phase::Captured);
    r.h.send(UiCommand::Release);
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    std::thread::sleep(Duration::from_millis(200));
    assert!(r.h.state().macro_progress.is_some(), "panel macro must keep running across a user release");
}
