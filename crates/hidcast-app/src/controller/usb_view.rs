//! The "receiver on USB" screen: when a HIDCast dongle is plugged into THIS
//! computer, the window manages it instead of showing remote control.
//! Which screen to show, and its words. UI-agnostic.

use super::local::{LocalJobKind, LocalKind, UpdatePath};
use super::{UiState, banner, copy};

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

/// The receiver view's heading and the one sentence under it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsbHeading {
    pub title: String,
    pub sentence: Option<String>,
    /// The sentence reports a failure (shown in red).
    pub problem: bool,
}

const MOVE_IT: &str = "Unplug it and plug it into the computer you want to control.";

fn h(title: impl Into<String>, sentence: Option<String>) -> UsbHeading {
    UsbHeading { title: title.into(), sentence, problem: false }
}

/// Heading by state: a job first, then what is plugged in.
pub fn heading(s: &UiState) -> UsbHeading {
    let host = copy::host(s.platform);
    if let Some(j) = &s.local_job {
        return match (&j.outcome, j.kind) {
            (None, LocalJobKind::Update) => h("Updating firmware…", Some("Keep it plugged in until this finishes.".into())),
            (None, LocalJobKind::SetUp) => h("Setting up…", Some("Keep it plugged in until this finishes.".into())),
            (None, LocalJobKind::Adopt) => h("Adding it to this computer…", Some("Keep it plugged in until this finishes.".into())),
            (Some(Ok(_)), LocalJobKind::SetUp | LocalJobKind::Adopt) => h("Done", Some(MOVE_IT.into())),
            (Some(Ok(_)), LocalJobKind::Update) => h("Ready", Some(MOVE_IT.into())),
            (Some(Err(e)), kind) => UsbHeading {
                title: if kind == LocalJobKind::Update { "Update didn't finish" } else { "Setup didn't finish" }.into(),
                sentence: Some(e.clone()),
                problem: true,
            },
        };
    }
    let Some(d) = &s.local_device else {
        return h("No receiver plugged in", None);
    };
    match &d.kind {
        LocalKind::New(_) => h("Set up this dongle", Some("It's in update mode, ready for HIDCast. Name it, then set it up.".into())),
        LocalKind::BootKnown => {
            let name = d.name.as_deref().map(copy::target_label).unwrap_or_else(|| "Receiver".into());
            h(name, Some(format!("Set up on {host}, and in update mode now, ready for a firmware update.")))
        }
        LocalKind::BootOther => h(
            "Receiver from another computer",
            Some(format!("It's in update mode. Use it from {host} too, or set it up again with a new key.")),
        ),
        LocalKind::NoKey if d.update_path == UpdatePath::Manual => {
            h("Set up this dongle", Some("It runs HIDCast but has no key yet. Put it in update mode to set it up.".into()))
        }
        LocalKind::NoKey => h("Set up this dongle", Some("It runs HIDCast but has no key yet. Name it, then set it up.".into())),
        LocalKind::Known => {
            let name = d.name.as_deref().map(copy::target_label).unwrap_or_else(|| "Receiver".into());
            if d.update_recommended && d.can_write() {
                h(name, Some(format!("Firmware {} is ready to install.", d.bundled_text())))
            } else if d.reset_problem {
                UsbHeading {
                    title: name,
                    sentence: Some("It last restarted after a firmware fault. Please report it; the details are below.".into()),
                    problem: true,
                }
            } else {
                h(name, Some(format!("Set up on {host}. {MOVE_IT}")))
            }
        }
        LocalKind::UnknownKey if d.update_path == UpdatePath::Manual => h(
            "Receiver from another computer",
            Some(format!("It was set up on another computer. To use it from {host}, put it in update mode first.")),
        ),
        LocalKind::UnknownKey => h(
            "Receiver from another computer",
            Some(format!("It was set up on another computer. Use it from {host} too, or set it up again with a new key.")),
        ),
        LocalKind::UnsupportedBoard => h("Board not supported", Some("It's in update mode, but HIDCast has no firmware for this board.".into())),
        LocalKind::Unreadable(e) => UsbHeading {
            title: "Can't read this receiver".into(),
            sentence: Some(format!("{}. Unplug it and plug it in again.", banner::cap_first(e.trim_end_matches('.')))),
            problem: true,
        },
    }
}

/// The illustration's dongle node: (name, small label).
pub fn node(s: &UiState) -> (String, &'static str) {
    if let Some(d) = &s.local_device {
        return match &d.kind {
            LocalKind::New(_) => ("New dongle".into(), "In update mode"),
            LocalKind::BootKnown => (d.name.clone().unwrap_or_else(|| "Receiver".into()), "In update mode"),
            LocalKind::BootOther => ("Receiver".into(), "In update mode"),
            LocalKind::UnsupportedBoard => ("Unknown board".into(), "In update mode"),
            LocalKind::NoKey => ("New dongle".into(), "Plugged in here"),
            LocalKind::Known => (d.name.clone().unwrap_or_else(|| "Receiver".into()), "Plugged in here"),
            _ => ("Receiver".into(), "Plugged in here"),
        };
    }
    let name = s.local_job.as_ref().and_then(|j| j.device.clone()).unwrap_or_else(|| "Receiver".into());
    (name, "Plugged in here")
}

pub const WINDOW_TITLE: &str = "HIDCast: receiver on USB";

#[cfg(test)]
mod tests {
    use super::super::local::{self, BootKey, BootloaderKind, BundledInfo, Detected, FwInfo, LocalJobView};
    use super::super::{KeyPlatform, Phase, ReceiverInfo};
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

    #[test]
    fn headings() {
        let t = |s: &UiState| heading(s).title;
        assert_eq!(t(&state(Some(boot()))), "Set up this dongle");
        assert_eq!(t(&state(Some(Detected::Running {
            serial: None,
            info: Ok(FwInfo { dev_id: None, version: (0, 2, 0), flavor: None, board: "nicenano".into(), last_reset: ResetInfo::default() }),
        }))), "Set up this dongle");

        // In update mode with a key on it: one of ours, or another computer's.
        let boot_with = |id| {
            let mut b = boot();
            if let Detected::Bootloader { key, .. } = &mut b {
                *key = BootKey::Id(id);
            }
            state(Some(b))
        };
        assert_eq!(t(&boot_with(2)), "Bench");
        assert_eq!(node(&boot_with(2)), ("Bench".into(), "In update mode"));
        assert_eq!(heading(&boot_with(7)), UsbHeading {
            title: "Receiver from another computer".into(),
            sentence: Some("It's in update mode. Use it from this Mac too, or set it up again with a new key.".into()),
            problem: false,
        });
        let mut adopting = boot_with(7);
        adopting.local_job = Some(job(LocalJobKind::Adopt, None));
        assert_eq!(t(&adopting), "Adding it to this computer…");
        adopting.local_job = Some(job(LocalJobKind::Adopt, Some(Ok(local::ADOPTED.into()))));
        assert_eq!(t(&adopting), "Done");

        let known = state(Some(running(2, (0, 2, 0))));
        assert_eq!(heading(&known), UsbHeading {
            title: "Bench".into(),
            sentence: Some("Set up on this Mac. Unplug it and plug it into the computer you want to control.".into()),
            problem: false,
        });
        let mut crash = Detected::Running {
            serial: None,
            info: Ok(FwInfo {
                dev_id: Some(2),
                version: (0, 2, 0),
                flavor: Some(Flavor::Release),
                board: "nicenano".into(),
                last_reset: ResetInfo { resetreas: ResetInfo::DOG, panic: false },
            }),
        };
        let c = heading(&state(Some(crash.clone())));
        assert!(c.problem);
        assert!(c.sentence.unwrap().starts_with("It last restarted after a firmware fault."));
        if let Detected::Running { info: Ok(i), .. } = &mut crash {
            i.version = (0, 1, 0);
        }
        assert!(!heading(&state(Some(crash))).problem, "an update comes first");
        let upd = state(Some(running(2, (0, 1, 0))));
        assert_eq!(heading(&upd).sentence.unwrap(), "Firmware 0.2.0 (release) is ready to install.");
        // An app carrying development firmware doesn't offer it to a
        // receiver on release firmware.
        let mut s = state(None);
        let dev_app = |_: &str| Some(BundledInfo { version: Some((0, 3, 0)), flavor: Some(Flavor::Dev) });
        s.local_device = local::resolve(&[running(2, (0, 2, 0))], &[rx(2, "Bench")], None, &dev_app, KeyPlatform::Mac);
        assert_eq!(
            heading(&s).sentence.unwrap(),
            "Set up on this Mac. Unplug it and plug it into the computer you want to control."
        );
        // A receiver named like the app reads as a receiver.
        let mut s = state(None);
        s.local_device = local::resolve(&[running(3, (0, 2, 0))], &[rx(3, "HIDCast 2")], None, &bundled, KeyPlatform::Mac);
        assert_eq!(t(&s), "HIDCast 2 receiver");

        // Release firmware and no key for it here: only its button gets it
        // into update mode, and the heading says that comes first.
        let unknown = state(Some(running(9, (0, 2, 0))));
        assert_eq!(unknown.local_device.as_ref().unwrap().update_path, local::UpdatePath::Manual);
        assert_eq!(heading(&unknown), UsbHeading {
            title: "Receiver from another computer".into(),
            sentence: Some("It was set up on another computer. To use it from this Mac, put it in update mode first.".into()),
            problem: false,
        });
        // Development firmware takes the request over USB: both choices right away.
        let mut dev = running(9, (0, 2, 0));
        if let Detected::Running { info: Ok(i), .. } = &mut dev {
            i.flavor = Some(Flavor::Dev);
        }
        assert_eq!(heading(&state(Some(dev))), UsbHeading {
            title: "Receiver from another computer".into(),
            sentence: Some("It was set up on another computer. Use it from this Mac too, or set it up again with a new key.".into()),
            problem: false,
        });
        let no_key = |flavor| {
            state(Some(Detected::Running {
                serial: None,
                info: Ok(FwInfo { dev_id: None, version: (0, 2, 0), flavor, board: "nicenano".into(), last_reset: ResetInfo::default() }),
            }))
        };
        assert_eq!(heading(&no_key(Some(Flavor::Dev))).sentence.unwrap(), "It runs HIDCast but has no key yet. Name it, then set it up.");
        assert_eq!(
            heading(&no_key(Some(Flavor::Release))).sentence.unwrap(),
            "It runs HIDCast but has no key yet. Put it in update mode to set it up."
        );

        let mut s = state(Some(running(2, (0, 1, 0))));
        s.local_job = Some(job(LocalJobKind::Update, None));
        assert_eq!(t(&s), "Updating firmware…");
        s.local_job = Some(job(LocalJobKind::SetUp, None));
        assert_eq!(t(&s), "Setting up…");
        s.local_job = Some(job(LocalJobKind::SetUp, Some(Ok("Done. Unplug it and plug it into the computer you want to control.".into()))));
        assert_eq!(heading(&s), h("Done", Some("Unplug it and plug it into the computer you want to control.".into())));
        s.local_job = Some(job(LocalJobKind::Update, Some(Ok("Updated to 0.2.0 (release).".into()))));
        assert_eq!(t(&s), "Ready");
        assert_eq!(heading(&s).sentence.unwrap(), MOVE_IT);
        s.local_job = Some(job(LocalJobKind::Update, Some(Err("Writing failed: gone".into()))));
        let e = heading(&s);
        assert!(e.problem);
        assert_eq!(e.title, "Update didn't finish");
    }

    #[test]
    fn nodes() {
        assert_eq!(node(&state(Some(boot()))), ("New dongle".into(), "In update mode"));
        assert_eq!(node(&state(Some(running(2, (0, 2, 0))))), ("Bench".into(), "Plugged in here"));
        assert_eq!(node(&state(Some(running(9, (0, 2, 0))))), ("Receiver".into(), "Plugged in here"));
        let mut s = state(None);
        s.local_job = Some(job(LocalJobKind::Update, None));
        assert_eq!(node(&s).0, "Bench", "remembered while it restarts");
        assert_eq!(copy::window_title(&s), "HIDCast: receiver on USB");
        assert_eq!(copy::window_title(&state(None)), "HIDCast");
    }
}
