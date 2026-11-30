//! Review f0323d0, finding D4: switching receiver while a typing job or a
//! macro runs must not leave `UiState::typing` / `UiState::macro_progress`
//! set once the old job is gone.
//!
//! These tests assert the CORRECT behaviour, so they fail while the finding
//! is real.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use hidcast_link::mock::MockReceiver;
use hidcast_link::{Connector, Layout};
use hidcast_proto::crypto::Psk;

use super::*;

const A: u64 = 0x1111_0000_0000_000A;
const B: u64 = 0x2222_0000_0000_000B;
const PSK_A: Psk = [0xA; 32];
const PSK_B: Psk = [0xB; 32];

/// One mock receiver per known receiver.
struct TwoRadios {
    a: MockReceiver,
    b: MockReceiver,
}

#[async_trait]
impl Radio for TwoRadios {
    async fn connector(&self, rx: &ReceiverInfo) -> Result<Box<dyn Connector>, String> {
        Ok(Box::new(if rx.dev_id == A { self.a.connector() } else { self.b.connector() }))
    }
    async fn scan(&self, _known: &[(u64, Psk)], _dur: Duration) -> Result<Vec<ScanHit>, String> {
        Ok(vec![])
    }
}

struct Two;
impl ReceiverSource for Two {
    fn list(&self) -> Result<Vec<ReceiverInfo>, String> {
        Ok(vec![
            ReceiverInfo { dev_id: A, psk: PSK_A, name: "desk-a".into(), layout: Layout::EnUs, ..Default::default() },
            ReceiverInfo { dev_id: B, psk: PSK_B, name: "desk-b".into(), layout: Layout::EnUs, ..Default::default() },
        ])
    }
}

struct NoPermissions;
impl Permissions for NoPermissions {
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

/// A controller with two receivers, connected to A. No capture backend:
/// everything here is driven with `UiCommand`s, as the window does.
fn rig(macros: Vec<MacroEntry>) -> ControllerHandle {
    let deps = Deps {
        backend: None,
        permissions: Arc::new(NoPermissions),
        session: Arc::new(session::NoSessionEvents),
        radio: Arc::new(TwoRadios { a: MockReceiver::new(A, PSK_A), b: MockReceiver::new(B, PSK_B) }),
        receivers: Arc::new(Two),
        macros: Arc::new(Macros(macros)),
        local: Arc::new(local::NoLocalUsb),
        app: Arc::new(NoAppStore),
    };
    let cfg = ControllerConfig {
        initial: Some(A),
        key_delay: Duration::from_millis(1),
        link_tweak: Some(Arc::new(|c: &mut LinkConfig| {
            c.backoff_min = Duration::from_millis(20);
            c.backoff_max = Duration::from_millis(50);
            c.chord_hold = Duration::from_millis(5);
        })),
        ..Default::default()
    };
    Controller::spawn(cfg, deps).unwrap()
}

fn wait(h: &ControllerHandle, what: &str, pred: impl Fn(&UiState) -> bool) -> UiState {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let s = h.state();
        if pred(&s) {
            return s;
        }
        if Instant::now() > end {
            panic!("timed out waiting for {what}; typing: {:?}, macro_progress: {:?}, target: {:?}, link_up: {}, last_error: {:?}",
                s.typing, s.macro_progress, s.target, s.link_up, s.last_error);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// True if `pred` holds at some point within `dur`.
fn becomes(h: &ControllerHandle, dur: Duration, pred: impl Fn(&UiState) -> bool) -> bool {
    let end = Instant::now() + dur;
    loop {
        if pred(&h.state()) {
            return true;
        }
        if Instant::now() > end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn on(h: &ControllerHandle, id: u64) {
    wait(h, "link up on the receiver", |s| s.target_dev_id == Some(id) && s.link_up);
}

/// Long enough that it is still being typed when the receiver is switched.
fn long_text() -> String {
    "the quick brown fox jumps over the lazy dog\n".repeat(400)
}

fn slow_macro() -> MacroEntry {
    MacroEntry::test("slow", Some(2), false, &["Win+R", "Win+R", "Win+R"], 2000)
}

fn quick_macro() -> MacroEntry {
    MacroEntry::test("quick", Some(1), false, &["Win+R"], 0)
}

fn type_long(h: &ControllerHandle) {
    h.send(UiCommand::TypeText { text: long_text(), options: Default::default(), skip_unsupported: false });
    wait(h, "typing under way", |s| s.typing.as_ref().is_some_and(|t| t.done > 0));
}

/// The review's first acceptance case: switch receiver during a long paste.
/// The old job is cancelled by the switch (`disconnect_current`), so once the
/// new receiver is connected nothing is being typed and the state must say so.
#[test]
fn switching_receiver_during_typing_clears_typing_progress() {
    let h = rig(vec![]);
    on(&h, A);
    type_long(&h);

    h.send(UiCommand::SelectReceiver(B));
    on(&h, B);

    // Generous: the cancelled job's `Job::Done` arrives within milliseconds.
    assert!(
        becomes(&h, Duration::from_secs(2), |s| s.typing.is_none()),
        "typing progress is still shown on the new receiver, 2 s after the switch: {:?}",
        h.state().typing
    );
}

/// Same, for a macro.
#[test]
fn switching_receiver_during_macro_clears_macro_progress() {
    let h = rig(vec![slow_macro()]);
    on(&h, A);
    h.send(UiCommand::RunMacro("slow".into()));
    wait(&h, "macro under way", |s| s.macro_progress.as_ref().is_some_and(|p| p.done >= 1));

    h.send(UiCommand::SelectReceiver(B));
    on(&h, B);

    assert!(
        becomes(&h, Duration::from_secs(2), |s| s.macro_progress.is_none()),
        "macro progress is still shown on the new receiver, 2 s after the switch: {:?}",
        h.state().macro_progress
    );
}

/// "Immediately start a fresh job on the new receiver": after a switch during
/// typing, a macro started on the new receiver runs, and when it finishes
/// nothing is left "in progress". Also pins the state the window gates its
/// buttons on while that macro runs: `typing` must not be set (typetext.rs:70
/// would show the typing progress row and its Stop for a macro).
#[test]
fn fresh_macro_after_switch_during_typing() {
    let h = rig(vec![slow_macro()]);
    on(&h, A);
    type_long(&h);

    h.send(UiCommand::SelectReceiver(B));
    on(&h, B);

    h.send(UiCommand::RunMacro("slow".into()));
    let s = wait(&h, "macro running on the new receiver", |s| s.macro_progress.as_ref().is_some_and(|p| p.done >= 1));
    assert!(s.last_error.is_none(), "{:?}", s.last_error);
    assert!(s.typing.is_none(), "a macro is running on the new receiver, but the old typing progress is shown too: {:?}", s.typing);
    h.send(UiCommand::CancelMacro);
    wait(&h, "macro cancelled", |s| s.macro_progress.is_none());
}

/// After a switch during a macro, typing on the new receiver: while it types,
/// `macro_progress` must not still name the old macro.
#[test]
fn fresh_typing_after_switch_during_macro() {
    let h = rig(vec![slow_macro(), quick_macro()]);
    on(&h, A);
    h.send(UiCommand::RunMacro("slow".into()));
    wait(&h, "macro under way", |s| s.macro_progress.as_ref().is_some_and(|p| p.done >= 1));

    h.send(UiCommand::SelectReceiver(B));
    on(&h, B);

    h.send(UiCommand::TypeText { text: long_text(), options: Default::default(), skip_unsupported: false });
    let s = wait(&h, "typing on the new receiver", |s| s.typing.as_ref().is_some_and(|t| t.done > 0));
    assert!(s.last_error.is_none(), "{:?}", s.last_error);
    assert!(s.macro_progress.is_none(), "typing on the new receiver, but the old macro's progress is shown too: {:?}", s.macro_progress);
    h.send(UiCommand::CancelMacro);
    wait(&h, "typing cancelled", |s| s.typing.is_none());
}

/// Control: what the controller itself does with a new job after the switch.
/// It accepts one (its `job` slot is empty), and that job's completion clears
/// both fields. So the stale state lasts until the next job *finishes*, and
/// the window is what stops the user from starting one (see the report).
/// Passes today; here to pin the extent of the bug, not as a repro.
#[test]
fn control_next_job_completion_clears_stale_progress() {
    let h = rig(vec![quick_macro()]);
    on(&h, A);
    type_long(&h);
    h.send(UiCommand::SelectReceiver(B));
    on(&h, B);
    h.send(UiCommand::RunMacro("quick".into()));
    wait(&h, "quick macro ran on B and everything cleared", |s| {
        s.typing.is_none() && s.macro_progress.is_none() && s.macros.first().is_some_and(|m| !m.needs_confirm)
    });
}

/// Control: without a switch, cancelling clears the progress (the job-ID
/// check in `Job::Done` works when the job is still registered).
#[test]
fn control_cancel_without_switch_clears_typing() {
    let h = rig(vec![]);
    on(&h, A);
    type_long(&h);
    h.send(UiCommand::CancelMacro);
    wait(&h, "typing cancelled", |s| s.typing.is_none());
}
