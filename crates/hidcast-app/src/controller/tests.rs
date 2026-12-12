//! Controller state machine against the mock receiver and a fake capture
//! backend that injects RawEvents.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use hidcast_capture::{CaptureBackend, EventSink, HidKey, OsKey, RawEvent, RouterConfig, parse_chord};
use hidcast_link::mock::MockReceiver;
use hidcast_link::{Connector, Layout};
use hidcast_proto::crypto::Psk;
use hidcast_proto::hid::{KeyboardReport, modifier, usage};
use hidcast_proto::msg::{DeviceMsg, HostMsg};

use super::session::Away;
use super::*;

const ID: u64 = 0x1234_5678_9ABC_DEF0;
const PSK: Psk = [7; 32];

#[derive(Clone, Default)]
struct FakeBackend {
    sink: Arc<Mutex<Option<Arc<dyn EventSink>>>>,
    grabs: Arc<Mutex<Vec<bool>>>,
    stopped: Arc<Mutex<bool>>,
    /// The OS refuses the grab.
    fail_grab: Arc<AtomicBool>,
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
        if grab && self.fail_grab.load(Ordering::SeqCst) {
            return Err(hidcast_capture::CaptureError::Os("the device is busy".into()));
        }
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

/// A session source the test drives.
#[derive(Clone, Default)]
struct FakeSession {
    /// What the session is like when the controller starts watching.
    at_start: Vec<SessionEvent>,
    tx: Arc<Mutex<Option<mpsc::UnboundedSender<SessionEvent>>>>,
}

impl SessionSource for FakeSession {
    fn watch(&self) -> mpsc::UnboundedReceiver<SessionEvent> {
        let (tx, rx) = mpsc::unbounded_channel();
        for &e in &self.at_start {
            let _ = tx.send(e);
        }
        *self.tx.lock().unwrap() = Some(tx);
        rx
    }
}

impl FakeSession {
    fn starting(at_start: &[SessionEvent]) -> Self {
        FakeSession { at_start: at_start.to_vec(), ..Default::default() }
    }
    fn send(&self, e: SessionEvent) {
        self.tx.lock().unwrap().as_ref().expect("the controller is watching").send(e).expect("the controller is running");
    }
}

struct Rig {
    h: ControllerHandle,
    mock: MockReceiver,
    be: FakeBackend,
    session: FakeSession,
}

fn bench1() -> ReceiverInfo {
    ReceiverInfo { dev_id: ID, psk: PSK, name: "bench-1".into(), layout: Layout::EnUs, ..Default::default() }
}

fn rig_with(perm: Arc<dyn Permissions>, macros: Vec<MacroEntry>, prep: impl FnOnce(&MockReceiver)) -> Rig {
    rig_full(perm, macros, prep, Arc::new(Fixed(vec![bench1()])), Arc::new(local::NoLocalUsb))
}

fn rig_full(
    perm: Arc<dyn Permissions>,
    macros: Vec<MacroEntry>,
    prep: impl FnOnce(&MockReceiver),
    receivers: Arc<dyn ReceiverSource>,
    usb: Arc<dyn LocalUsb>,
) -> Rig {
    rig_on(KeyPlatform::Other, perm, macros, prep, receivers, usb)
}

fn rig_on(
    platform: KeyPlatform,
    perm: Arc<dyn Permissions>,
    macros: Vec<MacroEntry>,
    prep: impl FnOnce(&MockReceiver),
    receivers: Arc<dyn ReceiverSource>,
    usb: Arc<dyn LocalUsb>,
) -> Rig {
    rig_app(platform, perm, macros, prep, receivers, usb, Arc::new(NoAppStore))
}

fn rig_app(
    platform: KeyPlatform,
    perm: Arc<dyn Permissions>,
    macros: Vec<MacroEntry>,
    prep: impl FnOnce(&MockReceiver),
    receivers: Arc<dyn ReceiverSource>,
    usb: Arc<dyn LocalUsb>,
    app: Arc<dyn AppStore>,
) -> Rig {
    rig_cfg(platform, perm, macros, prep, receivers, usb, app, FakeSession::default(), |_| {})
}

/// The plain rig with this session source and a changed configuration.
fn rig_session(session: FakeSession, tweak: impl FnOnce(&mut ControllerConfig)) -> Rig {
    rig_cfg(
        KeyPlatform::Other,
        Arc::new(Granted),
        vec![],
        |_| {},
        Arc::new(Fixed(vec![bench1()])),
        Arc::new(local::NoLocalUsb),
        Arc::new(NoAppStore),
        session,
        tweak,
    )
}

#[allow(clippy::too_many_arguments)]
fn rig_cfg(
    platform: KeyPlatform,
    perm: Arc<dyn Permissions>,
    macros: Vec<MacroEntry>,
    prep: impl FnOnce(&MockReceiver),
    receivers: Arc<dyn ReceiverSource>,
    usb: Arc<dyn LocalUsb>,
    app: Arc<dyn AppStore>,
    session: FakeSession,
    tweak: impl FnOnce(&mut ControllerConfig),
) -> Rig {
    let mock = MockReceiver::new(ID, PSK);
    prep(&mock);
    let be = FakeBackend::default();
    let deps = Deps {
        backend: Some(Box::new(be.clone())),
        permissions: perm,
        session: Arc::new(session.clone()),
        radio: Arc::new(MockRadio(mock.clone())),
        receivers,
        macros: Arc::new(TestMacros(macros)),
        local: usb,
        app,
    };
    let mut cfg = ControllerConfig {
        router: RouterConfig {
            link_down_release: Duration::from_millis(300),
            both_shifts_release: Some(Duration::from_millis(300)),
            defer_grab_until_idle: false,
            // The fake backend timestamps key events when the test thread
            // sends them, so a busy CI runner that pauses the thread between
            // the taps must not break a double tap or end the command layer.
            hotkey: hidcast_capture::HotkeyConfig::DoubleTap {
                key: hidcast_capture::HidKey::Keyboard(usage::RIGHT_ALT),
                window_ms: 3000,
            },
            tap_max_hold: Duration::from_secs(3),
            command_timeout: Duration::from_secs(30),
            ..Default::default()
        },
        key_delay: Duration::from_millis(1),
        auto_release_banner: Duration::from_millis(600),
        platform,
        link_tweak: Some(Arc::new(|c: &mut LinkConfig| {
            c.backoff_min = Duration::from_millis(20);
            c.backoff_max = Duration::from_millis(50);
            c.chord_hold = Duration::from_millis(5);
        })),
        local_poll: Duration::from_millis(30),
        search_long_after: Duration::from_millis(400),
        bootloader_timeout: Duration::from_millis(500),
        restart_timeout: Duration::from_millis(500),
        ..Default::default()
    };
    tweak(&mut cfg);
    Rig { h: Controller::spawn(cfg, deps).unwrap(), mock, be, session }
}

fn rig() -> Rig {
    rig_with(Arc::new(Granted), vec![], |_| {})
}

/// Wait until the backend has seen exactly these grab/ungrab calls. The UI
/// state can change a moment before the capture thread calls `set_grab`, so
/// asserting straight after a phase change races on a busy runner.
fn wait_grabs(be: &FakeBackend, want: &[bool]) {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let got = be.grabs();
        if got == want {
            return;
        }
        if Instant::now() > end {
            panic!("timed out waiting for grabs {want:?}; got {got:?}");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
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

/// The link sends frames on its own thread, after the UI state already
/// changed, so wait for `ReleaseAll` to reach the receiver (a busy test
/// runner can take a moment).
fn wait_release_all(m: &MockReceiver) {
    let end = Instant::now() + Duration::from_secs(5);
    while !m.received().contains(&HostMsg::ReleaseAll) {
        if Instant::now() > end {
            panic!("timed out waiting for ReleaseAll; received: {:?}", m.received());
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
    assert_eq!(banner::status_text(&s).as_deref(), Some("Connected to bench-1 · released"));

    r.be.double_tap_ralt();
    wait(&r.h, "captured", |s| s.phase == Phase::Captured);
    wait_grabs(&r.be, &[true]);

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
    assert!(banner::is_captured(&s.phase), "the command layer is still captured");

    r.be.tap(usage::ESCAPE);
    let s = wait(&r.h, "released", |s| s.phase == Phase::Released);
    assert!(!matches!(s.phase, Phase::AutoReleased { .. }));
    wait_grabs(&r.be, &[true, false]);
    wait_release_all(&r.mock);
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
    wait_grabs(&r.be, &[true, false]);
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
    assert!(copy::link_line(&s).unwrap().contains("link lost"), "{:?}", copy::link_line(&s));
    let s = wait(&r.h, "auto-released", |s| matches!(s.phase, Phase::AutoReleased { .. }));
    let Phase::AutoReleased { reason, .. } = &s.phase else { unreachable!() };
    assert!(reason.contains("link"), "{reason}");
    assert!(banner::status_text(&s).unwrap().starts_with("Auto-released: "), "{:?}", banner::status_text(&s));
    wait_grabs(&r.be, &[true, false]);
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
    r.h.send(UiCommand::TypeText { text: "naïve".into(), options: Default::default(), skip_unsupported: false });
    let s = wait(&r.h, "error", |s| s.last_error.is_some());
    assert!(s.last_error.unwrap().contains("can't type"));
    r.h.send(UiCommand::ClearError);
    r.mock.clear_log();
    r.h.send(UiCommand::TypeText { text: "ab".into(), options: Default::default(), skip_unsupported: false });
    wait(&r.h, "typed", |s| s.typing.is_none() && keyboards(&r.mock).len() >= 4);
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
    wait_grabs(&r.be, &[true, false]);
    assert!(*r.be.stopped.lock().unwrap());
    wait_release_all(&r.mock);
    assert!(watch.borrow_and_update().stopped);
}

#[test]
fn rescan_marks_in_range() {
    let r = rig();
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    r.h.send(UiCommand::Rescan);
    // The signal strength, not `in_range`: a linked receiver is in range
    // before any scan.
    let s = wait(&r.h, "scan", |s| s.receivers.first().is_some_and(|v| v.rssi.is_some()));
    assert_eq!(s.receivers[0].rssi, Some(-55));
    assert!(s.receivers[0].in_range);
    // The scan RSSI is for the picker only; the top bar waits for the live value.
    assert!(!s.rssi_live);
}

/// The linked receiver counts as in range without a search: a search
/// can't find it, because it stops advertising while connected.
#[test]
fn the_linked_receiver_is_in_range() {
    let r = rig();
    let s = wait(&r.h, "link up", |s| s.link_up);
    assert!(s.receivers[0].in_range);
    assert_eq!(s.receivers[0].rssi, None, "no search has run");
}

/// A saved receiver that is nowhere near (an old key, a dongle put away).
fn stale(n: u64) -> ReceiverInfo {
    ReceiverInfo { dev_id: 0x5000 + n, psk: [n as u8; 32], name: format!("old-{n}"), layout: Layout::EnUs, ..Default::default() }
}

/// Several receivers are saved and none is chosen: the only one the scan
/// finds is selected and connected, without a visit to the picker.
#[test]
fn the_only_receiver_in_range_is_selected() {
    let saved = vec![stale(1), bench1(), stale(2)];
    let r = rig_full(Arc::new(Granted), vec![], |_| {}, Arc::new(Fixed(saved)), Arc::new(local::NoLocalUsb));
    let s = wait(&r.h, "link up", |s| s.link_up);
    assert_eq!(s.target.as_deref(), Some("bench-1"));
    assert_eq!(s.target_dev_id, Some(ID));
    let chosen: Vec<_> = s.receivers.iter().filter(|v| v.selected).map(|v| v.name.as_str()).collect();
    assert_eq!(chosen, ["bench-1"]);
}

/// With `autoconnect` off nothing is chosen for the user.
#[test]
fn no_receiver_is_selected_without_autoconnect() {
    let saved = vec![stale(1), bench1()];
    let r = rig_cfg(
        KeyPlatform::Other,
        Arc::new(Granted),
        vec![],
        |_| {},
        Arc::new(Fixed(saved)),
        Arc::new(local::NoLocalUsb),
        Arc::new(NoAppStore),
        FakeSession::default(),
        |c| c.autoconnect = false,
    );
    r.h.send(UiCommand::Rescan);
    let s = wait(&r.h, "scan", |s| s.receivers.iter().any(|v| v.in_range));
    assert_eq!(s.target, None);
    assert!(!s.link_up);
}

#[test]
fn only_in_range_needs_exactly_one() {
    let saved = [stale(1), bench1(), stale(2)];
    let scan = |ids: &[u64]| ids.iter().map(|&id| (id, Some(-60))).collect::<HashMap<_, _>>();
    assert_eq!(only_in_range(&saved, &scan(&[ID])), Some(ID));
    assert_eq!(only_in_range(&saved, &scan(&[])), None);
    assert_eq!(only_in_range(&saved, &scan(&[ID, stale(2).dev_id])), None, "two in range: the user chooses");
    // A receiver that answers but isn't saved here doesn't count.
    assert_eq!(only_in_range(&saved, &scan(&[0x9999])), None);
    assert_eq!(only_in_range(&saved, &scan(&[0x9999, ID])), Some(ID));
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
    wait_release_all(&r.mock);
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
fn both_shifts_cancel_a_macro() {
    let r = rig_with(Arc::new(Granted), vec![slow_macro()], |_| {});
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    // Started from the panel while released: the hotkey would leave it
    // running. Both Shift keys stop everything.
    r.h.send(UiCommand::RunMacro("slow".into()));
    wait_running(&r);
    r.h.send(UiCommand::Capture);
    wait(&r.h, "captured", |s| s.phase == Phase::Captured);
    r.be.key(usage::LEFT_SHIFT, true);
    r.be.key(usage::RIGHT_SHIFT, true);
    // An ordinary return of control: no "control returned" warning.
    wait(&r.h, "released by both Shift keys", |s| s.phase == Phase::Released);
    r.be.key(usage::LEFT_SHIFT, false);
    r.be.key(usage::RIGHT_SHIFT, false);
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

// ------------------------------------------------------ local receiver ---

use hidcast_proto::keypage::KeyPage;
use hidcast_proto::usb::{Flavor, ResetInfo};
use local::{BootKey, BundledInfo, Detected, Expect, FwInfo, LocalKind, NoBootloader, RestartError, Restarted, UsbBootloaderError, WriteError, WriteMode};
use std::sync::atomic::{AtomicBool, Ordering};

/// The key store in memory.
#[derive(Default)]
struct MemStore {
    rx: Mutex<Vec<(ReceiverInfo, String)>>,
    backend: Mutex<Option<KeyBackend>>,
    fail_switch: AtomicBool,
}

impl MemStore {
    fn with(rs: Vec<ReceiverInfo>) -> Arc<Self> {
        let s = MemStore::default();
        *s.rx.lock().unwrap() = rs.into_iter().map(|r| (r, "nicenano".to_string())).collect();
        *s.backend.lock().unwrap() = Some(KeyBackend::File);
        Arc::new(s)
    }
    fn names(&self) -> Vec<String> {
        self.rx.lock().unwrap().iter().map(|(r, _)| r.name.clone()).collect()
    }
    fn get(&self, name: &str) -> Option<ReceiverInfo> {
        self.rx.lock().unwrap().iter().find(|(r, _)| r.name == name).map(|(r, _)| r.clone())
    }
}

impl ReceiverSource for MemStore {
    fn list(&self) -> Result<Vec<ReceiverInfo>, String> {
        Ok(self.rx.lock().unwrap().iter().map(|(r, _)| r.clone()).collect())
    }
    fn add(&self, rx: &ReceiverInfo, board: &str) -> Result<(), String> {
        let mut v = self.rx.lock().unwrap();
        if v.iter().any(|(r, _)| r.name == rx.name || r.dev_id == rx.dev_id) {
            return Err("exists".into());
        }
        v.push((rx.clone(), board.into()));
        Ok(())
    }
    fn forget(&self, dev_id: u64) -> Result<(), String> {
        self.rx.lock().unwrap().retain(|(r, _)| r.dev_id != dev_id);
        Ok(())
    }
    fn rename(&self, dev_id: u64, name: &str) -> Result<(), String> {
        let mut v = self.rx.lock().unwrap();
        if v.iter().any(|(r, _)| r.name == name && r.dev_id != dev_id) {
            return Err("exists".into());
        }
        v.iter_mut().find(|(r, _)| r.dev_id == dev_id).ok_or("gone")?.0.name = name.into();
        Ok(())
    }
    fn set_layout(&self, dev_id: u64, layout: Layout) -> Result<(), String> {
        let mut v = self.rx.lock().unwrap();
        v.iter_mut().find(|(r, _)| r.dev_id == dev_id).ok_or("gone")?.0.layout = layout;
        Ok(())
    }
    fn set_target_os(&self, dev_id: u64, os: Option<TargetOs>) -> Result<(), String> {
        let mut v = self.rx.lock().unwrap();
        v.iter_mut().find(|(r, _)| r.dev_id == dev_id).ok_or("gone")?.0.os_override = os;
        Ok(())
    }
    fn key_store(&self) -> KeyStoreView {
        KeyStoreView { backend: *self.backend.lock().unwrap(), switchable: true, detail: "memory".into(), ..Default::default() }
    }
    fn set_key_store(&self, to: KeyBackend) -> Result<usize, String> {
        if self.fail_switch.load(Ordering::SeqCst) {
            return Err("keychain locked".into());
        }
        *self.backend.lock().unwrap() = Some(to);
        Ok(self.rx.lock().unwrap().len())
    }
}

/// Where the fake board is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum At {
    Unplugged,
    Running,
    Bootloader,
}

/// This computer's USB, faked: one board the tests work on (serial "S",
/// update drive "/fake") that moves between running and its bootloader as
/// it is asked to, other things plugged in next to it, and a flasher that
/// records what it was asked to do.
struct FakeUsb {
    at: Mutex<At>,
    /// Other things plugged in. Listed before the board, so that code
    /// taking "the first one found" gets the wrong one.
    others: Mutex<Vec<Detected>>,
    calls: Mutex<Vec<String>>,
    /// Where each write went (the bootloader's location).
    written: Mutex<Vec<String>>,
    usb_refuses: AtomicBool,
    /// Writes fail like this.
    write_error: Mutex<Option<WriteError>>,
    /// Asked to restart in update mode, the board keeps running.
    ignores_restart: AtomicBool,
    /// Plugged in just as the board is asked to restart.
    arrives_on_restart: Mutex<Vec<Detected>>,
    /// What the board's bootloader says it is.
    boot_board: Mutex<Option<String>>,
    /// A write goes through, but the board keeps the key it had.
    key_not_applied: AtomicBool,
    /// After a write the board does not come back.
    stays_away: AtomicBool,
    /// Plugged in while the board is written.
    arrives_after_write: Mutex<Vec<Detected>>,
    /// The dev_id the board has (a provision changes it).
    board_dev_id: Mutex<Option<u64>>,
    flavor: Mutex<Option<Flavor>>,
    /// The firmware version the board runs (the bundled one is 0.2.0).
    version: Mutex<(u8, u8, u8)>,
    /// What the board says its Bluetooth link does (`None`: firmware too
    /// old to say).
    link: Mutex<Option<LinkState>>,
}

/// How often the fake's waits look again.
const FAKE_POLL: Duration = Duration::from_millis(5);

impl FakeUsb {
    fn new() -> Arc<Self> {
        Arc::new(FakeUsb {
            at: Mutex::new(At::Unplugged),
            others: Mutex::new(vec![]),
            calls: Mutex::new(vec![]),
            written: Mutex::new(vec![]),
            usb_refuses: AtomicBool::new(false),
            write_error: Mutex::new(None),
            ignores_restart: AtomicBool::new(false),
            arrives_on_restart: Mutex::new(vec![]),
            boot_board: Mutex::new(Some("nicenano".into())),
            key_not_applied: AtomicBool::new(false),
            stays_away: AtomicBool::new(false),
            arrives_after_write: Mutex::new(vec![]),
            board_dev_id: Mutex::new(None),
            flavor: Mutex::new(Some(Flavor::Release)),
            version: Mutex::new((0, 1, 0)),
            link: Mutex::new(None),
        })
    }
    fn info(&self) -> FwInfo {
        FwInfo {
            dev_id: *self.board_dev_id.lock().unwrap(),
            version: *self.version.lock().unwrap(),
            flavor: *self.flavor.lock().unwrap(),
            board: "nicenano".into(),
            last_reset: ResetInfo::default(),
        }
    }
    /// The board as a poll sees it now.
    fn board(&self) -> Option<Detected> {
        match *self.at.lock().unwrap() {
            At::Unplugged => None,
            At::Running => Some(Detected::Running { serial: Some("S".into()), info: Ok(self.info()) }),
            At::Bootloader => Some(Detected::Bootloader {
                kind: local::BootloaderKind::Uf2,
                location: "/fake".into(),
                board: self.boot_board.lock().unwrap().clone(),
                model: None,
                // A UF2 bootloader shows what is on the key page.
                key: match *self.board_dev_id.lock().unwrap() {
                    Some(id) => BootKey::Id(id),
                    None => BootKey::Blank,
                },
            }),
        }
    }
    /// The board is plugged in, running, with `dev_id` and `flavor`.
    fn plug_running(&self, dev_id: Option<u64>, flavor: Option<Flavor>) {
        *self.board_dev_id.lock().unwrap() = dev_id;
        *self.flavor.lock().unwrap() = flavor;
        *self.at.lock().unwrap() = At::Running;
    }
    fn plug_bootloader(&self) {
        *self.at.lock().unwrap() = At::Bootloader;
    }
    /// Something else is plugged in too.
    fn plug_other(&self, d: Detected) {
        self.others.lock().unwrap().push(d);
    }
    fn unplug(&self) {
        *self.at.lock().unwrap() = At::Unplugged;
        self.others.lock().unwrap().clear();
    }
    fn set_link(&self, l: Option<LinkState>) {
        *self.link.lock().unwrap() = l;
    }
    /// How many times the board was asked what its link does.
    fn link_asks(&self) -> usize {
        self.calls().iter().filter(|c| *c == "link-state").count()
    }
    fn fail_writes(&self, e: WriteError) {
        *self.write_error.lock().unwrap() = Some(e);
    }
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
    fn written(&self) -> Vec<String> {
        self.written.lock().unwrap().clone()
    }
    fn log(&self, c: &str) {
        self.calls.lock().unwrap().push(c.into());
    }
}

/// Another running receiver (not the fake board).
fn other_running(serial: &str, dev_id: Option<u64>, version: (u8, u8, u8)) -> Detected {
    Detected::Running {
        serial: Some(serial.into()),
        info: Ok(FwInfo { dev_id, version, flavor: Some(Flavor::Release), board: "nicenano".into(), last_reset: ResetInfo::default() }),
    }
}

/// Another board in its bootloader (not the fake board).
fn other_bootloader(location: &str, board: Option<&str>) -> Detected {
    Detected::Bootloader { kind: local::BootloaderKind::Uf2, location: location.into(), board: board.map(str::to_owned), model: None, key: BootKey::Unknown }
}

impl LocalUsb for FakeUsb {
    fn detect(&self) -> Vec<Detected> {
        let mut v = self.others.lock().unwrap().clone();
        v.extend(self.board());
        v
    }
    fn bundled(&self, _: &str) -> Option<BundledInfo> {
        Some(BundledInfo { version: Some((0, 2, 0)), flavor: Some(Flavor::Release) })
    }
    fn identify(&self, _: Option<&str>) -> Result<(), String> {
        self.log("identify");
        Ok(())
    }
    fn link_state(&self, serial: Option<&str>) -> Option<LinkState> {
        self.log("link-state");
        assert_eq!(serial, Some("S"), "asked of the board being paired");
        *self.link.lock().unwrap()
    }
    fn enter_bootloader_usb(&self, _: Option<&str>) -> Result<(), UsbBootloaderError> {
        self.log("usb-bootloader");
        if self.usb_refuses.load(Ordering::SeqCst) { Err(UsbBootloaderError::Refused) } else { Ok(()) }
    }
    fn wait_bootloader(&self, start: &Detected, board: &str, before: &[Detected], timeout: Duration) -> Result<Detected, NoBootloader> {
        self.log("wait-bootloader");
        // The request went over USB or over the mock Bluetooth link, which
        // the fake doesn't see: the board restarts when the wait starts.
        {
            let mut at = self.at.lock().unwrap();
            if *at == At::Running && !self.ignores_restart.load(Ordering::SeqCst) {
                *at = At::Bootloader;
            }
        }
        self.others.lock().unwrap().append(&mut self.arrives_on_restart.lock().unwrap());
        local::wait_new_bootloader(|| self.detect(), start, Some(board), before, timeout, FAKE_POLL)
    }
    fn write(&self, target: &Detected, _: &str, mode: &WriteMode, progress: &mut dyn FnMut(f32)) -> Result<(), WriteError> {
        self.log(match mode {
            WriteMode::Update => "write-update",
            WriteMode::Provision(_) => "write-provision",
            WriteMode::KeyOnly(_) => "write-key-only",
        });
        progress(0.5);
        if let Some(e) = self.write_error.lock().unwrap().clone() {
            return Err(e);
        }
        let Detected::Bootloader { location, .. } = target else { return Err(WriteError::NotStarted("not a bootloader".into())) };
        self.written.lock().unwrap().push(location.clone());
        if self.board().as_ref().is_some_and(|b| local::same_device(b, target)) {
            if let Some(k) = mode.key()
                && !self.key_not_applied.load(Ordering::SeqCst)
            {
                *self.board_dev_id.lock().unwrap() = Some(k.dev_id);
            }
            if !matches!(mode, WriteMode::KeyOnly(_)) {
                *self.flavor.lock().unwrap() = Some(Flavor::Release);
                *self.version.lock().unwrap() = (0, 2, 0);
            }
            *self.at.lock().unwrap() = if self.stays_away.load(Ordering::SeqCst) { At::Unplugged } else { At::Running };
        }
        self.others.lock().unwrap().append(&mut self.arrives_after_write.lock().unwrap());
        progress(1.);
        Ok(())
    }
    fn read_key(&self, target: &Detected, _: &str) -> Result<Option<KeyPage>, String> {
        self.log("read-key");
        if !self.board().as_ref().is_some_and(|b| local::same_device(b, target)) {
            return Err("not this board".into());
        }
        Ok(self.board_dev_id.lock().unwrap().map(|dev_id| KeyPage { dev_id, psk: BOARD_PSK }))
    }
    fn wait_running(&self, expect: &Expect, timeout: Duration) -> Result<Restarted, RestartError> {
        self.log("wait-running");
        local::wait_restarted(|| self.detect(), expect, timeout, FAKE_POLL)
    }
}

const OTHER: u64 = 0x5555_0000_0000_0001;
/// The key the fake board has, as its update mode shows it.
const BOARD_PSK: [u8; 32] = [0x77; 32];

fn local_rig(store: Arc<MemStore>, usb: Arc<FakeUsb>) -> Rig {
    rig_full(Arc::new(Granted), vec![], |_| {}, store, usb)
}

fn job_done(r: &Rig) -> Result<String, String> {
    let s = wait(&r.h, "job finished", |s| s.local_job.as_ref().is_some_and(|j| j.outcome.is_some()));
    s.local_job.unwrap().outcome.unwrap()
}

#[test]
fn blocks_control_only_when_local_receiver_is_the_target() {
    let usb = FakeUsb::new();
    let r = local_rig(MemStore::with(vec![bench1()]), usb.clone());
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    // A different receiver on this computer's USB does not block.
    usb.plug_running(Some(OTHER), Some(Flavor::Release));
    let s = wait(&r.h, "local seen", |s| s.local_device.is_some());
    assert!(!s.local_device.as_ref().unwrap().is_target);
    assert_eq!(s.local_device.as_ref().unwrap().kind, LocalKind::UnknownKey);
    assert!(s.control_blocked.is_none());
    r.h.send(UiCommand::Capture);
    wait(&r.h, "captured", |s| s.phase == Phase::Captured);
    r.h.send(UiCommand::Release);
    wait(&r.h, "released", |s| s.phase == Phase::Released);

    // The target itself plugged in here: button and hotkey refuse.
    usb.plug_running(Some(ID), Some(Flavor::Release));
    let s = wait(&r.h, "blocked", |s| s.control_blocked.is_some());
    assert!(s.local_device.as_ref().unwrap().is_target);
    assert_eq!(usb_view::ui_mode(&s), usb_view::UiMode::LocalReceiver, "the window shows the receiver view");
    r.h.send(UiCommand::Capture);
    wait(&r.h, "warning", |s| s.last_error.is_some());
    r.be.double_tap_ralt();
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(r.h.state().phase, Phase::Released);
    assert_eq!(r.be.grabs(), [true, false], "no new grab");

    // Unplugged: control works again.
    usb.unplug();
    let s = wait(&r.h, "unblocked", |s| s.control_blocked.is_none() && s.local_device.is_none());
    assert_eq!(usb_view::ui_mode(&s), usb_view::UiMode::Remote, "back to remote control");
    r.be.double_tap_ralt();
    wait(&r.h, "captured again", |s| s.phase == Phase::Captured);
}

#[test]
fn target_appearing_locally_force_releases() {
    let usb = FakeUsb::new();
    let r = local_rig(MemStore::with(vec![bench1()]), usb.clone());
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    r.h.send(UiCommand::Capture);
    wait(&r.h, "captured", |s| s.phase == Phase::Captured);
    usb.plug_running(Some(ID), Some(Flavor::Release));
    let s = wait(&r.h, "auto-released", |s| matches!(s.phase, Phase::AutoReleased { .. }));
    let Phase::AutoReleased { reason, .. } = &s.phase else { unreachable!() };
    assert!(reason.contains("plugged into this computer"), "{reason}");
    assert_eq!(copy::auto_release_text(reason, KeyPlatform::Other), *reason);
    wait_grabs(&r.be, &[true, false]);
}

#[test]
fn set_up_new_dongle_stores_key_first() {
    let store = MemStore::with(vec![bench1()]);
    let usb = FakeUsb::new();
    usb.plug_bootloader();
    let r = local_rig(store.clone(), usb.clone());
    let s = wait(&r.h, "new dongle", |s| s.local_device.as_ref().is_some_and(|d| matches!(d.kind, LocalKind::New(_))));
    assert_eq!(s.local_device.unwrap().default_name, "HIDCast");
    r.h.send(UiCommand::SetUpLocal { name: "Line 4".into(), layout: Layout::EnGb });
    let out = job_done(&r);
    assert_eq!(out.as_deref(), Ok("Done. Unplug it and plug it into the computer you want to control."));
    assert_eq!(usb.calls(), ["write-provision", "wait-running"], "already in the bootloader");
    let new = store.get("Line 4").expect("key stored");
    assert_eq!(new.layout, Layout::EnGb);
    assert_eq!(*usb.board_dev_id.lock().unwrap(), Some(new.dev_id), "the stored key is the one written");
    r.h.send(UiCommand::DismissLocalJob);
    wait(&r.h, "dismissed", |s| s.local_job.is_none());
}

/// A receiver from another computer, in update mode: its key is read and
/// saved here, the firmware is written without touching the key, and it
/// becomes the receiver to use.
#[test]
fn adopt_keeps_the_key_of_a_receiver_from_another_computer() {
    let store = MemStore::with(vec![bench1()]);
    let usb = FakeUsb::new();
    *usb.board_dev_id.lock().unwrap() = Some(OTHER);
    usb.plug_bootloader();
    let r = local_rig(store.clone(), usb.clone());
    let s = wait(&r.h, "from another computer", |s| s.local_device.as_ref().is_some_and(|d| d.kind == LocalKind::BootOther));
    assert_eq!(s.local_device.unwrap().default_name, "HIDCast");
    r.h.send(UiCommand::AdoptLocal { name: "Den".into(), layout: Layout::EnGb });
    assert_eq!(job_done(&r).as_deref(), Ok(local::ADOPTED));
    assert_eq!(usb.calls(), ["read-key", "write-update", "wait-running"]);
    let saved = store.get("Den").expect("key saved");
    assert_eq!((saved.dev_id, saved.psk, saved.layout), (OTHER, BOARD_PSK, Layout::EnGb));
    assert_eq!(*usb.board_dev_id.lock().unwrap(), Some(OTHER), "the receiver keeps its key");
    assert_eq!(store.get("bench-1").map(|k| (k.dev_id, k.psk)), Some((ID, PSK)), "the others are untouched");
    wait(&r.h, "Den selected", |s| s.target.as_deref() == Some("Den"));
}

/// One of this computer's receivers in update mode is recognised by the
/// key on it, and updated without a new one.
#[test]
fn own_receiver_in_update_mode_is_recognised() {
    let store = MemStore::with(vec![bench1()]);
    let usb = FakeUsb::new();
    *usb.board_dev_id.lock().unwrap() = Some(ID);
    usb.plug_bootloader();
    let r = local_rig(store.clone(), usb.clone());
    let s = wait(&r.h, "bench-1 in update mode", |s| s.local_device.as_ref().is_some_and(|d| d.kind == LocalKind::BootKnown));
    assert_eq!(s.local_device.unwrap().name.as_deref(), Some("bench-1"));
    r.h.send(UiCommand::UpdateLocal);
    assert_eq!(job_done(&r).as_deref(), Ok("Updated to 0.2.0 (release)."));
    assert_eq!(usb.calls(), ["write-update", "wait-running"]);
    assert_only_bench1(&store);
}

#[test]
fn adopt_saves_nothing_it_should_not() {
    let den = || ReceiverInfo { dev_id: OTHER, psk: BOARD_PSK, name: "Den".into(), ..Default::default() };
    let board = |id: Option<u64>| {
        let usb = FakeUsb::new();
        *usb.board_dev_id.lock().unwrap() = id;
        usb.plug_bootloader();
        usb
    };

    // A board with no key: nothing to keep, nothing written.
    let (store, usb) = (MemStore::with(vec![bench1()]), board(None));
    let e = run_job(&usb, &store, job_request(&usb, LocalJobKind::Adopt, None, "Den")).unwrap_err();
    assert_eq!(e, "This receiver has no key yet. Set it up instead.");
    assert_eq!(usb.calls(), ["read-key"]);
    assert_only_bench1(&store);

    // Its key is saved here already: it stays as it is, and the receiver
    // is updated.
    let (store, usb) = (MemStore::with(vec![bench1(), den()]), board(Some(OTHER)));
    assert_eq!(run_job(&usb, &store, job_request(&usb, LocalJobKind::Adopt, None, "Another name")).as_deref(), Ok(local::ADOPTED));
    assert_eq!(store.names(), ["bench-1", "Den"]);

    // Another key is saved here under its ID: neither is touched.
    let stale = ReceiverInfo { psk: [0x11; 32], ..den() };
    let (store, usb) = (MemStore::with(vec![stale]), board(Some(OTHER)));
    let e = run_job(&usb, &store, job_request(&usb, LocalJobKind::Adopt, None, "Den 2")).unwrap_err();
    assert!(e.starts_with("This computer has another key saved for this receiver, as “Den”."), "{e}");
    assert_eq!(usb.calls(), ["read-key"]);
    assert_eq!(store.get("Den").map(|k| k.psk), Some([0x11; 32]));

    // The firmware write never starts: the key was read from the receiver,
    // so it is good and stays.
    let (store, usb) = (MemStore::with(vec![bench1()]), board(Some(OTHER)));
    usb.fail_writes(WriteError::NotStarted("the drive is gone".into()));
    let e = run_job(&usb, &store, job_request(&usb, LocalJobKind::Adopt, None, "Den")).unwrap_err();
    assert!(e.starts_with("Its key is saved on this computer as “Den”, but its firmware wasn't updated: the drive is gone."), "{e}");
    assert_eq!(store.get("Den").map(|k| (k.dev_id, k.psk)), Some((OTHER, BOARD_PSK)));

    // No name: asked for before anything is read.
    let (store, usb) = (MemStore::with(vec![bench1()]), board(Some(OTHER)));
    let e = run_job(&usb, &store, job_request(&usb, LocalJobKind::Adopt, None, "  ")).unwrap_err();
    assert_eq!(e, "Give the receiver a name.");
    assert!(usb.calls().is_empty());
}

/// Setting up a dongle while another receiver is selected switches to the
/// new one: it is the one about to be plugged into the target.
#[test]
fn setup_selects_the_new_receiver() {
    let store = MemStore::with(vec![bench1()]);
    let usb = FakeUsb::new();
    let r = local_rig(store.clone(), usb.clone());
    wait(&r.h, "bench-1 selected", |s| s.target.as_deref() == Some("bench-1"));
    usb.plug_bootloader();
    wait(&r.h, "new dongle", |s| s.local_device.as_ref().is_some_and(|d| matches!(d.kind, LocalKind::New(_))));
    r.h.send(UiCommand::SetUpLocal { name: "Line 4".into(), layout: Layout::EnGb });
    assert!(job_done(&r).is_ok());
    let new = store.get("Line 4").expect("key stored");
    let s = wait(&r.h, "Line 4 selected", |s| s.target.as_deref() == Some("Line 4"));
    assert_eq!(s.target_dev_id, Some(new.dev_id));
    assert_eq!(s.receivers.iter().filter(|v| v.selected).map(|v| v.name.as_str()).collect::<Vec<_>>(), ["Line 4"]);
}

#[test]
fn only_new_needs_exactly_one() {
    let before: HashSet<u64> = [ID].into();
    assert_eq!(only_new(&before, &[bench1(), stale(1)]), Some(stale(1).dev_id));
    assert_eq!(only_new(&before, &[bench1()]), None, "nothing added");
    assert_eq!(only_new(&before, &[bench1(), stale(1), stale(2)]), None, "two added: can't tell");
}

#[test]
fn failed_setup_rolls_back_the_key() {
    let store = MemStore::with(vec![bench1()]);
    let usb = FakeUsb::new();
    usb.plug_bootloader();
    usb.fail_writes(WriteError::NotStarted("the update drive /fake is gone".into()));
    let r = local_rig(store.clone(), usb.clone());
    wait(&r.h, "new dongle", |s| s.local_device.is_some());
    r.h.send(UiCommand::SetUpLocal { name: "Line 4".into(), layout: Layout::EnUs });
    let e = job_done(&r).unwrap_err();
    assert_eq!(e, "Writing failed: the update drive /fake is gone");
    assert_eq!(store.names(), ["bench-1"], "nothing was sent: new key removed");
    assert_eq!(r.h.state().target.as_deref(), Some("bench-1"), "still the receiver it had");
}

#[test]
fn failed_replace_key_restores_the_old_key() {
    let store = MemStore::with(vec![bench1()]);
    let usb = FakeUsb::new();
    usb.plug_running(Some(ID), Some(Flavor::Dev));
    usb.fail_writes(WriteError::NotStarted("the update drive /fake is gone".into()));
    let r = local_rig(store.clone(), usb.clone());
    wait(&r.h, "known", |s| s.local_device.as_ref().is_some_and(|d| d.kind == LocalKind::Known));
    r.h.send(UiCommand::SetUpLocal { name: "bench-1".into(), layout: Layout::EnGb });
    job_done(&r).unwrap_err();
    let old = store.get("bench-1").expect("old key back under its name");
    assert_eq!((old.dev_id, old.psk), (ID, PSK));
    assert_eq!(store.names(), ["bench-1"], "nothing was sent: new key removed");

    // Now it works: the old key is replaced by a new one, same name.
    *usb.write_error.lock().unwrap() = None;
    usb.plug_running(Some(ID), Some(Flavor::Dev));
    r.h.send(UiCommand::DismissLocalJob);
    wait(&r.h, "known again", |s| s.local_job.is_none() && s.local_device.as_ref().is_some_and(|d| d.kind == LocalKind::Known));
    r.h.send(UiCommand::SetUpLocal { name: "bench-1".into(), layout: Layout::EnGb });
    job_done(&r).unwrap();
    let new = store.get("bench-1").unwrap();
    assert_ne!(new.dev_id, ID);
    assert_eq!(store.names().len(), 1);
}

#[test]
fn replace_key_on_current_firmware_writes_only_the_key() {
    let store = MemStore::with(vec![bench1()]);
    let usb = FakeUsb::new();
    *usb.version.lock().unwrap() = (0, 2, 0);
    usb.plug_running(Some(ID), Some(Flavor::Release));
    let r = local_rig(store.clone(), usb.clone());
    let s = wait(&r.h, "known", |s| s.local_device.as_ref().is_some_and(|d| d.kind == LocalKind::Known));
    assert!(!s.local_device.unwrap().update_recommended);
    r.h.send(UiCommand::SetUpLocal { name: "bench-1".into(), layout: Layout::EnGb });
    job_done(&r).unwrap();
    assert_eq!(usb.calls(), ["wait-bootloader", "write-key-only", "wait-running"]);
    let new = store.get("bench-1").unwrap();
    assert_ne!(new.dev_id, ID);
    assert_eq!(*usb.board_dev_id.lock().unwrap(), Some(new.dev_id));
}

#[test]
fn replace_key_on_outdated_firmware_writes_the_whole_image() {
    let usb = FakeUsb::new();
    usb.plug_running(Some(ID), Some(Flavor::Release));
    let r = local_rig(MemStore::with(vec![bench1()]), usb.clone());
    wait(&r.h, "known", |s| s.local_device.as_ref().is_some_and(|d| d.kind == LocalKind::Known));
    r.h.send(UiCommand::SetUpLocal { name: "bench-1".into(), layout: Layout::EnGb });
    job_done(&r).unwrap();
    assert_eq!(usb.calls(), ["wait-bootloader", "write-provision", "wait-running"], "0.1.0 runs, 0.2.0 bundled");
}

#[test]
fn update_uses_usb_for_dev_firmware() {
    let usb = FakeUsb::new();
    usb.plug_running(Some(ID), Some(Flavor::Dev));
    let r = local_rig(MemStore::with(vec![bench1()]), usb.clone());
    let s = wait(&r.h, "known", |s| s.local_device.is_some());
    assert_eq!(s.local_device.as_ref().unwrap().update_path, local::UpdatePath::Usb);
    assert!(s.local_device.unwrap().update_recommended);
    r.h.send(UiCommand::UpdateLocal);
    assert_eq!(job_done(&r).as_deref(), Ok("Updated to 0.2.0 (release)."));
    assert_eq!(usb.calls(), ["usb-bootloader", "wait-bootloader", "write-update", "wait-running"]);
    assert_eq!(r.mock.bootloader_requests(), 0);
}

/// A setup or update that went well says so for a moment and then goes by
/// itself, back to the receiver's view: nothing to click. One that failed
/// stays until it is dismissed.
#[test]
fn a_success_goes_by_itself_and_a_failure_waits() {
    let usb = FakeUsb::new();
    usb.plug_running(Some(ID), Some(Flavor::Dev));
    usb.fail_writes(WriteError::NotStarted("the update drive /fake is gone".into()));
    let r = rig_cfg(
        KeyPlatform::Other,
        Arc::new(Granted),
        vec![],
        |_| {},
        MemStore::with(vec![bench1()]),
        usb.clone(),
        Arc::new(NoAppStore),
        FakeSession::default(),
        |c| c.local_done_shown = Duration::from_millis(300),
    );
    wait(&r.h, "known", |s| s.local_device.as_ref().is_some_and(|d| d.kind == LocalKind::Known));

    r.h.send(UiCommand::UpdateLocal);
    job_done(&r).unwrap_err();
    usb.plug_running(Some(ID), Some(Flavor::Dev));
    std::thread::sleep(Duration::from_millis(900));
    let s = r.h.state();
    assert!(s.local_job.as_ref().is_some_and(|j| matches!(j.outcome, Some(Err(_)))), "a failure is not cleared: {:?}", s.local_job);
    r.h.send(UiCommand::DismissLocalJob);
    wait(&r.h, "dismissed", |s| s.local_job.is_none() && s.local_device.as_ref().is_some_and(|d| d.kind == LocalKind::Known));

    *usb.write_error.lock().unwrap() = None;
    r.h.send(UiCommand::UpdateLocal);
    let done = wait(&r.h, "job finished", |s| s.local_job.as_ref().is_some_and(|j| j.outcome.is_some()));
    assert_eq!(usb_view::heading(&done).map(|h| (h.title, h.ok)), Some(("Updated to 0.2.0 (release)".into(), true)));
    usb.plug_running(Some(ID), Some(Flavor::Release));
    let s = wait(&r.h, "back to the receiver", |s| s.local_job.is_none() && s.local_device.is_some());
    assert_eq!(usb_view::heading(&s).map(|h| h.title), Some("Ready to deploy".into()));
}

#[test]
fn finished_job_goes_when_the_dongle_is_unplugged() {
    let usb = FakeUsb::new();
    usb.plug_running(Some(ID), Some(Flavor::Dev));
    let r = local_rig(MemStore::with(vec![bench1()]), usb.clone());
    wait(&r.h, "known", |s| s.local_device.is_some());
    r.h.send(UiCommand::UpdateLocal);
    job_done(&r).unwrap();
    // Restarted and seen again: the result is still up, on the receiver view.
    usb.plug_running(Some(ID), Some(Flavor::Release));
    let s = wait(&r.h, "seen after", |s| s.local_job.as_ref().is_some_and(|j| j.seen_after));
    assert_eq!(s.local_job.as_ref().unwrap().device.as_deref(), Some(bench1().name.as_str()));
    assert_eq!(usb_view::ui_mode(&s), usb_view::UiMode::LocalReceiver);
    // Unplugged: the result goes, and the window returns to remote control.
    usb.unplug();
    let s = wait(&r.h, "cleared", |s| s.local_job.is_none() && s.local_device.is_none());
    assert_eq!(usb_view::ui_mode(&s), usb_view::UiMode::Remote);
}

#[test]
fn update_uses_bluetooth_for_release_firmware() {
    let usb = FakeUsb::new();
    usb.plug_running(Some(ID), Some(Flavor::Release));
    let r = local_rig(MemStore::with(vec![bench1()]), usb.clone());
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    wait(&r.h, "known", |s| s.local_device.is_some());
    r.h.send(UiCommand::UpdateLocal);
    job_done(&r).unwrap();
    assert_eq!(usb.calls(), ["wait-bootloader", "write-update", "wait-running"], "no USB request");
    assert_eq!(r.mock.bootloader_requests(), 1, "sealed EnterBootloader over the link");
    // Reconnects to the target afterwards.
    wait(&r.h, "reconnected", |s| s.link_up);
}

#[test]
fn update_falls_back_to_bluetooth_when_usb_refuses() {
    let usb = FakeUsb::new();
    usb.plug_running(Some(ID), None);
    usb.usb_refuses.store(true, Ordering::SeqCst);
    let r = local_rig(MemStore::with(vec![bench1()]), usb.clone());
    let s = wait(&r.h, "known", |s| s.local_device.is_some());
    assert_eq!(s.local_device.unwrap().update_path, local::UpdatePath::UsbThenBle);
    r.h.send(UiCommand::UpdateLocal);
    job_done(&r).unwrap();
    assert_eq!(usb.calls()[0], "usb-bootloader");
    assert_eq!(r.mock.bootloader_requests(), 1);
}

#[test]
fn update_without_a_way_in_asks_for_the_reset_pads() {
    // Release firmware, key set up on another computer.
    let usb = FakeUsb::new();
    usb.plug_running(Some(OTHER), Some(Flavor::Release));
    let r = local_rig(MemStore::with(vec![bench1()]), usb.clone());
    let s = wait(&r.h, "unknown", |s| s.local_device.is_some());
    assert_eq!(s.local_device.unwrap().update_path, local::UpdatePath::Manual);
    r.h.send(UiCommand::SetUpLocal { name: "x".into(), layout: Layout::EnUs });
    let e = job_done(&r).unwrap_err();
    assert_eq!(e, local::MANUAL_BOOTLOADER);
    assert!(usb.calls().is_empty());
}

// ------------------------------------------- more than one board plugged in ---

/// A job on the fake board as the panel would request it.
fn job_request(usb: &FakeUsb, kind: LocalJobKind, old: Option<ReceiverInfo>, name: &str) -> local::JobRequest {
    local::JobRequest {
        kind,
        start: usb.board().expect("the board is plugged in"),
        board: "nicenano".into(),
        old,
        name: name.into(),
        layout: Layout::EnGb,
        link_tweak: None,
        bootloader_timeout: Duration::from_millis(300),
        restart_timeout: Duration::from_millis(300),
    }
}

/// Run a job without a controller (what is plugged in can then differ from
/// what a panel poll saw).
fn run_job(usb: &Arc<FakeUsb>, store: &Arc<MemStore>, req: local::JobRequest) -> Result<String, String> {
    let ctx = local::JobCtx {
        usb: usb.clone(),
        store: store.clone(),
        radio: Arc::new(MockRadio(MockReceiver::new(ID, PSK))),
        progress: Arc::new(|_| {}),
    };
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(local::run_job(ctx, req))
}

/// The store holds exactly bench-1 with its original key.
fn assert_only_bench1(store: &MemStore) {
    assert_eq!(store.names(), ["bench-1"]);
    let k = store.get("bench-1").unwrap();
    assert_eq!((k.dev_id, k.psk), (ID, PSK));
}

#[test]
fn setup_is_refused_while_another_board_is_in_update_mode() {
    // The bystander is already in update mode when the receiver would be
    // asked to restart: its drive could be taken for the receiver's.
    let store = MemStore::with(vec![bench1()]);
    let usb = FakeUsb::new();
    usb.plug_other(other_bootloader("/other", Some("nicenano")));
    usb.plug_running(Some(ID), Some(Flavor::Dev));
    let r = local_rig(store.clone(), usb.clone());
    let s = wait(&r.h, "known", |s| s.local_device.as_ref().is_some_and(|d| d.kind == LocalKind::Known));
    let d = s.local_device.unwrap();
    assert_eq!(d.conflict, Some(local::Conflict::OtherBootloader { location: "/other".into() }));
    assert!(!d.can_write(), "the panel's buttons are off");

    for cmd in [UiCommand::SetUpLocal { name: "bench-1".into(), layout: Layout::EnGb }, UiCommand::UpdateLocal] {
        r.h.send(cmd);
        let s = wait(&r.h, "refused", |s| s.last_error.is_some());
        assert_eq!(s.last_error.as_deref(), Some("Another board in update mode is plugged in. Unplug it first, so only this one can be written."));
        assert!(s.local_job.is_none(), "no job started");
        r.h.send(UiCommand::ClearError);
        wait(&r.h, "dismissed", |s| s.last_error.is_none());
    }
    assert!(usb.calls().is_empty(), "the receiver was not even asked to restart: {:?}", usb.calls());
    assert!(usb.written().is_empty());
    assert_only_bench1(&store);
}

#[test]
fn job_refuses_a_bootloader_plugged_in_after_the_panel_looked() {
    let store = MemStore::with(vec![bench1()]);
    let usb = FakeUsb::new();
    usb.plug_running(Some(ID), Some(Flavor::Dev));
    let req = job_request(&usb, LocalJobKind::SetUp, Some(bench1()), "bench-1");
    // An unidentified drive counts too: it could be anything.
    for other in [other_bootloader("/other", Some("nicenano")), other_bootloader("/other", None)] {
        usb.others.lock().unwrap().clear();
        usb.plug_other(other);
        let e = run_job(&usb, &store, req.clone()).unwrap_err();
        assert!(e.starts_with("Another board in update mode is plugged in."), "{e}");
        assert!(usb.calls().is_empty(), "{:?}", usb.calls());
        assert!(usb.written().is_empty());
        assert_only_bench1(&store);
    }
}

#[test]
fn job_writes_the_bootloader_that_appears_not_one_of_another_board() {
    // A bootloader of a different board can't be taken for this receiver's:
    // it may stay plugged in, and it is not the one written.
    let store = MemStore::with(vec![bench1()]);
    let usb = FakeUsb::new();
    usb.plug_other(other_bootloader("/dev/ttyACM9", Some("pca10059")));
    usb.plug_running(Some(ID), Some(Flavor::Dev));
    let req = job_request(&usb, LocalJobKind::SetUp, Some(bench1()), "bench-1");
    run_job(&usb, &store, req).unwrap();
    assert_eq!(usb.written(), ["/fake"]);
    assert_eq!(store.names(), ["bench-1"]);
    assert_eq!(*usb.board_dev_id.lock().unwrap(), Some(store.get("bench-1").unwrap().dev_id));
}

#[test]
fn job_refuses_a_bootloader_that_is_not_recognisably_the_receiver() {
    let store = MemStore::with(vec![bench1()]);
    let usb = FakeUsb::new();
    usb.plug_running(Some(ID), Some(Flavor::Dev));
    *usb.boot_board.lock().unwrap() = None;
    let req = job_request(&usb, LocalJobKind::SetUp, Some(bench1()), "bench-1");
    let e = run_job(&usb, &store, req).unwrap_err();
    assert!(e.contains("isn't recognised as this receiver"), "{e}");
    assert!(usb.written().is_empty());
    assert_only_bench1(&store);

    // And one that never shows up.
    *usb.boot_board.lock().unwrap() = Some("nicenano".into());
    usb.plug_running(Some(ID), Some(Flavor::Dev));
    usb.ignores_restart.store(true, Ordering::SeqCst);
    let req = job_request(&usb, LocalJobKind::SetUp, Some(bench1()), "bench-1");
    let e = run_job(&usb, &store, req).unwrap_err();
    assert_eq!(e, format!("The receiver didn't reach update mode. {}", local::MANUAL_BOOTLOADER));
    assert!(usb.written().is_empty());
    assert_only_bench1(&store);
}

#[test]
fn job_does_not_write_another_board_that_enters_update_mode_instead() {
    // The receiver does not restart (the request was lost), and just then a
    // second board of the same kind shows up in update mode.
    let store = MemStore::with(vec![bench1()]);
    let usb = FakeUsb::new();
    usb.plug_running(Some(ID), Some(Flavor::Dev));
    usb.ignores_restart.store(true, Ordering::SeqCst);
    usb.arrives_on_restart.lock().unwrap().push(other_bootloader("/other", Some("nicenano")));
    let req = job_request(&usb, LocalJobKind::SetUp, Some(bench1()), "bench-1");
    let e = run_job(&usb, &store, req).unwrap_err();
    assert!(e.starts_with("The receiver didn't reach update mode."), "{e}");
    assert_eq!(usb.calls(), ["usb-bootloader", "wait-bootloader"]);
    assert!(usb.written().is_empty(), "the other board must not get this receiver's key");
    assert_only_bench1(&store);
}

#[test]
fn job_refuses_a_receiver_that_is_gone() {
    // Asking over Bluetooth is only safe while the receiver is on this
    // computer's USB.
    let store = MemStore::with(vec![bench1()]);
    let usb = FakeUsb::new();
    usb.plug_running(Some(ID), Some(Flavor::Release));
    let req = job_request(&usb, LocalJobKind::Update, Some(bench1()), "");
    usb.unplug();
    assert_eq!(run_job(&usb, &store, req).unwrap_err(), "That receiver is gone. Plug it in again.");
    assert!(usb.calls().is_empty());
}

#[test]
fn setup_verifies_the_selected_receiver_not_a_bystander() {
    // Another receiver is running the whole time, and is found first.
    let store = MemStore::with(vec![bench1()]);
    let usb = FakeUsb::new();
    usb.plug_other(other_running("B", Some(OTHER), (9, 9, 9)));
    usb.plug_running(Some(ID), Some(Flavor::Dev));
    let r = local_rig(store.clone(), usb.clone());
    let s = wait(&r.h, "known", |s| s.local_device.as_ref().is_some_and(|d| d.kind == LocalKind::Known));
    let d = s.local_device.unwrap();
    assert_eq!((d.others, &d.conflict), (1, &None), "a running receiver with its own serial is no obstacle");
    r.h.send(UiCommand::SetUpLocal { name: "bench-1".into(), layout: Layout::EnGb });
    assert_eq!(job_done(&r).as_deref(), Ok("Done. Unplug it and plug it into the computer you want to control."));
    assert_eq!(usb.written(), ["/fake"], "only the selected receiver was written");
    let new = store.get("bench-1").expect("the new key is kept");
    assert_ne!(new.dev_id, ID);
    assert_eq!(*usb.board_dev_id.lock().unwrap(), Some(new.dev_id));
    assert_eq!(store.names(), ["bench-1"], "the replaced key is gone once the new one is verified");
}

#[test]
fn update_reports_the_selected_receiver_not_a_bystander() {
    let usb = FakeUsb::new();
    usb.plug_other(other_running("B", Some(OTHER), (9, 9, 9)));
    usb.plug_running(Some(ID), Some(Flavor::Dev));
    let r = local_rig(MemStore::with(vec![bench1()]), usb.clone());
    wait(&r.h, "known", |s| s.local_device.as_ref().is_some_and(|d| d.kind == LocalKind::Known));
    r.h.send(UiCommand::UpdateLocal);
    assert_eq!(job_done(&r).as_deref(), Ok("Updated to 0.2.0 (release)."), "not the bystander's 9.9.9");
    assert_eq!(usb.written(), ["/fake"]);
}

#[test]
fn update_is_no_success_when_only_a_bystander_runs_afterwards() {
    let usb = FakeUsb::new();
    usb.plug_other(other_running("B", Some(OTHER), (9, 9, 9)));
    usb.plug_running(Some(ID), Some(Flavor::Dev));
    usb.stays_away.store(true, Ordering::SeqCst);
    let store = MemStore::with(vec![bench1()]);
    let r = local_rig(store.clone(), usb.clone());
    wait(&r.h, "known", |s| s.local_device.as_ref().is_some_and(|d| d.kind == LocalKind::Known));
    r.h.send(UiCommand::UpdateLocal);
    let e = job_done(&r).unwrap_err();
    assert_eq!(
        e,
        "The receiver was written, but it didn't come back in time, so the result couldn't be checked. Unplug it and plug it in again."
    );
    assert_only_bench1(&store);
}

#[test]
fn unchecked_restart_keeps_the_new_key_and_the_old_one() {
    // The write went through, but the receiver was not seen again: it may
    // hold either key.
    let store = MemStore::with(vec![bench1()]);
    let usb = FakeUsb::new();
    usb.plug_other(other_running("B", Some(OTHER), (9, 9, 9)));
    usb.plug_running(Some(ID), Some(Flavor::Dev));
    usb.stays_away.store(true, Ordering::SeqCst);
    let r = local_rig(store.clone(), usb.clone());
    wait(&r.h, "known", |s| s.local_device.as_ref().is_some_and(|d| d.kind == LocalKind::Known));
    r.h.send(UiCommand::SetUpLocal { name: "bench-1".into(), layout: Layout::EnGb });
    let e = job_done(&r).unwrap_err();
    assert!(e.starts_with("The receiver was written, but it didn't come back in time"), "{e}");
    assert!(
        e.ends_with("Both keys stay saved, in case the receiver has either: the new one as “bench-1”, the old one as “bench-1 (previous key)”."),
        "{e}"
    );
    let new = store.get("bench-1").expect("new key kept");
    assert_eq!(Some(new.dev_id), *usb.board_dev_id.lock().unwrap(), "it is the key the board got");
    let old = store.get("bench-1 (previous key)").expect("old key kept");
    assert_eq!((old.dev_id, old.psk), (ID, PSK));
    assert_eq!(store.names().len(), 2);
}

#[test]
fn interrupted_write_keeps_the_new_key_and_the_old_one() {
    // A write that failed after data was sent (a DFU bootloader refusing
    // the last step, a drive pulled half-way) leaves the board unknown.
    let refused = "Nordic DFU: Execute failed: extended error 0x0b: verification failed (0x0c)";
    let store = MemStore::with(vec![bench1()]);
    let usb = FakeUsb::new();
    usb.plug_running(Some(ID), Some(Flavor::Dev));
    usb.fail_writes(WriteError::Interrupted(refused.into()));
    let req = job_request(&usb, LocalJobKind::SetUp, Some(bench1()), "bench-1");
    let e = run_job(&usb, &store, req).unwrap_err();
    assert_eq!(
        e,
        format!(
            "Writing failed: {refused}. Part of it may have reached the receiver. Both keys stay saved, in case the receiver \
             has either: the new one as “bench-1”, the old one as “bench-1 (previous key)”."
        )
    );
    assert_ne!(store.get("bench-1").unwrap().dev_id, ID);
    assert_eq!(store.get("bench-1 (previous key)").map(|k| (k.dev_id, k.psk)), Some((ID, PSK)));

    // A new dongle: there is no old key, and the new one stays.
    let store = MemStore::with(vec![bench1()]);
    usb.plug_bootloader();
    let req = job_request(&usb, LocalJobKind::SetUp, None, "Line 4");
    let e = run_job(&usb, &store, req).unwrap_err();
    assert!(e.ends_with("The new key stays saved as “Line 4”, in case the receiver has it."), "{e}");
    assert_eq!(store.names(), ["bench-1", "Line 4"]);
}

#[test]
fn receiver_back_without_the_new_key_drops_it() {
    // The receiver itself (same serial) reports its old key: the new one is
    // certainly not on it.
    let store = MemStore::with(vec![bench1()]);
    let usb = FakeUsb::new();
    usb.plug_other(other_running("B", Some(OTHER), (9, 9, 9)));
    usb.plug_running(Some(ID), Some(Flavor::Dev));
    usb.key_not_applied.store(true, Ordering::SeqCst);
    let req = job_request(&usb, LocalJobKind::SetUp, Some(bench1()), "bench-1");
    assert_eq!(run_job(&usb, &store, req).unwrap_err(), "The receiver restarted without the new key. Try again.");
    assert_only_bench1(&store);
}

#[test]
fn another_receiver_showing_up_after_setup_does_not_cost_the_key() {
    // A new dongle (no serial to go by) is written and stays away; someone
    // plugs in a different receiver meanwhile. It is not proof of anything.
    let store = MemStore::with(vec![bench1()]);
    let usb = FakeUsb::new();
    usb.plug_bootloader();
    usb.stays_away.store(true, Ordering::SeqCst);
    usb.arrives_after_write.lock().unwrap().push(other_running("X", Some(OTHER), (0, 2, 0)));
    let req = job_request(&usb, LocalJobKind::SetUp, None, "Line 4");
    let e = run_job(&usb, &store, req).unwrap_err();
    assert_eq!(
        e,
        "A receiver started after the write, but it doesn't have the key that was written. If it is this receiver, set it up again. \
         The new key stays saved as “Line 4”, in case the receiver has it."
    );
    assert_eq!(Some(store.get("Line 4").expect("new key kept").dev_id), *usb.board_dev_id.lock().unwrap());

    // With a receiver that was already running before the write, the new
    // dongle is still the one that is verified.
    let store = MemStore::with(vec![bench1()]);
    let usb = FakeUsb::new();
    usb.plug_other(other_running("B", Some(OTHER), (9, 9, 9)));
    usb.plug_bootloader();
    let req = job_request(&usb, LocalJobKind::SetUp, None, "Line 4");
    run_job(&usb, &store, req).unwrap();
    assert_eq!(Some(store.get("Line 4").unwrap().dev_id), *usb.board_dev_id.lock().unwrap());
}

#[test]
fn a_parked_name_that_is_taken_gets_a_number() {
    // Left over from an earlier setup whose outcome stayed unknown.
    let mut left = bench1();
    left.dev_id = OTHER;
    left.name = "bench-1 (previous key)".into();
    let store = MemStore::with(vec![bench1(), left]);
    let usb = FakeUsb::new();
    usb.plug_running(Some(ID), Some(Flavor::Dev));
    usb.stays_away.store(true, Ordering::SeqCst);
    let req = job_request(&usb, LocalJobKind::SetUp, Some(bench1()), "bench-1");
    run_job(&usb, &store, req).unwrap_err();
    assert_eq!(store.get("bench-1 (previous key 2)").map(|k| k.dev_id), Some(ID));
    assert_eq!(store.get("bench-1 (previous key)").map(|k| k.dev_id), Some(OTHER));
    assert_eq!(store.names().len(), 3);
}

#[test]
fn rename_layout_forget_and_identify() {
    let store = MemStore::with(vec![bench1()]);
    let usb = FakeUsb::new();
    usb.plug_running(Some(ID), Some(Flavor::Release));
    let r = local_rig(store.clone(), usb.clone());
    wait(&r.h, "known", |s| s.local_device.as_ref().is_some_and(|d| d.kind == LocalKind::Known));
    r.h.send(UiCommand::RenameLocal("Press 2".into()));
    wait(&r.h, "renamed", |s| s.local_device.as_ref().is_some_and(|d| d.name.as_deref() == Some("Press 2")));
    r.h.send(UiCommand::SetLocalLayout(Layout::EnGbMac));
    wait(&r.h, "layout", |s| s.local_device.as_ref().is_some_and(|d| d.layout == Some(Layout::EnGbMac)));
    r.h.send(UiCommand::IdentifyLocal);
    let end = Instant::now() + Duration::from_secs(2);
    while !usb.calls().contains(&"identify".to_string()) {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(5));
    }
    r.h.send(UiCommand::ForgetLocal);
    let s = wait(&r.h, "forgotten", |s| s.local_device.as_ref().is_some_and(|d| d.kind == LocalKind::UnknownKey));
    assert!(store.names().is_empty());
    assert_eq!(s.phase, Phase::NoReceivers);
}

#[test]
fn key_store_switching() {
    let store = MemStore::with(vec![bench1()]);
    let r = local_rig(store.clone(), FakeUsb::new());
    let s = wait(&r.h, "released", |s| s.phase == Phase::Released);
    assert_eq!(s.key_store.backend, Some(KeyBackend::File));
    r.h.send(UiCommand::SetKeyStore(KeyBackend::Keychain));
    wait(&r.h, "keychain", |s| s.key_store.backend == Some(KeyBackend::Keychain) && !s.key_store.busy);
    store.fail_switch.store(true, Ordering::SeqCst);
    r.h.send(UiCommand::SetKeyStore(KeyBackend::File));
    let s = wait(&r.h, "error", |s| s.last_error.is_some() && !s.key_store.busy);
    assert_eq!(s.key_store.backend, Some(KeyBackend::Keychain), "unchanged on failure");
    assert!(s.last_error.unwrap().contains("keychain locked"));
}

/// A key backup's outcome goes to the settings, next to its buttons, and
/// not to the window's error line; its password never shows in a log.
#[test]
fn key_backup_reports_where_it_was_started() {
    let r = local_rig(MemStore::with(vec![bench1()]), FakeUsb::new());
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    let cmd = UiCommand::ImportKeys { path: "keys.hidcastkeys".into(), password: Password("hunter22222".into()) };
    assert!(!format!("{cmd:?}").contains("hunter"), "{cmd:?}");
    r.h.send(cmd);
    let s = wait(&r.h, "result", |s| s.key_store.backup_result.is_some());
    assert!(!s.key_store.backup_busy);
    // This test's receiver list can't be written to.
    assert_eq!(s.key_store.backup_result, Some(Err("Not loaded: the receiver list is read-only here.".into())));
    assert_eq!(s.last_error, None);
    r.h.send(UiCommand::ExportKeys { path: "keys.hidcastkeys".into(), password: Password("hunter22222".into()) });
    let s = wait(&r.h, "second result", |s| matches!(&s.key_store.backup_result, Some(Err(e)) if e.starts_with("Not saved")));
    assert!(!s.key_store.backup_busy);
}

/// "Pair a phone": the invite opens to the receiver's own key and name,
/// never shows in a log, and goes when the dialog closes.
#[test]
fn pairing_a_phone_makes_an_invite_for_the_saved_key() {
    let r = rig();
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    r.h.send(UiCommand::PairPhone(ID));
    let s = wait(&r.h, "invite", |s| s.pairing.is_some());
    let p = s.pairing.clone().unwrap();
    assert_eq!((p.dev_id, p.name.as_str()), (ID, "bench-1"));
    let invite = p.invite.expect("an invite").0;
    let got = hidcast_core::pairing::open_invite(&invite).unwrap();
    assert_eq!((got.dev_id, got.psk, got.name.as_str()), (ID, PSK, "bench-1"));
    assert!(!format!("{s:?}").contains(&invite), "an invite in a log");
    r.h.send(UiCommand::EndPairing);
    wait(&r.h, "gone", |s| s.pairing.is_none());
    // A receiver that isn't saved here: an error, no dialog left waiting.
    r.h.send(UiCommand::PairPhone(ID + 1));
    let s = wait(&r.h, "refused", |s| s.last_error.is_some());
    assert_eq!(s.pairing, None);
}

/// A receiver takes one connection at a time, so while the invite is on the
/// screen this computer keeps off it: the phone can connect as soon as it
/// has scanned. Closing the dialog connects again.
#[test]
fn pairing_lets_go_of_the_receiver_until_the_dialog_closes() {
    let r = rig();
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    assert!(r.mock.is_connected());
    let before = copy::AlertView::of(&r.h.state());
    r.h.send(UiCommand::PairPhone(ID));
    let s = wait(&r.h, "let go", |s| s.pairing.as_ref().is_some_and(|p| p.link_paused) && !s.link_up);
    assert!(!s.pairing.as_ref().unwrap().connected);
    assert_eq!(copy::pill_alert(&before, &copy::AlertView::of(&s)), None, "asked for: not a lost connection");
    let end = Instant::now() + Duration::from_secs(5);
    while r.mock.is_connected() {
        assert!(Instant::now() < end, "still connected to the receiver");
        std::thread::sleep(Duration::from_millis(5));
    }
    // It stays away for as long as the dialog is open, and that is not a
    // receiver that can't be found (`search_long_after` is 400 ms here).
    let connects = r.mock.connects();
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(r.mock.connects(), connects, "connected again while the invite is shown");
    let s = r.h.state();
    assert!(!s.link_up && !s.search_long, "{s:#?}");
    assert_eq!(s.last_error, None);

    r.h.send(UiCommand::EndPairing);
    let s = wait(&r.h, "connected again", |s| s.pairing.is_none() && s.link_up);
    assert_eq!(s.phase, Phase::Released);
    assert!(!s.search_long);
    assert!(r.mock.connects() > connects);
}

/// Of two saved receivers, an invite for the one that is not in use leaves
/// the link to the other alone.
#[test]
fn pairing_another_receiver_keeps_the_link() {
    let other = ReceiverInfo { dev_id: OTHER, psk: [9; 32], name: "bench-2".into(), ..Default::default() };
    let r = rig_full(Arc::new(Granted), vec![], |_| {}, Arc::new(Fixed(vec![bench1(), other])), Arc::new(local::NoLocalUsb));
    wait(&r.h, "released", |s| s.phase == Phase::Released && s.target_dev_id == Some(ID));
    let connects = r.mock.connects();
    r.h.send(UiCommand::PairPhone(OTHER));
    let s = wait(&r.h, "invite", |s| s.pairing.is_some());
    assert!(!s.pairing.as_ref().unwrap().link_paused);
    std::thread::sleep(Duration::from_millis(100));
    r.h.send(UiCommand::EndPairing);
    let s = wait(&r.h, "gone", |s| s.pairing.is_none());
    assert!(s.link_up);
    assert_eq!(r.mock.connects(), connects, "the link was never touched");
}

/// The receiver plugged into this computer says what its link does. Once it
/// has been seen with nothing connected, a session on it is the phone's:
/// the dialog says so, and the QR code (the key) goes off the screen.
#[test]
fn a_phone_connecting_shows_in_the_pairing_dialog() {
    let usb = FakeUsb::new();
    usb.plug_running(Some(ID), Some(Flavor::Release));
    // This computer's own session, as the receiver still reports it for a
    // moment after the link is dropped.
    usb.set_link(Some(LinkState::SessionActive));
    let r = rig_cfg(
        KeyPlatform::Other,
        Arc::new(Granted),
        vec![],
        |_| {},
        MemStore::with(vec![bench1()]),
        usb.clone(),
        Arc::new(NoAppStore),
        FakeSession::default(),
        |c| c.pair_poll = Duration::from_millis(10),
    );
    wait(&r.h, "known and connected", |s| s.link_up && s.local_device.as_ref().is_some_and(|d| d.kind == LocalKind::Known));
    assert_eq!(usb.link_asks(), 0, "nothing is asked while no invite is shown");
    r.h.send(UiCommand::PairPhone(ID));
    wait(&r.h, "invite", |s| s.pairing.as_ref().is_some_and(|p| p.link_paused));
    let asked = |n: usize| {
        let end = Instant::now() + Duration::from_secs(5);
        while usb.link_asks() < n {
            assert!(Instant::now() < end, "the receiver was not asked");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    // A session before the receiver was ever free is not a phone.
    asked(3);
    let s = r.h.state();
    assert!(!s.pairing.as_ref().unwrap().connected, "this computer's own session taken for a phone");
    assert!(s.pairing.as_ref().unwrap().invite.is_some());
    // Free, then something connects without the key yet: still not it.
    usb.set_link(Some(LinkState::Advertising));
    asked(usb.link_asks() + 2);
    usb.set_link(Some(LinkState::Connected));
    asked(usb.link_asks() + 2);
    assert!(!r.h.state().pairing.unwrap().connected);
    // The phone's session.
    usb.set_link(Some(LinkState::SessionActive));
    let s = wait(&r.h, "phone connected", |s| s.pairing.as_ref().is_some_and(|p| p.connected));
    let p = s.pairing.unwrap();
    assert_eq!(p.invite, None, "the key is off the screen");
    assert_eq!(p.name, "bench-1");
    // Nothing more to find out.
    let n = usb.link_asks();
    std::thread::sleep(Duration::from_millis(80));
    assert!(usb.link_asks() <= n + 1, "still asking after the phone connected");
    r.h.send(UiCommand::EndPairing);
    wait(&r.h, "closed", |s| s.pairing.is_none());
}

/// Firmware that does not implement `GET_LINK` cannot report its link state:
/// it is asked a few times, then left alone, and the dialog just shows the QR code.
#[test]
fn pairing_with_old_firmware_stops_asking() {
    let usb = FakeUsb::new();
    usb.plug_running(Some(ID), Some(Flavor::Release));
    let r = rig_cfg(
        KeyPlatform::Other,
        Arc::new(Granted),
        vec![],
        |_| {},
        MemStore::with(vec![bench1()]),
        usb.clone(),
        Arc::new(NoAppStore),
        FakeSession::default(),
        |c| c.pair_poll = Duration::from_millis(5),
    );
    wait(&r.h, "known", |s| s.local_device.as_ref().is_some_and(|d| d.kind == LocalKind::Known));
    r.h.send(UiCommand::PairPhone(ID));
    wait(&r.h, "invite", |s| s.pairing.is_some());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(usb.link_asks(), 4);
    let p = r.h.state().pairing.unwrap();
    assert!(!p.connected && p.invite.is_some());
}

/// A setup or update owns the link and may change the key: no invite then.
#[test]
fn no_pairing_during_a_receiver_update() {
    let usb = FakeUsb::new();
    usb.plug_running(Some(ID), Some(Flavor::Dev));
    usb.ignores_restart.store(true, Ordering::SeqCst);
    let r = local_rig(MemStore::with(vec![bench1()]), usb.clone());
    wait(&r.h, "known", |s| s.local_device.as_ref().is_some_and(|d| d.kind == LocalKind::Known));
    r.h.send(UiCommand::UpdateLocal);
    wait(&r.h, "updating", |s| s.local_job.as_ref().is_some_and(|j| j.running()));
    r.h.send(UiCommand::PairPhone(ID));
    let s = wait(&r.h, "refused", |s| s.last_error.is_some() || s.pairing.is_some());
    assert_eq!(s.pairing, None);
    assert!(s.last_error.unwrap().contains("setup or update"));
}

#[test]
fn searching_turns_into_not_found() {
    let r = rig_with(Arc::new(Granted), vec![], |m| m.fail_next_connects(1000));
    let s = wait(&r.h, "searching", |s| s.phase == Phase::Searching);
    assert!(s.searching_since.is_some());
    let s = wait(&r.h, "long", |s| s.search_long);
    assert_eq!(copy::hero_heading(&s).0, "Receiver not found");
}

// ---------------------------------------------------------------- target OS ---

/// A Mac controlling a receiver whose target reports `os`.
fn mac_rig(os: Option<TargetOs>, macros: Vec<MacroEntry>) -> (Rig, Arc<MemStore>) {
    let store = MemStore::with(vec![bench1()]);
    let r = rig_on(
        KeyPlatform::Mac,
        Arc::new(Granted),
        macros,
        move |m| m.set_target_os(os),
        store.clone(),
        Arc::new(local::NoLocalUsb),
    );
    (r, store)
}

/// Wait until the target has seen a keyboard report matching `pred`.
fn until_kb(r: &Rig, what: &str, pred: impl Fn(&hidcast_proto::hid::KeyboardReport) -> bool) {
    let end = Instant::now() + Duration::from_secs(3);
    while !keyboards(&r.mock).iter().any(&pred) {
        assert!(Instant::now() < end, "{what}: {:?}", keyboards(&r.mock));
        std::thread::sleep(Duration::from_millis(5));
    }
}

const KEY_C: u8 = 0x06;

#[test]
fn effective_os_follows_detection_and_settings() {
    let (r, store) = mac_rig(Some(TargetOs::Windows), vec![]);
    let s = wait(&r.h, "Windows detected", |s| s.target_os == Some(TargetOs::Windows));
    assert_eq!(s.effective_os, TargetOs::Windows);
    // Set to Mac by the user: that wins over what was detected.
    r.h.send(UiCommand::SetTargetOs { dev_id: ID, os: Some(TargetOs::MacOs) });
    let s = wait(&r.h, "override", |s| s.effective_os == TargetOs::MacOs);
    assert_eq!((s.os_override, s.target_os), (Some(TargetOs::MacOs), Some(TargetOs::Windows)));
    assert_eq!(store.get("bench-1").unwrap().os_override, Some(TargetOs::MacOs));
    // Back to automatic.
    r.h.send(UiCommand::SetTargetOs { dev_id: ID, os: None });
    wait(&r.h, "auto again", |s| s.os_override.is_none() && s.effective_os == TargetOs::Windows);
    // A disconnect forgets the detected OS.
    r.mock.fail_next_connects(1000);
    r.mock.drop_link();
    let s = wait(&r.h, "disconnected", |s| !s.link_up);
    assert_eq!((s.target_os, s.effective_os), (None, TargetOs::Unknown));
}

#[test]
fn old_firmware_or_unknown_os_means_windows_keys() {
    let (r, _) = mac_rig(None, vec![]);
    let s = wait(&r.h, "released", |s| s.phase == Phase::Released);
    assert_eq!((s.target_os, s.effective_os), (None, TargetOs::Unknown));
}

/// Keys go to the target as they are pressed, whatever the two computers
/// are: ⌘ on a Mac is the Windows key on a PC, and Ctrl is Ctrl.
#[test]
fn typed_keys_reach_the_target_unchanged() {
    let (r, _) = mac_rig(Some(TargetOs::Windows), vec![]);
    wait(&r.h, "connected", |s| s.link_up && s.effective_os == TargetOs::Windows);
    r.be.double_tap_ralt();
    wait(&r.h, "captured", |s| s.phase == Phase::Captured);
    r.mock.clear_log();
    r.be.key(usage::LEFT_GUI, true);
    r.be.key(KEY_C, true);
    until_kb(&r, "⌘C", |k| k.modifiers == modifier::LEFT_GUI && k.keys[0] == KEY_C);
    r.be.key(KEY_C, false);
    r.be.key(usage::LEFT_GUI, false);
    until_kb(&r, "released", |k| k.is_empty());
    r.be.key(usage::LEFT_CTRL, true);
    r.be.key(KEY_C, true);
    until_kb(&r, "Ctrl+C", |k| k.modifiers == modifier::LEFT_CTRL && k.keys[0] == KEY_C);
    r.be.key(KEY_C, false);
    r.be.key(usage::LEFT_CTRL, false);

    // The command layer's Del is Ctrl+Alt+Del on Windows.
    r.mock.clear_log();
    r.be.double_tap_ralt();
    wait(&r.h, "command layer", |s| s.phase == Phase::CommandLayer);
    r.be.tap(usage::DELETE);
    until_kb(&r, "Ctrl+Alt+Del", |k| {
        k.modifiers == modifier::LEFT_CTRL | modifier::LEFT_ALT && k.keys[0] == usage::DELETE
    });
}

#[test]
fn mac_target_command_layer_and_os_scoped_macros() {
    let macros = vec![
        MacroEntry::test("win-only", Some(1), false, &["Win+R"], 0).only_on(&[TargetOs::Windows]),
        MacroEntry::test("mac-only", Some(1), false, &["Cmd+Space"], 0).only_on(&[TargetOs::MacOs]),
        MacroEntry::test("any", None, false, &["F5"], 0),
    ];
    let (r, _) = mac_rig(Some(TargetOs::MacOs), macros);
    let s = wait(&r.h, "Mac detected", |s| s.effective_os == TargetOs::MacOs && s.link_up);
    let names = |s: &UiState| s.macros.iter().map(|m| m.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&s), ["mac-only", "any"]);
    // Not offered, so not runnable by name either.
    r.h.send(UiCommand::RunMacro("win-only".into()));
    wait(&r.h, "refused", |s| s.last_error.as_deref().is_some_and(|e| e.contains("win-only")));

    // Del on a Mac target opens Force Quit (⌥⌘Esc); L locks with ⌃⌘Q.
    r.be.double_tap_ralt();
    wait(&r.h, "captured", |s| s.phase == Phase::Captured);
    r.mock.clear_log();
    r.be.double_tap_ralt();
    wait(&r.h, "command layer", |s| s.phase == Phase::CommandLayer);
    r.be.tap(usage::DELETE);
    until_kb(&r, "Force Quit", |k| k.modifiers == modifier::LEFT_ALT | modifier::LEFT_GUI && k.keys[0] == usage::ESCAPE);
    assert!(keyboards(&r.mock).iter().all(|k| k.keys[0] != usage::DELETE));
    r.be.double_tap_ralt();
    wait(&r.h, "command layer", |s| s.phase == Phase::CommandLayer);
    r.be.tap(0x0F);
    until_kb(&r, "Lock", |k| k.modifiers == modifier::LEFT_CTRL | modifier::LEFT_GUI && k.keys[0] == 0x14);

    // Override to Windows: the Windows macros come back.
    r.h.send(UiCommand::SetTargetOs { dev_id: ID, os: Some(TargetOs::Windows) });
    let s = wait(&r.h, "Windows macros", |s| s.effective_os == TargetOs::Windows);
    assert_eq!(names(&s), ["win-only", "any"]);
}

// ------------------------------------------------------------- type text ---

fn type_text(r: &Rig, text: &str, options: typing::TypeOptions, skip: bool) {
    r.h.send(UiCommand::TypeText { text: text.into(), options, skip_unsupported: skip });
}

fn presses(m: &MockReceiver) -> Vec<hidcast_proto::hid::KeyboardReport> {
    keyboards(m).into_iter().filter(|k| k.keys[0] != 0).collect()
}

/// Normal speed: the first progress report (after a chunk of 64) comes
/// within a couple of seconds even with Windows' coarse sleeps.
const STEADY: typing::TypeOptions = typing::TypeOptions { speed: typing::Speed::Normal, skip_blank_lines: false, line_wait_ms: 0 };

#[test]
fn typing_reports_progress_and_stops_mid_text() {
    let r = rig();
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    let text = "a".repeat(3000);
    type_text(&r, &text, STEADY, false);
    let s = wait(&r.h, "typing", |s| s.typing.as_ref().is_some_and(|t| t.done >= typing::CHUNK));
    assert_eq!(s.typing.as_ref().unwrap().total, 3000);
    assert!(s.macro_progress.is_none(), "typing has its own progress");
    r.h.send(UiCommand::CancelMacro);
    wait(&r.h, "stopped", |s| s.typing.is_none());
    wait_release_all(&r.mock);
    let typed = presses(&r.mock).len();
    assert!(typed < 3000, "stopped early ({typed})");
    r.mock.clear_log();
    std::thread::sleep(Duration::from_millis(200));
    assert!(presses(&r.mock).is_empty(), "kept typing after Stop");
}

#[test]
fn both_shifts_stop_typing() {
    let r = rig();
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    type_text(&r, &"b".repeat(3000), STEADY, false);
    wait(&r.h, "typing", |s| s.typing.as_ref().is_some_and(|t| t.done > 0));
    r.h.send(UiCommand::Capture);
    wait(&r.h, "captured", |s| s.phase == Phase::Captured);
    r.be.key(usage::LEFT_SHIFT, true);
    r.be.key(usage::RIGHT_SHIFT, true);
    wait(&r.h, "released by both Shift keys", |s| s.phase == Phase::Released);
    r.be.key(usage::LEFT_SHIFT, false);
    r.be.key(usage::RIGHT_SHIFT, false);
    wait(&r.h, "typing stopped", |s| s.typing.is_none());
    wait_release_all(&r.mock);
}

#[test]
fn typing_keeps_running_across_a_user_release() {
    let r = rig();
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    type_text(&r, &"c".repeat(400), STEADY, false);
    wait(&r.h, "typing", |s| s.typing.is_some());
    r.h.send(UiCommand::Capture);
    wait(&r.h, "captured", |s| s.phase == Phase::Captured);
    r.h.send(UiCommand::Release);
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    assert!(r.h.state().typing.is_some(), "started while released: keeps going");
    r.h.send(UiCommand::CancelMacro);
}

#[test]
fn typing_skips_or_refuses_unsupported_and_handles_lines() {
    let r = rig();
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    type_text(&r, "a€b", typing::TypeOptions::default(), false);
    let s = wait(&r.h, "refused", |s| s.last_error.is_some());
    assert!(s.last_error.unwrap().contains("€"));
    assert!(presses(&r.mock).is_empty(), "nothing typed when refused");
    r.h.send(UiCommand::ClearError);
    // Skipped: a, b, Enter, c. Blank lines skipped too.
    let o = typing::TypeOptions { skip_blank_lines: true, line_wait_ms: 20, ..Default::default() };
    type_text(&r, "a€b\r\n\n\nc", o, true);
    wait(&r.h, "typed", |s| s.typing.is_none() && presses(&r.mock).len() >= 4);
    let keys: Vec<u8> = presses(&r.mock).iter().map(|k| k.keys[0]).collect();
    assert_eq!(keys, vec![0x04, 0x05, 0x28, 0x06]);
    // Too long: refused before anything is sent.
    r.mock.clear_log();
    type_text(&r, &"a".repeat(typing::MAX_CHARS + 1), typing::TypeOptions::default(), false);
    let s = wait(&r.h, "too long", |s| s.last_error.is_some());
    assert!(s.last_error.unwrap().contains("at most"));
    std::thread::sleep(Duration::from_millis(50));
    assert!(presses(&r.mock).is_empty());
}

// --------------------------------------------------- settings and history ---

#[derive(Default)]
struct MemApp {
    prefs: Mutex<Prefs>,
    usage: Mutex<super::usage::Usage>,
}
impl AppStore for MemApp {
    fn load_prefs(&self) -> Prefs {
        self.prefs.lock().unwrap().clone()
    }
    fn save_prefs(&self, p: &Prefs) -> Result<(), String> {
        *self.prefs.lock().unwrap() = p.clone();
        Ok(())
    }
    fn load_usage(&self) -> super::usage::Usage {
        self.usage.lock().unwrap().clone()
    }
    fn save_usage(&self, u: &super::usage::Usage) -> Result<(), String> {
        *self.usage.lock().unwrap() = u.clone();
        Ok(())
    }
}

fn rig_mem(app: Arc<MemApp>) -> Rig {
    rig_app(KeyPlatform::Other, Arc::new(Granted), vec![], |_| {}, Arc::new(Fixed(vec![bench1()])), Arc::new(local::NoLocalUsb), app)
}

#[test]
fn hotkey_changes_apply_live_and_are_saved() {
    let app = Arc::new(MemApp::default());
    let r = rig_mem(app.clone());
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    assert_eq!(r.h.state().prefs.hotkey, "double-tap RAlt");
    r.h.send(UiCommand::SetHotkey("double-tap RCtrl".into()));
    let s = wait(&r.h, "new hotkey", |s| s.prefs.hotkey == "double-tap RCtrl");
    assert_eq!(s.hotkey_caps.keys, ["Right Ctrl", "Right Ctrl"]);
    assert_eq!(app.prefs.lock().unwrap().hotkey.as_deref(), Some("double-tap RCtrl"));
    // The old one does nothing now; the new one takes control.
    r.be.double_tap_ralt();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(r.h.state().phase, Phase::Released);
    r.be.tap(usage::RIGHT_CTRL);
    std::thread::sleep(Duration::from_millis(20));
    r.be.tap(usage::RIGHT_CTRL);
    wait(&r.h, "captured", |s| s.phase == Phase::Captured);
    r.h.send(UiCommand::Release);
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    // Unsafe: refused, nothing changes.
    r.h.send(UiCommand::SetHotkey("A".into()));
    let s = wait(&r.h, "refused", |s| s.last_error.is_some());
    assert_eq!(s.prefs.hotkey, "double-tap RCtrl");
    // While settings records a shortcut, the hotkey is off.
    r.h.send(UiCommand::RecordingHotkey(true));
    wait(&r.h, "recording", |s| s.prefs.recording_hotkey);
    r.be.tap(usage::RIGHT_CTRL);
    std::thread::sleep(Duration::from_millis(20));
    r.be.tap(usage::RIGHT_CTRL);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(r.h.state().phase, Phase::Released);
    r.h.send(UiCommand::RecordingHotkey(false));
    r.h.send(UiCommand::SetSounds(false));
    wait(&r.h, "muted", |s| !s.prefs.sounds);
    assert!(!app.prefs.lock().unwrap().sounds);
    // Both Shift keys: on unless switched off, and saved.
    assert!(r.h.state().prefs.both_shifts);
    r.h.send(UiCommand::SetBothShifts(false));
    wait(&r.h, "both Shifts off", |s| !s.prefs.both_shifts);
    assert!(!app.prefs.lock().unwrap().both_shifts);
}

#[test]
fn saved_hotkey_is_used_at_start() {
    let app = Arc::new(MemApp::default());
    app.prefs.lock().unwrap().hotkey = Some("Ctrl+Alt+Space".into());
    let r = rig_mem(app);
    let s = wait(&r.h, "released", |s| s.phase == Phase::Released);
    assert_eq!(s.prefs.hotkey, "Ctrl+Alt+Space");
    assert_eq!(s.hotkey_caps.keys, ["Ctrl", "Alt", "Space"]);
}

#[test]
fn send_keys_row_follows_history_but_not_every_click() {
    let app = Arc::new(MemApp::default());
    {
        let mut u = app.usage.lock().unwrap();
        u.record(TargetOs::Windows, &parse_chord("Alt+F4").unwrap(), super::usage::now_secs());
    }
    let r = rig_mem(app.clone());
    let s = wait(&r.h, "released", |s| s.phase == Phase::Released);
    let row: Vec<String> = s.send_row.iter().map(|k| k.label.clone()).collect();
    assert_eq!(row[0], "Alt+F4", "{row:?}");
    for _ in 0..3 {
        r.h.send(UiCommand::SendSoftKey(parse_chord("F5").unwrap()));
    }
    wait(&r.h, "recorded", |s| s.prefs.usage_entries == 2);
    // The first click makes the entry; the other two may still be on their
    // way, so wait for the count rather than read it once.
    let f5_count = || app.usage.lock().unwrap().entries.iter().find(|e| e.chord == "F5").map_or(0, |e| e.count);
    let deadline = Instant::now() + Duration::from_secs(5);
    while f5_count() < 3 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(f5_count(), 3);
    assert_eq!(r.h.state().send_row.iter().map(|k| k.label.clone()).collect::<Vec<_>>(), row, "no reflow while clicking");
    // Command-layer chords count too (in the target's terms).
    r.be.double_tap_ralt();
    wait(&r.h, "captured", |s| s.phase == Phase::Captured);
    r.be.double_tap_ralt();
    wait(&r.h, "command", |s| s.phase == Phase::CommandLayer);
    r.be.tap(0x0F); // L
    wait(&r.h, "lock recorded", |s| s.prefs.usage_entries == 3);
    assert!(app.usage.lock().unwrap().entries.iter().any(|e| e.chord == "Win+L"));
    // Reset: back to the defaults.
    r.h.send(UiCommand::Release);
    r.h.send(UiCommand::ResetUsage);
    let s = wait(&r.h, "reset", |s| s.prefs.usage_entries == 0 && s.send_row.first().is_some_and(|k| k.label == "Ctrl+Alt+Del"));
    assert_eq!(s.send_row.len(), 5);
    assert!(app.usage.lock().unwrap().entries.is_empty());
}

// ------------------- jobs, held keys, and a target that isn't listening ---

const SHIFT_HELD: KeyboardReport = KeyboardReport { modifiers: modifier::LEFT_SHIFT, keys: [0; 6] };
const ASLEEP: DeviceStatus = DeviceStatus { usb_configured: true, boot_protocol: false, usb_suspended: true };
const AWAKE: DeviceStatus = DeviceStatus { usb_configured: true, boot_protocol: false, usb_suspended: false };
const NOT_CONNECTED: DeviceStatus = DeviceStatus { usb_configured: false, boot_protocol: false, usb_suspended: false };

const ASLEEP_TEXT: &str = "The target computer is asleep.";
const NOT_CONNECTED_TEXT: &str = "The receiver is not plugged into a running computer.";
const UNCONFIRMED_TEXT: &str = "Check what arrived on the target computer before sending again.";

/// Long enough to still be typing when the test does the next thing.
fn long_text() -> String {
    "the quick brown fox jumps over the lazy dog\n".repeat(400)
}

fn type_long(r: &Rig) {
    r.h.send(UiCommand::TypeText { text: long_text(), options: Default::default(), skip_unsupported: false });
    wait(&r.h, "typing under way", |s| s.typing.as_ref().is_some_and(|t| t.done > 0));
}

fn type_short(r: &Rig, text: &str) {
    r.h.send(UiCommand::TypeText { text: text.into(), options: Default::default(), skip_unsupported: false });
}

/// Wait until what the receiver was sent satisfies `pred`.
fn wait_log(m: &MockReceiver, what: &str, pred: impl Fn(&[HostMsg]) -> bool) -> Vec<HostMsg> {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let log = m.received();
        if pred(&log) {
            return log;
        }
        if Instant::now() > end {
            panic!("timed out waiting for {what}; received: {log:?}");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The keyboard reports sent after the last `ReleaseAll` (`None`: there was
/// no `ReleaseAll`).
fn keyboards_after_release(log: &[HostMsg]) -> Option<Vec<KeyboardReport>> {
    let i = log.iter().rposition(|m| *m == HostMsg::ReleaseAll)?;
    Some(log[i + 1..].iter().filter_map(|m| if let HostMsg::Keyboard(r) = m { Some(*r) } else { None }).collect())
}

/// The receiver reports its target's USB state; wait until the controller has it.
fn report_status(r: &Rig, st: DeviceStatus) {
    assert!(r.mock.notify(&DeviceMsg::Status(st)));
    wait(&r.h, "target status", |s| s.usb == Some(st));
}

/// Take control and hold Left Shift down on the target.
fn capture_holding_shift(r: &Rig) {
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    r.h.send(UiCommand::Capture);
    wait(&r.h, "captured", |s| s.phase == Phase::Captured);
    r.be.key(usage::LEFT_SHIFT, true);
    wait_log(&r.mock, "Shift down on the target", |log| log.last() == Some(&HostMsg::Keyboard(SHIFT_HELD)));
}

/// Stopping a job releases what the job left down, and nothing else: a key
/// the user holds (captured input) is down again right after.
#[test]
fn cancelled_job_releases_then_holds_the_users_keys_again() {
    let r = rig();
    capture_holding_shift(&r);
    type_long(&r);
    r.mock.clear_log();
    r.h.send(UiCommand::CancelMacro);
    wait(&r.h, "typing cancelled", |s| s.typing.is_none());
    wait_log(&r.mock, "release, then Shift again", |log| keyboards_after_release(log) == Some(vec![SHIFT_HELD]));
    // That is the end of it: the job sends nothing more, and nothing lets go of Shift.
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(keyboards_after_release(&r.mock.received()), Some(vec![SHIFT_HELD]));
    assert!(r.h.state().last_error.is_none(), "{:?}", r.h.state().last_error);
    // The user's own release still arrives.
    r.be.key(usage::LEFT_SHIFT, false);
    wait_log(&r.mock, "Shift up", |log| log.last() == Some(&HostMsg::Keyboard(KeyboardReport::EMPTY)));
}

/// The same when the job fails (here: the receiver stops confirming keys).
#[test]
fn failed_job_releases_then_holds_the_users_keys_again() {
    let r = rig();
    capture_holding_shift(&r);
    type_long(&r);
    r.mock.set_auto_sync_ack(false);
    let s = wait(&r.h, "typing failed", |s| s.last_error.is_some());
    // Nothing known about the target: say what is known, and what to do.
    assert_eq!(s.last_error.unwrap(), format!("Type text stopped. {UNCONFIRMED_TEXT}"));
    wait(&r.h, "typing over", |s| s.typing.is_none());
    wait_log(&r.mock, "release, then Shift again", |log| keyboards_after_release(log) == Some(vec![SHIFT_HELD]));
}

/// Both Shift keys let go of everything, the user's keys included, also
/// while a job is running; and the job stops.
#[test]
fn both_shifts_during_a_job_leave_nothing_held() {
    let r = rig();
    capture_holding_shift(&r);
    type_long(&r);
    r.be.key(usage::RIGHT_SHIFT, true);
    wait(&r.h, "released by both Shift keys", |s| s.phase == Phase::Released);
    wait(&r.h, "typing cancelled", |s| s.typing.is_none());
    wait_release_all(&r.mock);
    // Let everything that is still on its way arrive.
    std::thread::sleep(Duration::from_millis(300));
    let after = keyboards_after_release(&r.mock.received()).expect("ReleaseAll");
    let held: Vec<_> = after.iter().filter(|k| **k != KeyboardReport::EMPTY).collect();
    assert!(held.is_empty(), "keys down after the release: {held:?}");
    r.be.key(usage::LEFT_SHIFT, false);
    r.be.key(usage::RIGHT_SHIFT, false);
}

/// The target goes to sleep while text is typed: the receiver stops
/// confirming keys and says why. The error names the reason, and the next
/// job is refused before anything is sent, until the target is awake again.
#[test]
fn typing_into_a_sleeping_target_says_so_and_refuses_more() {
    let r = rig();
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    type_long(&r);
    r.mock.set_auto_sync_ack(false);
    assert!(r.mock.notify(&DeviceMsg::Status(ASLEEP)));
    let s = wait(&r.h, "typing failed", |s| s.last_error.is_some());
    assert_eq!(s.last_error.unwrap(), format!("Type text stopped. {ASLEEP_TEXT}"));
    wait(&r.h, "typing over", |s| s.typing.is_none());

    // Still asleep: nothing is started.
    wait_release_all(&r.mock);
    r.h.send(UiCommand::ClearError);
    wait(&r.h, "error cleared", |s| s.last_error.is_none());
    r.mock.clear_log();
    type_short(&r, "ab");
    let s = wait(&r.h, "refused", |s| s.last_error.is_some());
    assert_eq!(s.last_error.unwrap(), format!("Nothing was sent. {ASLEEP_TEXT}"));
    assert!(s.typing.is_none());
    std::thread::sleep(Duration::from_millis(100));
    assert!(keyboards(&r.mock).is_empty(), "{:?}", r.mock.received());

    // Awake again: typing works.
    r.mock.set_auto_sync_ack(true);
    report_status(&r, AWAKE);
    r.h.send(UiCommand::ClearError);
    wait(&r.h, "error cleared", |s| s.last_error.is_none());
    type_short(&r, "ab");
    let s = wait(&r.h, "typed", |s| s.typing.is_none() && keyboards(&r.mock).len() >= 4);
    assert!(s.last_error.is_none(), "{:?}", s.last_error);
}

/// A macro: refused while the receiver has no computer on its USB side, and
/// when the target falls asleep under it, the error says that.
#[test]
fn macro_and_a_target_that_is_not_listening() {
    let steady = MacroEntry::test("steady", Some(1), false, &["Win+R"; 40], 20);
    let r = rig_with(Arc::new(Granted), vec![steady], |_| {});
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    report_status(&r, NOT_CONNECTED);
    r.mock.clear_log();
    r.h.send(UiCommand::RunMacro("steady".into()));
    let s = wait(&r.h, "refused", |s| s.last_error.is_some());
    assert_eq!(s.last_error.unwrap(), format!("Nothing was sent. {NOT_CONNECTED_TEXT}"));
    assert!(s.macro_progress.is_none());
    assert!(s.macros[0].needs_confirm, "a macro that did not start has not been run");
    std::thread::sleep(Duration::from_millis(100));
    assert!(keyboards(&r.mock).is_empty(), "{:?}", r.mock.received());

    report_status(&r, AWAKE);
    r.h.send(UiCommand::ClearError);
    wait(&r.h, "error cleared", |s| s.last_error.is_none());
    r.h.send(UiCommand::RunMacro("steady".into()));
    wait(&r.h, "macro under way", |s| s.macro_progress.as_ref().is_some_and(|p| p.done >= 1));
    r.mock.set_auto_sync_ack(false);
    assert!(r.mock.notify(&DeviceMsg::Status(ASLEEP)));
    let s = wait(&r.h, "macro failed", |s| s.last_error.is_some());
    assert_eq!(s.last_error.unwrap(), format!("steady stopped. {ASLEEP_TEXT}"));
    wait(&r.h, "macro over", |s| s.macro_progress.is_none());
}

/// A soft key for a target that is asleep and can't be woken by the
/// receiver (older firmware, or the target does not allow it): refused at
/// once, in one short line, and nothing is sent.
#[test]
fn soft_key_to_a_sleeping_target_says_so() {
    let r = rig();
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    report_status(&r, ASLEEP);
    r.mock.clear_log();
    r.h.send(UiCommand::SendSoftKey(parse_chord("Win+R").unwrap()));
    let s = wait(&r.h, "chord refused", |s| s.last_error.is_some());
    assert_eq!(s.last_error.unwrap(), format!("Run was not sent. {ASLEEP_TEXT}"));
    std::thread::sleep(Duration::from_millis(100));
    let log = r.mock.received();
    assert!(keyboards(&r.mock).is_empty() && !log.contains(&HostMsg::Wake), "{log:?}");
}

/// A soft key the receiver did not confirm, with nothing known to be in
/// the way: one short line that says what to do.
#[test]
fn unconfirmed_soft_key_says_to_check() {
    let r = rig();
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    r.mock.set_auto_sync_ack(false);
    r.h.send(UiCommand::SendSoftKey(parse_chord("Win+R").unwrap()));
    let s = wait(&r.h, "chord failed", |s| s.last_error.is_some());
    assert_eq!(s.last_error.unwrap(), "Run may not have arrived. Check before sending it again.");
}

/// The receiver says whether it can wake its target; wait until the controller has it.
fn report_can_wake(r: &Rig, on: bool) {
    assert!(r.mock.notify(&DeviceMsg::CanWake(on)));
    wait(&r.h, "can wake", |s| s.can_wake == on);
}

/// The receiver can wake the target: a soft key wakes it first, and goes
/// out once the target is awake. Nothing is typed before that.
#[test]
fn soft_key_wakes_a_sleeping_target_first() {
    let r = rig();
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    report_status(&r, ASLEEP);
    report_can_wake(&r, true);
    r.mock.clear_log();
    r.h.send(UiCommand::SendSoftKey(parse_chord("Win+R").unwrap()));
    wait_log(&r.mock, "the wake-up", |log| log.contains(&HostMsg::Wake));
    assert!(keyboards(&r.mock).is_empty(), "{:?}", r.mock.received());
    report_status(&r, AWAKE);
    wait_log(&r.mock, "the keys", |log| log.iter().any(|m| matches!(m, HostMsg::Keyboard(k) if !k.is_empty())));
    wait_log(&r.mock, "the release", |log| log.iter().rev().find_map(|m| if let HostMsg::Keyboard(k) = m { Some(k.is_empty()) } else { None }) == Some(true));
    std::thread::sleep(Duration::from_millis(100));
    let s = r.h.state();
    assert!(s.last_error.is_none(), "{:?}", s.last_error);
}

/// ...and when it does not wake up in time, nothing is sent and the notice
/// says that.
#[test]
fn soft_key_for_a_target_that_does_not_wake_up() {
    let r = rig();
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    report_status(&r, ASLEEP);
    report_can_wake(&r, true);
    r.mock.clear_log();
    r.h.send(UiCommand::SendSoftKey(parse_chord("Win+R").unwrap()));
    let s = wait(&r.h, "given up", |s| s.last_error.is_some());
    assert_eq!(s.last_error.unwrap(), "Run was not sent. The target computer did not wake up.");
    assert!(r.mock.received().contains(&HostMsg::Wake));
    assert!(keyboards(&r.mock).is_empty(), "{:?}", r.mock.received());
}

/// Text is not typed into a computer that is only just waking up: the
/// target is woken, and the user is told to send it again.
#[test]
fn text_for_a_sleeping_target_wakes_it_and_is_not_typed() {
    let r = rig();
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    report_status(&r, ASLEEP);
    report_can_wake(&r, true);
    r.mock.clear_log();
    type_short(&r, "ab");
    let s = wait(&r.h, "refused", |s| s.last_error.is_some());
    assert_eq!(s.last_error.unwrap(), "Nothing was sent. The target computer was asleep and is waking up.");
    wait_log(&r.mock, "the wake-up", |log| log.contains(&HostMsg::Wake));
    std::thread::sleep(Duration::from_millis(100));
    assert!(keyboards(&r.mock).is_empty(), "{:?}", r.mock.received());
}

/// The permission to wake belongs to the session it was reported in.
#[test]
fn can_wake_is_forgotten_with_the_session() {
    let r = rig();
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    report_can_wake(&r, true);
    r.mock.drop_link();
    wait(&r.h, "forgotten", |s| !s.can_wake);
}

/// What a session reported about its target says nothing about the next
/// one: after a reconnect, an old "asleep" must not refuse jobs.
#[test]
fn target_status_is_forgotten_with_the_session() {
    let r = rig();
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    report_status(&r, ASLEEP);
    r.mock.drop_link();
    wait(&r.h, "status forgotten", |s| s.usb.is_none());
    wait(&r.h, "reconnected", |s| s.link_up);
    r.mock.clear_log();
    type_short(&r, "ab");
    let s = wait(&r.h, "typed", |s| s.typing.is_none() && keyboards(&r.mock).len() >= 4);
    assert!(s.last_error.is_none(), "{:?}", s.last_error);
}

// ------------------------------------------- forgetting a saved receiver ---

fn previous_key() -> ReceiverInfo {
    ReceiverInfo { dev_id: OTHER, psk: [9; 32], name: "bench-1 (previous key)".into(), layout: Layout::EnUs, ..Default::default() }
}

/// A saved receiver that is not plugged into this computer (here: the entry
/// a setup with an unknown outcome leaves behind) can be forgotten.
#[test]
fn forget_a_saved_receiver_that_is_not_plugged_in() {
    let store = MemStore::with(vec![bench1(), previous_key()]);
    let r = local_rig(store.clone(), FakeUsb::new());
    // Two receivers: none is chosen at start.
    wait(&r.h, "listed", |s| s.receivers.len() == 2);
    r.h.send(UiCommand::SelectReceiver(ID));
    wait(&r.h, "connected", |s| s.target_dev_id == Some(ID) && s.link_up);

    // Not the selected one: it goes, the connection stays.
    r.h.send(UiCommand::ForgetReceiver(OTHER));
    let s = wait(&r.h, "forgotten", |s| s.receivers.len() == 1);
    assert_eq!(store.names(), ["bench-1"]);
    assert_eq!((s.target_dev_id, s.link_up), (Some(ID), true));
    assert!(s.last_error.is_none(), "{:?}", s.last_error);

    // Gone already (a second click): said, and nothing changes.
    r.h.send(UiCommand::ForgetReceiver(OTHER));
    let s = wait(&r.h, "warning", |s| s.last_error.is_some());
    assert_eq!(s.last_error.unwrap(), "That receiver is not saved on this computer any more.");
    assert_eq!(store.names(), ["bench-1"]);
}

/// Forgetting the selected receiver also ends the connection to it.
#[test]
fn forgetting_the_selected_receiver_disconnects() {
    let store = MemStore::with(vec![bench1(), previous_key()]);
    let r = local_rig(store.clone(), FakeUsb::new());
    wait(&r.h, "listed", |s| s.receivers.len() == 2);
    r.h.send(UiCommand::SelectReceiver(ID));
    wait(&r.h, "connected", |s| s.target_dev_id == Some(ID) && s.link_up);
    r.h.send(UiCommand::ForgetReceiver(ID));
    let s = wait(&r.h, "forgotten", |s| s.receivers.len() == 1 && s.target_dev_id.is_none());
    assert_eq!(store.names(), ["bench-1 (previous key)"]);
    assert_eq!((s.phase.clone(), s.link_up), (Phase::NoReceivers, false));
    let end = Instant::now() + Duration::from_secs(5);
    while r.mock.is_connected() {
        assert!(Instant::now() < end, "still connected to a forgotten receiver");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A setup or update keeps track of the keys involved until it is done:
/// nothing is forgotten under it.
#[test]
fn forget_waits_for_a_running_setup() {
    let store = MemStore::with(vec![bench1()]);
    let usb = FakeUsb::new();
    usb.plug_running(Some(ID), Some(Flavor::Release));
    // The update waits (in vain) for the board to restart.
    usb.ignores_restart.store(true, Ordering::SeqCst);
    let r = local_rig(store.clone(), usb.clone());
    wait(&r.h, "known", |s| s.local_device.as_ref().is_some_and(|d| d.kind == LocalKind::Known));
    r.h.send(UiCommand::UpdateLocal);
    wait(&r.h, "job running", |s| s.local_job.as_ref().is_some_and(|j| j.running()));
    r.h.send(UiCommand::ForgetReceiver(ID));
    let s = wait(&r.h, "refused", |s| s.last_error.is_some());
    assert_eq!(s.last_error.unwrap(), "Wait until the receiver setup or update is done, then forget it.");
    assert_eq!(store.names(), ["bench-1"]);
    let _ = job_done(&r);
    assert_eq!(store.names(), ["bench-1"]);
}

// ---------------------------------------------------------------- session ---

/// The hotkey and the button do nothing: wait long enough to see a grab
/// that should not happen.
fn assert_control_refused(r: &Rig, grabs: &[bool]) {
    r.be.double_tap_ralt();
    std::thread::sleep(Duration::from_millis(150));
    let s = r.h.state();
    assert!(!banner::is_captured(&s.phase) && s.phase != Phase::Pending, "hotkey took control: {:?}", s.phase);
    r.h.send(UiCommand::ClearError);
    r.h.send(UiCommand::Capture);
    let s = wait(&r.h, "the button's refusal", |s| s.last_error.is_some());
    assert_eq!(s.last_error, s.control_blocked, "the refusal says why");
    assert!(!banner::is_captured(&s.phase), "button took control: {:?}", s.phase);
    assert_eq!(r.be.grabs(), grabs, "no new grab");
    r.h.send(UiCommand::ClearError);
}

/// Captured, then the session goes away with `gone`: control returns, the
/// target is released, and nothing takes control again until `back` and an
/// explicit request.
fn session_goes_away_while_captured(gone: SessionEvent, back: SessionEvent, away: Away) {
    let r = rig();
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    r.h.send(UiCommand::Capture);
    wait(&r.h, "captured", |s| s.phase == Phase::Captured);
    wait_grabs(&r.be, &[true]);
    r.mock.clear_log();

    r.session.send(gone);
    let returned = copy::session_returned(away, KeyPlatform::Other);
    let s = wait(&r.h, "control returned", |s| matches!(s.phase, Phase::AutoReleased { .. }));
    let Phase::AutoReleased { reason, .. } = &s.phase else { unreachable!() };
    assert_eq!(*reason, returned);
    wait_grabs(&r.be, &[true, false]);
    wait_release_all(&r.mock);
    assert_eq!(r.h.router.mode(), Mode::Released);
    let s = wait(&r.h, "blocked", |s| s.control_blocked.is_some());
    assert_eq!(s.control_blocked, Some(copy::session_blocked(away, KeyPlatform::Other)));

    // Keys pressed now (a password for the lock screen) stay here.
    r.mock.clear_log();
    r.be.tap(0x04);
    assert_control_refused(&r, &[true, false]);
    assert!(presses(&r.mock).is_empty(), "keys reached the target: {:?}", presses(&r.mock));

    // The banner timed out long before anybody could read it.
    wait(&r.h, "banner over", |s| s.phase == Phase::Released);

    r.session.send(back);
    let s = wait(&r.h, "unblocked", |s| s.control_blocked.is_none());
    // Shown again now that somebody can read it, and control stays here.
    let Phase::AutoReleased { reason, .. } = &s.phase else { panic!("no reason shown after coming back: {:?}", s.phase) };
    assert_eq!(*reason, returned);
    std::thread::sleep(Duration::from_millis(150));
    assert!(!banner::is_captured(&r.h.state().phase), "control came back by itself");
    assert_eq!(r.be.grabs(), [true, false]);

    // Asking for it works again.
    r.be.double_tap_ralt();
    wait(&r.h, "captured again", |s| s.phase == Phase::Captured);
    wait_grabs(&r.be, &[true, false, true]);
}

#[test]
fn screen_lock_returns_control_and_blocks_it_until_unlocked() {
    session_goes_away_while_captured(SessionEvent::Locked, SessionEvent::Unlocked, Away::Locked);
}

#[test]
fn session_switch_returns_control_and_blocks_it_until_back() {
    session_goes_away_while_captured(SessionEvent::Inactive, SessionEvent::Active, Away::Inactive);
}

#[test]
fn sleep_returns_control_and_blocks_it_until_resumed() {
    session_goes_away_while_captured(SessionEvent::PreparingForSleep, SessionEvent::Resumed, Away::Sleeping);
}

#[test]
fn lock_in_the_command_layer_returns_control_too() {
    let r = rig();
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    r.be.double_tap_ralt();
    wait(&r.h, "captured", |s| s.phase == Phase::Captured);
    r.be.double_tap_ralt();
    wait(&r.h, "command layer", |s| s.phase == Phase::CommandLayer);
    r.mock.clear_log();
    r.session.send(SessionEvent::Locked);
    wait(&r.h, "control returned", |s| matches!(s.phase, Phase::AutoReleased { .. }));
    wait_grabs(&r.be, &[true, false]);
    wait_release_all(&r.mock);
}

#[test]
fn waking_up_locked_stays_blocked_until_unlocked() {
    let r = rig();
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    // Lid closed: sleep and lock; then the lid opens on the lock screen.
    r.session.send(SessionEvent::PreparingForSleep);
    r.session.send(SessionEvent::Locked);
    wait(&r.h, "blocked", |s| s.control_blocked.is_some());
    r.session.send(SessionEvent::Resumed);
    std::thread::sleep(Duration::from_millis(150));
    let s = r.h.state();
    assert_eq!(s.control_blocked, Some(copy::session_blocked(Away::Locked, KeyPlatform::Other)));
    assert_control_refused(&r, &[]);
    r.session.send(SessionEvent::Unlocked);
    let s = wait(&r.h, "unblocked", |s| s.control_blocked.is_none());
    // Nothing was captured when it locked, so there is nothing to explain.
    assert_eq!(s.phase, Phase::Released);
    r.be.double_tap_ralt();
    wait(&r.h, "captured", |s| s.phase == Phase::Captured);
}

#[test]
fn started_in_a_locked_session_refuses_control_from_the_start() {
    let r = rig_session(FakeSession::starting(&[SessionEvent::Locked, SessionEvent::Inactive]), |_| {});
    let s = wait(&r.h, "connected and blocked", |s| s.phase == Phase::Released && s.control_blocked.is_some());
    assert_eq!(s.control_blocked, Some(copy::session_blocked(Away::Locked, KeyPlatform::Other)));
    assert_eq!(copy::link_line(&s), s.control_blocked, "the window says why");
    assert_control_refused(&r, &[]);
    r.session.send(SessionEvent::Unlocked);
    let s = wait(&r.h, "the other reason", |s| s.control_blocked == Some(copy::session_blocked(Away::Inactive, KeyPlatform::Other)));
    assert_eq!(s.phase, Phase::Released);
    assert_control_refused(&r, &[]);
    r.session.send(SessionEvent::Active);
    wait(&r.h, "unblocked", |s| s.control_blocked.is_none());
    r.h.send(UiCommand::Capture);
    wait(&r.h, "captured", |s| s.phase == Phase::Captured);
}

#[test]
fn screen_lock_does_not_stop_typing_started_from_the_window() {
    let r = rig();
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    const CHARS: usize = 150;
    let fast = typing::TypeOptions { speed: typing::Speed::Fast, skip_blank_lines: false, line_wait_ms: 0 };
    r.mock.clear_log();
    type_text(&r, &"d".repeat(CHARS), fast, false);
    wait(&r.h, "typing", |s| s.typing.as_ref().is_some_and(|t| t.done > 0));
    // Nobody touches this keyboard while a long text is typed: the screen
    // locking by itself is the expected case. A session switch is handled
    // by the same code.
    r.session.send(SessionEvent::Locked);
    wait(&r.h, "blocked", |s| s.control_blocked.is_some());
    assert!(r.h.state().typing.is_some(), "still typing after the lock");
    // To the end (a slow runner with coarse sleeps takes a while).
    let end = Instant::now() + Duration::from_secs(30);
    while r.h.state().typing.is_some() || presses(&r.mock).len() < CHARS {
        assert!(Instant::now() < end, "only {} of {CHARS} characters arrived", presses(&r.mock).len());
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(presses(&r.mock).len(), CHARS);
    let s = r.h.state();
    assert!(s.last_error.is_none(), "{:?}", s.last_error);
    assert!(s.control_blocked.is_some(), "still locked");
}

#[test]
fn screen_lock_stops_a_job_started_while_captured() {
    let r = rig_with(Arc::new(Granted), vec![slow_macro()], |_| {});
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    start_from_command_layer(&r);
    r.mock.clear_log();
    r.session.send(SessionEvent::Locked);
    wait(&r.h, "control returned", |s| matches!(s.phase, Phase::AutoReleased { .. }));
    assert_stopped_sending(&r);
}

#[test]
fn sleep_stops_typing() {
    let r = rig();
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    type_text(&r, &"e".repeat(3000), STEADY, false);
    wait(&r.h, "typing", |s| s.typing.as_ref().is_some_and(|t| t.done > 0));
    r.session.send(SessionEvent::PreparingForSleep);
    let s = wait(&r.h, "typing stopped", |s| s.typing.is_none());
    assert!(s.last_error.is_none(), "stopped, not failed: {:?}", s.last_error);
    wait_release_all(&r.mock);
    let typed = presses(&r.mock).len();
    assert!(typed < 3000, "stopped early ({typed})");
    r.mock.clear_log();
    std::thread::sleep(Duration::from_millis(200));
    assert!(presses(&r.mock).is_empty(), "kept typing into the sleep");
}

// ------------------------------------------------------- pending, failure ---

/// As on Linux: a grab waits until no key is down.
fn deferred_rig(pending_timeout: Duration) -> Rig {
    rig_session(FakeSession::default(), move |c| {
        c.router.defer_grab_until_idle = true;
        c.router.pending_grab_timeout = pending_timeout;
    })
}

#[test]
fn control_asked_for_with_a_key_down_is_pending_not_captured() {
    let r = deferred_rig(Duration::from_secs(30));
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    r.mock.clear_log();
    r.be.key(usage::LEFT_SHIFT, true);
    r.h.send(UiCommand::Capture);
    let s = wait(&r.h, "pending", |s| s.phase == Phase::Pending);
    assert!(!banner::is_captured(&s.phase));
    assert_eq!(copy::link_line(&s).unwrap(), "Let go of all keys and mouse buttons to control bench-1.");
    assert_eq!(copy::hero_heading(&s).0, "Waiting to take control");
    assert_eq!(copy::window_title(&s), "HIDCast");
    assert!(copy::overlay_lead(&s).is_none());
    // Typing now goes nowhere near the target, and nothing is grabbed.
    r.be.tap(0x04);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(r.h.state().phase, Phase::Pending);
    assert!(r.be.grabs().is_empty());
    assert!(keyboards(&r.mock).is_empty(), "{:?}", keyboards(&r.mock));

    // Letting go starts it.
    r.be.key(usage::LEFT_SHIFT, false);
    wait(&r.h, "captured", |s| s.phase == Phase::Captured);
    wait_grabs(&r.be, &[true]);
    r.be.key(0x05, true);
    until_kb(&r, "B on the target", |k| k.keys[0] == 0x05);
    r.be.key(0x05, false);
}

#[test]
fn pending_control_can_be_cancelled() {
    let r = deferred_rig(Duration::from_secs(30));
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    r.be.key(usage::LEFT_SHIFT, true);
    r.h.send(UiCommand::Capture);
    wait(&r.h, "pending", |s| s.phase == Phase::Pending);
    // The button (it reads "Cancel" now).
    r.h.send(UiCommand::Release);
    let s = wait(&r.h, "cancelled", |s| s.phase != Phase::Pending);
    assert_eq!(s.phase, Phase::Released, "asked for by the user: no warning");
    // Letting go afterwards starts nothing.
    r.be.key(usage::LEFT_SHIFT, false);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(r.h.state().phase, Phase::Released);
    assert!(!r.be.grabs().contains(&true), "never grabbed: {:?}", r.be.grabs());
}

#[test]
fn pending_control_gives_up_and_says_why() {
    let r = deferred_rig(Duration::from_millis(300));
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    r.mock.clear_log();
    // A key whose release never comes.
    r.be.key(0x04, true);
    r.h.send(UiCommand::Capture);
    wait(&r.h, "pending", |s| s.phase == Phase::Pending);
    let s = wait(&r.h, "gave up", |s| matches!(s.phase, Phase::AutoReleased { .. }));
    let Phase::AutoReleased { reason, .. } = &s.phase else { unreachable!() };
    assert_eq!(reason, capture_ext::PENDING_TIMEOUT);
    assert_eq!(
        copy::auto_release_text(reason, KeyPlatform::Other),
        "Control did not start because a key or mouse button stayed down. Let go of everything, then try again."
    );
    assert!(!r.be.grabs().contains(&true), "never grabbed: {:?}", r.be.grabs());
    assert!(!r.mock.received().contains(&HostMsg::ReleaseAll), "nothing was sent, so nothing to release");
    wait(&r.h, "released", |s| s.phase == Phase::Released);
}

#[test]
fn screen_lock_drops_pending_control() {
    let r = deferred_rig(Duration::from_secs(30));
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    r.be.key(usage::LEFT_SHIFT, true);
    r.h.send(UiCommand::Capture);
    wait(&r.h, "pending", |s| s.phase == Phase::Pending);
    r.session.send(SessionEvent::Locked);
    wait(&r.h, "dropped", |s| s.phase != Phase::Pending && s.control_blocked.is_some());
    // Letting go on the lock screen must not start the grab.
    r.be.key(usage::LEFT_SHIFT, false);
    std::thread::sleep(Duration::from_millis(150));
    assert!(!banner::is_captured(&r.h.state().phase));
    assert!(!r.be.grabs().contains(&true), "never grabbed: {:?}", r.be.grabs());
}

#[test]
fn a_refused_grab_is_reported_not_shown_as_captured() {
    let r = rig();
    wait(&r.h, "released", |s| s.phase == Phase::Released);
    r.be.fail_grab.store(true, Ordering::SeqCst);
    r.mock.clear_log();
    r.h.send(UiCommand::Capture);
    let s = wait(&r.h, "failure shown", |s| matches!(s.phase, Phase::AutoReleased { .. }) && s.last_error.is_some());
    let Phase::AutoReleased { reason, .. } = &s.phase else { unreachable!() };
    assert_eq!(reason, capture_ext::GRAB_FAILED);
    assert_eq!(
        copy::auto_release_text(reason, KeyPlatform::Other),
        "HIDCast could not take over the keyboard and mouse, so control stayed on this computer."
    );
    assert_eq!(s.last_error.as_deref(), Some("Could not take over the keyboard and mouse: OS error: the device is busy"));
    assert_eq!(r.h.router.mode(), Mode::Released);
    assert!(!r.be.grabs().contains(&true), "never grabbed: {:?}", r.be.grabs());
    // Keys stay here.
    r.mock.clear_log();
    r.be.tap(0x04);
    std::thread::sleep(Duration::from_millis(150));
    assert!(presses(&r.mock).is_empty(), "{:?}", presses(&r.mock));

    // Once the OS allows it, control works.
    r.be.fail_grab.store(false, Ordering::SeqCst);
    r.h.send(UiCommand::Capture);
    wait(&r.h, "captured", |s| s.phase == Phase::Captured);
    // (The release that ended the failed attempt told the backend to ungrab.)
    wait_grabs(&r.be, &[false, true]);
}
