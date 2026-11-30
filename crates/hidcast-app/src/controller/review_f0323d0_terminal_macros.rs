//! Review f0323d0, finding D5: command-layer macro slots in a front-end that
//! only prints (what `hidcast connect` is: `control::connect` reads notices
//! and state and never sends a `UiCommand`).
//!
//! CHARACTERIZATION, not a repro: this test PASSES today. The correct
//! behaviour depends on which fix is chosen (a terminal prompt, or no slots
//! in terminal mode), so there is nothing front-end-independent to assert
//! at this level. It pins the mechanism the report describes:
//!   - a slot key on a macro that has never run sets `confirm_request` and
//!     prints "needs confirmation in the HIDCast window";
//!   - nothing is sent to the target;
//!   - pressing the slot again changes nothing: `used` only grows in
//!     `run_entry`, which a print-only front-end can never reach, so this is
//!     "never runs", not only "not on first use".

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

#[test]
fn characterization_slot_macro_never_runs_without_a_window() {
    let mock = MockReceiver::new(ID, PSK);
    let keys = Keys::default();
    // An ordinary macro: no `confirm = true`.
    let quick = MacroEntry::test("quick", Some(1), false, &["Win+R"], 0);
    let deps = Deps {
        backend: Some(Box::new(keys.clone())),
        permissions: Arc::new(Granted),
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
        ..Default::default()
    };
    let h = Controller::spawn(cfg, deps).unwrap();
    let mut notices = h.take_notices().expect("notices");

    wait(&h, "released", |s| s.phase == Phase::Released);
    let mut asked = 0;
    for attempt in 1..=2 {
        keys.hotkey();
        wait(&h, "captured", |s| s.phase == Phase::Captured);
        mock.clear_log();
        keys.hotkey();
        wait(&h, "command layer", |s| s.phase == Phase::CommandLayer);
        keys.tap(0x1E); // "1"
        let s = wait(&h, "the slot key was handled", |s| s.phase == Phase::Captured && s.confirm_request.is_some());
        assert_eq!(s.confirm_request.as_deref(), Some("quick"));
        assert!(s.macro_progress.is_none(), "attempt {attempt}: the macro started");
        assert!(s.macros[0].needs_confirm, "attempt {attempt}: still unconfirmed, as nothing can confirm it");
        // The macro's chord (Win+R) never reaches the target.
        std::thread::sleep(Duration::from_millis(150));
        let pressed: Vec<_> = mock
            .received()
            .into_iter()
            .filter(|m| matches!(m, HostMsg::Keyboard(r) if r.keys[0] == 0x15))
            .collect();
        assert!(pressed.is_empty(), "attempt {attempt}: the macro's keys were sent: {pressed:?}");
        while let Ok(n) = notices.try_recv() {
            if n.text.contains("needs confirmation in the HIDCast window") {
                asked += 1;
            }
        }
        // Leave the grab the way a user would: the command layer, then Esc.
        keys.hotkey();
        wait(&h, "command layer", |s| s.phase == Phase::CommandLayer);
        keys.tap(usage::ESCAPE);
        wait(&h, "released", |s| s.phase == Phase::Released);
    }
    assert_eq!(asked, 2, "each attempt printed the same pointer to a window");
}
