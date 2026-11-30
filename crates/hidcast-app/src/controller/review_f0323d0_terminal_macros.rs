//! Command-layer macro keys (1–9) and the front-end.
//!
//! A macro has to be confirmed before its first run on a target, and that
//! takes a front-end that can ask. The window can. `hidcast connect` only
//! prints (`control::connect` reads notices and state and never sends a
//! `UiCommand`), and each run starts with nothing confirmed, so there a slot
//! key used to leave a confirmation request that nothing could answer: no
//! macro ever ran. Terminal mode now has no macro keys
//! (`ControllerConfig::macro_keys = false`): the command layer doesn't offer
//! them, and a slot key points to `hidcast send --macro` instead of asking.
//! In the window nothing changes.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use hidcast_capture::{CaptureBackend, EventSink, HidKey, OsKey, RawEvent, RouterConfig};
use hidcast_link::mock::MockReceiver;
use hidcast_link::{Connector, Layout};
use hidcast_proto::crypto::Psk;
use hidcast_proto::hid::usage;
use hidcast_proto::msg::HostMsg;

use super::*;

const ID: u64 = 0x1234_5678_9ABC_DEF0;
const PSK: Psk = [7; 32];

#[derive(Clone, Default)]
struct Keys {
    sink: Arc<Mutex<Option<Arc<dyn EventSink>>>>,
}

impl CaptureBackend for Keys {
    fn name(&self) -> &'static str {
        "fake"
    }
    fn start(&mut self, sink: Arc<dyn EventSink>) -> hidcast_capture::Result<()> {
        *self.sink.lock().unwrap() = Some(sink);
        Ok(())
    }
    fn set_grab(&mut self, _grab: bool) -> hidcast_capture::Result<()> {
        Ok(())
    }
    fn stop(&mut self) {}
}

impl Keys {
    fn tap(&self, u: u8) {
        let s = self.sink.lock().unwrap().clone().expect("backend started");
        s.on_event(RawEvent::Key { code: OsKey::Hid(HidKey::Keyboard(u)), down: true, repeat: false });
        std::thread::sleep(Duration::from_millis(5));
        s.on_event(RawEvent::Key { code: OsKey::Hid(HidKey::Keyboard(u)), down: false, repeat: false });
    }
    fn hotkey(&self) {
        self.tap(usage::RIGHT_ALT);
        std::thread::sleep(Duration::from_millis(20));
        self.tap(usage::RIGHT_ALT);
    }
}

struct OneRadio(MockReceiver);
#[async_trait]
impl Radio for OneRadio {
    async fn connector(&self, _rx: &ReceiverInfo) -> Result<Box<dyn Connector>, String> {
        Ok(Box::new(self.0.connector()))
    }
    async fn scan(&self, _known: &[(u64, Psk)], _dur: Duration) -> Result<Vec<ScanHit>, String> {
        Ok(vec![])
    }
}

/// `control::FixedReceivers`: the one receiver `hidcast connect` was given.
struct One;
impl ReceiverSource for One {
    fn list(&self) -> Result<Vec<ReceiverInfo>, String> {
        Ok(vec![ReceiverInfo { dev_id: ID, psk: PSK, name: "bench-1".into(), layout: Layout::EnUs, ..Default::default() }])
    }
}

struct Granted;
impl Permissions for Granted {
    fn check(&self) -> Vec<PermissionProblem> {
        vec![]
    }
}

struct Macros(Vec<MacroEntry>);
impl MacroProvider for Macros {
    fn for_target(&self, _rx: &ReceiverInfo) -> Result<Vec<MacroEntry>, String> {
        Ok(self.0.clone())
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
            panic!("timed out waiting for {what}; phase {:?}, confirm_request {:?}", s.phase, s.confirm_request);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A controller as a front-end sets it up, connected to a mock receiver.
/// The provider always offers one ordinary macro on slot 1 (no
/// `confirm = true`), so that "nothing runs" is the controller's doing and
/// not an empty list.
fn rig(macro_keys: bool) -> (ControllerHandle, MockReceiver, Keys) {
    let mock = MockReceiver::new(ID, PSK);
    let keys = Keys::default();
    let quick = MacroEntry::test("quick", Some(1), false, &["Win+R"], 0);
    let deps = Deps {
        backend: Some(Box::new(keys.clone())),
        permissions: Arc::new(Granted),
        session: Arc::new(session::NoSessionEvents),
        radio: Arc::new(OneRadio(mock.clone())),
        receivers: Arc::new(One),
        macros: Arc::new(Macros(vec![quick])),
        local: Arc::new(local::NoLocalUsb),
        // As `control::connect`: nothing kept between runs.
        app: Arc::new(NoAppStore),
    };
    let cfg = ControllerConfig {
        router: RouterConfig {
            defer_grab_until_idle: false,
            hotkey: hidcast_capture::HotkeyConfig::DoubleTap { key: HidKey::Keyboard(usage::RIGHT_ALT), window_ms: 3000 },
            tap_max_hold: Duration::from_secs(3),
            command_timeout: Duration::from_secs(30),
            ..Default::default()
        },
        initial: Some(ID),
        key_delay: Duration::from_millis(1),
        link_tweak: Some(Arc::new(|c: &mut LinkConfig| c.chord_hold = Duration::from_millis(5))),
        macro_keys,
        ..Default::default()
    };
    (Controller::spawn(cfg, deps).unwrap(), mock, keys)
}

/// The notices up to and including the first one that contains `needle`.
fn notices_until(rx: &mut mpsc::UnboundedReceiver<Notice>, needle: &str) -> Vec<String> {
    let end = Instant::now() + Duration::from_secs(5);
    let mut seen = Vec::new();
    loop {
        while let Ok(n) = rx.try_recv() {
            let hit = n.text.contains(needle);
            seen.push(n.text);
            if hit {
                return seen;
            }
        }
        if Instant::now() > end {
            panic!("no notice containing {needle:?}; got {seen:#?}");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// How often the macro's chord (Win+R) went down on the target.
fn win_r(mock: &MockReceiver) -> usize {
    mock.received().into_iter().filter(|m| matches!(m, HostMsg::Keyboard(r) if r.keys[0] == 0x15)).count()
}

/// Grab, enter the command layer, press `key` (which leaves the layer).
fn command_key(h: &ControllerHandle, keys: &Keys, key: u8) {
    keys.hotkey();
    wait(h, "captured", |s| s.phase == Phase::Captured);
    keys.hotkey();
    wait(h, "command layer", |s| s.phase == Phase::CommandLayer);
    keys.tap(key);
    wait(h, "back to captured", |s| s.phase == Phase::Captured);
}

/// Leave the grab the way a user would: the command layer, then Esc.
fn release(h: &ControllerHandle, keys: &Keys) {
    keys.hotkey();
    wait(h, "command layer", |s| s.phase == Phase::CommandLayer);
    keys.tap(usage::ESCAPE);
    wait(h, "released", |s| s.phase == Phase::Released);
}

/// `hidcast connect`: a slot key says where macros can be run, asks for
/// nothing and sends nothing, however often it is pressed.
#[test]
fn terminal_mode_slot_key_points_to_send_and_asks_nothing() {
    let (h, mock, keys) = rig(false);
    let mut notices = h.take_notices().expect("notices");
    wait(&h, "released", |s| s.phase == Phase::Released);
    for attempt in 1..=2 {
        command_key(&h, &keys, 0x1E); // "1"
        let seen = notices_until(&mut notices, "hidcast send --macro 1");
        let layer = seen.iter().find(|t| t.contains("command layer")).expect("the command layer was announced");
        assert!(!layer.contains("1-9") && !layer.contains("macro"), "attempt {attempt}: macro keys are advertised: {layer}");
        assert!(layer.contains("Del = ") && layer.contains("L = "), "the other keys are still listed: {layer}");
        assert!(seen.iter().all(|t| !t.contains("needs confirmation")), "attempt {attempt}: {seen:#?}");
        // Time for a macro that did start to show.
        std::thread::sleep(Duration::from_millis(150));
        let s = h.state();
        assert_eq!(s.confirm_request, None, "attempt {attempt}: a confirmation that nothing can give");
        assert!(s.macro_progress.is_none(), "attempt {attempt}: the macro started");
        assert_eq!(win_r(&mock), 0, "attempt {attempt}: the macro's keys were sent");
        release(&h, &keys);
    }
}

/// The other command-layer keys work in terminal mode as before.
#[test]
fn terminal_mode_keeps_the_other_command_keys() {
    let (h, mock, keys) = rig(false);
    wait(&h, "released", |s| s.phase == Phase::Released);
    command_key(&h, &keys, 0x0F); // "L": lock the target (Win+L)
    let end = Instant::now() + Duration::from_secs(5);
    while !mock.received().iter().any(|m| matches!(m, HostMsg::Keyboard(r) if r.keys[0] == 0x0F)) {
        assert!(Instant::now() < end, "the lock chord never reached the target: {:?}", mock.received());
        std::thread::sleep(Duration::from_millis(5));
    }
    release(&h, &keys);
}

/// The window: a slot key asks for the confirmation there, and once the
/// user has given it, the key runs the macro directly.
#[test]
fn window_mode_slot_key_asks_then_runs() {
    let (h, mock, keys) = rig(true);
    let mut notices = h.take_notices().expect("notices");
    wait(&h, "released", |s| s.phase == Phase::Released);

    command_key(&h, &keys, 0x1E); // "1"
    let s = wait(&h, "confirm request", |s| s.confirm_request.is_some());
    assert_eq!(s.confirm_request.as_deref(), Some("quick"));
    let seen = notices_until(&mut notices, "needs confirmation in the HIDCast window");
    assert!(seen.iter().any(|t| t.contains("command layer") && t.contains("1-9 macros")), "{seen:#?}");
    assert!(seen.iter().all(|t| !t.contains("hidcast send")), "{seen:#?}");
    assert_eq!(win_r(&mock), 0, "nothing runs before the confirmation");

    // The window's confirmation dialog: Run.
    h.send(UiCommand::RunMacro("quick".into()));
    wait(&h, "ran once", |s| s.confirm_request.is_none() && s.macro_progress.is_none() && !s.macros[0].needs_confirm);
    assert_eq!(win_r(&mock), 1);
    release(&h, &keys);

    // Confirmed on this target: now the key runs it.
    command_key(&h, &keys, 0x1E);
    let end = Instant::now() + Duration::from_secs(5);
    while win_r(&mock) < 2 {
        assert!(Instant::now() < end, "the confirmed macro did not run from its key: {:?}", mock.received());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(h.state().confirm_request, None);
    release(&h, &keys);
}
