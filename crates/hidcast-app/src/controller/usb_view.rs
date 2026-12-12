//! The "receiver on USB" screen: when a HIDCast dongle is plugged into THIS
//! computer, the window manages it instead of showing remote control.
//! Which screen to show, and its words. UI-agnostic.

use super::local::{LocalJobKind, LocalKind};
use super::{UiState, banner};

/// Which screen the window shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiMode {
    /// Remote control of a receiver over Bluetooth.
    Remote,
    /// A dongle on this computer's USB (or a setup / update of one).
    LocalReceiver,
}

/// The screen for `s` (pure, tested).
///
/// The receiver view whenever a dongle is plugged in here or a setup /
/// update has a result to show, except while the user is in control of a
/// receiver: that stays on the remote view until control is returned.
pub fn ui_mode(s: &UiState) -> UiMode {
    if banner::is_captured(&s.phase) {
        return UiMode::Remote;
    }
    if s.local_device.is_some() || s.local_job.is_some() {
        UiMode::LocalReceiver
    } else {
        UiMode::Remote
    }
}

/// The receiver view's heading, when there is something to say: what the
/// user is looking at when that isn't one of their receivers, and what a
/// setup or update is doing. A sentence under it only for something to do
/// (or not to do) right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsbHeading {
    pub title: String,
    pub sentence: Option<String>,
    /// It reports a failure (shown in red).
    pub problem: bool,
    /// It reports that all is well (a green tick next to the title).
    pub ok: bool,
}

const MOVE_IT: &str = "Unplug it and plug it into the computer you want to control.";
const KEEP_IT: &str = "Keep it plugged in until this finishes.";
const READY: &str = "This receiver is set up. Plug it into the computer you want to control.";

fn h(title: impl Into<String>, sentence: Option<&str>) -> Option<UsbHeading> {
    Some(UsbHeading { title: title.into(), sentence: sentence.map(str::to_owned), problem: false, ok: false })
}

/// The same, for good news.
fn ok(title: impl Into<String>, sentence: Option<&str>) -> Option<UsbHeading> {
    h(title, sentence).map(|h| UsbHeading { ok: true, ..h })
}

/// The colour of the cable in the picture: what the dongle's own light
/// shows in that state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line {
    /// One of this computer's receivers (also while it is being written): amber.
    Ready,
    /// No key yet, or a key this computer doesn't have: red.
    NoKey,
    /// Nothing plugged in, or nothing HIDCast can work with.
    Grey,
}

pub fn line(s: &UiState) -> Line {
    if s.local_job.is_some() {
        return Line::Ready;
    }
    match s.local_device.as_ref().map(|d| &d.kind) {
        Some(LocalKind::Known | LocalKind::BootKnown) => Line::Ready,
        Some(LocalKind::New(_) | LocalKind::NoKey | LocalKind::UnknownKey | LocalKind::BootOther) => Line::NoKey,
        Some(LocalKind::UnsupportedBoard | LocalKind::Unreadable(_)) | None => Line::Grey,
    }
}

/// Heading by state: a job first, then what is plugged in.
pub fn heading(s: &UiState) -> Option<UsbHeading> {
    if let Some(j) = &s.local_job {
        return match (&j.outcome, j.kind) {
            (None, LocalJobKind::Update) => h("Updating firmware…", Some(KEEP_IT)),
            (None, LocalJobKind::SetUp) => h("Setting up…", Some(KEEP_IT)),
            (None, LocalJobKind::Adopt) => h("Adding it to this computer…", Some(KEEP_IT)),
            (Some(Ok(_)), LocalJobKind::SetUp) if j.replaces_key => ok("Key replaced", Some(MOVE_IT)),
            (Some(Ok(_)), LocalJobKind::SetUp | LocalJobKind::Adopt) => ok("Done", Some(MOVE_IT)),
            // Strip the trailing period from "Updated to <version> (<flavor>).".
            (Some(Ok(m)), LocalJobKind::Update) => ok(m.trim_end_matches('.'), None),
            // What went wrong is below, in full.
            (Some(Err(_)), kind) => Some(UsbHeading {
                title: if kind == LocalJobKind::Update { "Update didn't finish" } else { "Setup didn't finish" }.into(),
                sentence: None,
                problem: true,
                ok: false,
            }),
        };
    }
    let Some(d) = &s.local_device else {
        return h("No receiver plugged in", None);
    };
    match &d.kind {
        LocalKind::New(_) | LocalKind::NoKey => h("Set up this dongle", None),
        LocalKind::Known => ok("Ready to deploy", Some(READY)),
        LocalKind::BootKnown => h("In update mode", None),
        LocalKind::BootOther | LocalKind::UnknownKey => h("Receiver from another computer", None),
        LocalKind::UnsupportedBoard => h("Board not supported", Some("HIDCast has no firmware for this board.")),
        LocalKind::Unreadable(e) => Some(UsbHeading {
            title: "Can't read this receiver".into(),
            sentence: Some(format!("{}. Unplug it and plug it in again.", banner::cap_first(e.trim_end_matches('.')))),
            problem: true,
            ok: false,
        }),
    }
}

/// The name on the picture's dongle.
pub fn node(s: &UiState) -> String {
    if let Some(d) = &s.local_device {
        return match &d.kind {
            LocalKind::New(_) | LocalKind::NoKey => "New dongle".into(),
            LocalKind::UnsupportedBoard => "Unknown board".into(),
            LocalKind::Known | LocalKind::BootKnown => d.name.clone().unwrap_or_else(|| "Receiver".into()),
            _ => "Receiver".into(),
        };
    }
    s.local_job.as_ref().and_then(|j| j.device.clone()).unwrap_or_else(|| "Receiver".into())
}

pub const WINDOW_TITLE: &str = "HIDCast: receiver on USB";

#[cfg(test)]
mod tests {
    use super::super::local::{self, BootKey, BootloaderKind, BundledInfo, Detected, FwInfo, LocalJobView};
    use super::super::{KeyPlatform, Phase, ReceiverInfo, copy};
    use super::*;
    use hidcast_proto::usb::{Flavor, ResetInfo};

    fn rx(id: u64, name: &str) -> ReceiverInfo {
        ReceiverInfo { dev_id: id, psk: [1; 32], name: name.into(), ..Default::default() }
    }
    fn bundled(_: &str) -> Option<BundledInfo> {
        Some(BundledInfo { version: Some((0, 2, 0)), flavor: Some(Flavor::Release) })
    }
    fn running(id: u64, v: (u8, u8, u8)) -> Detected {
        Detected::Running {
            serial: None,
            info: Ok(FwInfo { dev_id: Some(id), version: v, flavor: Some(Flavor::Release), board: "nicenano".into(), last_reset: ResetInfo::default() }),
        }
    }
    fn boot() -> Detected {
        Detected::Bootloader { kind: BootloaderKind::Uf2, location: "/Volumes/X".into(), board: Some("nicenano".into()), model: Some("nice!nano".into()), key: BootKey::Unknown }
    }
    /// Released, connected to receiver 1 ("Line 4"); `d` plugged in here.
    fn state(d: Option<Detected>) -> UiState {
        let rs = [rx(1, "Line 4"), rx(2, "Bench")];
        UiState {
            phase: Phase::Released,
            link_up: true,
            target: Some("Line 4".into()),
            platform: KeyPlatform::Mac,
            local_device: d.and_then(|d| local::resolve(&[d], &rs, Some(1), &bundled, KeyPlatform::Mac)),
            ..UiState::default()
        }
    }
    fn job(kind: LocalJobKind, outcome: Option<Result<String, String>>) -> LocalJobView {
        LocalJobView {
            kind,
            title: String::new(),
            step: String::new(),
            percent: None,
            outcome,
            device: Some("Bench".into()),
            seen_after: false,
            finished: None,
            replaces_key: false,
        }
    }

    #[test]
    fn modes() {
        assert_eq!(ui_mode(&state(None)), UiMode::Remote, "nothing plugged in");
        assert_eq!(ui_mode(&state(Some(boot()))), UiMode::LocalReceiver, "new dongle");
        assert_eq!(ui_mode(&state(Some(running(2, (0, 2, 0))))), UiMode::LocalReceiver, "known");
        assert_eq!(ui_mode(&state(Some(running(1, (0, 2, 0))))), UiMode::LocalReceiver, "the target itself");

        // In control of Line 4 while Bench is plugged in: remote until released.
        let mut s = state(Some(running(2, (0, 2, 0))));
        for p in [Phase::Captured, Phase::CommandLayer] {
            s.phase = p;
            assert_eq!(ui_mode(&s), UiMode::Remote);
        }
        s.phase = Phase::Released;
        assert_eq!(ui_mode(&s), UiMode::LocalReceiver, "after control returns");

        // A job running while the dongle re-enumerates (not on USB for a moment).
        let mut s = state(None);
        s.local_job = Some(job(LocalJobKind::Update, None));
        assert_eq!(ui_mode(&s), UiMode::LocalReceiver, "job running");
        s.local_job = Some(job(LocalJobKind::Update, Some(Ok("Updated to 0.2.0 (release).".into()))));
        assert_eq!(ui_mode(&s), UiMode::LocalReceiver, "result, dongle restarting");

        // Unplugged (the controller drops the finished result): remote again.
        let mut s = state(Some(running(2, (0, 2, 0))));
        s.local_device = None;
        assert_eq!(ui_mode(&s), UiMode::Remote, "unplugged");
        let mut s = state(None);
        s.phase = Phase::Searching;
        assert_eq!(ui_mode(&s), UiMode::Remote, "searching resumes");
    }

    /// The cable is drawn in the colour of the dongle's own light: amber
    /// for one of this computer's receivers, red with no key or another
    /// computer's.
    #[test]
    fn line_colours() {
        assert_eq!(line(&state(None)), Line::Grey, "nothing plugged in");
        assert_eq!(line(&state(Some(running(2, (0, 2, 0))))), Line::Ready, "one of ours");
        assert_eq!(line(&state(Some(running(1, (0, 1, 0))))), Line::Ready, "whatever its firmware");
        assert_eq!(line(&state(Some(running(9, (0, 2, 0))))), Line::NoKey, "another computer's key");
        assert_eq!(line(&state(Some(boot()))), Line::NoKey, "new dongle");
        let no_key = Detected::Running {
            serial: None,
            info: Ok(FwInfo { dev_id: None, version: (0, 2, 0), flavor: Some(Flavor::Release), board: "nicenano".into(), last_reset: ResetInfo::default() }),
        };
        assert_eq!(line(&state(Some(no_key))), Line::NoKey, "firmware, no key");
        // While it is being written it is this computer's, whatever shows up.
        let mut s = state(None);
        s.local_job = Some(job(LocalJobKind::Update, None));
        assert_eq!(line(&s), Line::Ready);
    }

    #[test]
    fn headings() {
        let t = |s: &UiState| heading(s).map(|h| h.title);
        let title = |s: &UiState| t(s).expect("a heading");
        assert_eq!(title(&state(Some(boot()))), "Set up this dongle");
        let no_key = |flavor| {
            state(Some(Detected::Running {
                serial: None,
                info: Ok(FwInfo { dev_id: None, version: (0, 2, 0), flavor, board: "nicenano".into(), last_reset: ResetInfo::default() }),
            }))
        };
        assert_eq!(title(&no_key(Some(Flavor::Dev))), "Set up this dongle");
        assert_eq!(title(&no_key(Some(Flavor::Release))), "Set up this dongle");

        // One of this computer's receivers, running: shows "Ready to deploy"
        // regardless of firmware version (updates live in the firmware section).
        let ready = ok("Ready to deploy", Some("This receiver is set up. Plug it into the computer you want to control."));
        assert_eq!(heading(&state(Some(running(2, (0, 2, 0))))), ready);
        assert_eq!(heading(&state(Some(running(2, (0, 1, 0))))), ready, "an update is a button in the firmware section");

        // In update mode with a key on it: one of ours, or another computer's.
        let boot_with = |id| {
            let mut b = boot();
            if let Detected::Bootloader { key, .. } = &mut b {
                *key = BootKey::Id(id);
            }
            state(Some(b))
        };
        assert_eq!(heading(&boot_with(2)), h("In update mode", None));
        assert_eq!(node(&boot_with(2)), "Bench");
        assert_eq!(heading(&boot_with(7)), h("Receiver from another computer", None));
        assert_eq!(heading(&state(Some(running(9, (0, 2, 0))))), h("Receiver from another computer", None));

        // A setup or update: what it is doing, and the one thing to mind.
        let mut s = state(Some(running(2, (0, 1, 0))));
        for (kind, title) in [
            (LocalJobKind::Update, "Updating firmware…"),
            (LocalJobKind::SetUp, "Setting up…"),
            (LocalJobKind::Adopt, "Adding it to this computer…"),
        ] {
            s.local_job = Some(job(kind, None));
            assert_eq!(heading(&s), h(title, Some("Keep it plugged in until this finishes.")));
        }
        for kind in [LocalJobKind::SetUp, LocalJobKind::Adopt] {
            s.local_job = Some(job(kind, Some(Ok(local::ADOPTED.into()))));
            assert_eq!(heading(&s), ok("Done", Some(MOVE_IT)));
        }
        s.local_job = Some(LocalJobView { replaces_key: true, ..job(LocalJobKind::SetUp, Some(Ok("Done.".into()))) });
        assert_eq!(heading(&s), ok("Key replaced", Some(MOVE_IT)));
        s.local_job = Some(job(LocalJobKind::Update, Some(Ok("Updated to 0.2.0 (release).".into()))));
        assert_eq!(heading(&s), ok("Updated to 0.2.0 (release)", None));
        s.local_job = Some(job(LocalJobKind::Update, Some(Err("Writing failed: gone".into()))));
        assert_eq!(heading(&s), Some(UsbHeading { title: "Update didn't finish".into(), sentence: None, problem: true, ok: false }));
        s.local_job = Some(job(LocalJobKind::Adopt, Some(Err("no".into()))));
        assert_eq!(title(&s), "Setup didn't finish");

        // Something that can't be used says why.
        let mut odd = boot();
        if let Detected::Bootloader { board, .. } = &mut odd {
            *board = None;
        }
        assert_eq!(heading(&state(Some(odd))), h("Board not supported", Some("HIDCast has no firmware for this board.")));
        let unreadable = heading(&state(Some(Detected::Running { serial: None, info: Err("timed out.".into()) }))).unwrap();
        assert!(unreadable.problem);
        assert_eq!(unreadable.sentence.as_deref(), Some("Timed out. Unplug it and plug it in again."));
    }

    #[test]
    fn nodes() {
        assert_eq!(node(&state(Some(boot()))), "New dongle");
        assert_eq!(node(&state(Some(running(2, (0, 2, 0))))), "Bench");
        assert_eq!(node(&state(Some(running(9, (0, 2, 0))))), "Receiver");
        let mut s = state(None);
        s.local_job = Some(job(LocalJobKind::Update, None));
        assert_eq!(node(&s), "Bench", "remembered while it restarts");
        assert_eq!(copy::window_title(&s), "HIDCast: receiver on USB");
        assert_eq!(copy::window_title(&state(None)), "HIDCast");
    }
}
