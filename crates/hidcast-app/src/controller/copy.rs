//! Words for the app window (and later the mobile apps): plain, active,
//! from the user's side. No UI toolkit types. The terminal front-end's
//! status words are in [`super::banner`].
//!
//! Vocabulary: "receiver" (the dongle), "this Mac" / "this computer" (the
//! host), "control" (where the keyboard and mouse go). The same two verbs
//! everywhere: "Take control" and "Return control".

use hidcast_capture::HotkeyConfig;
use hidcast_proto::msg::DeviceStatus;

use super::session::Away;
use super::target::{self, TargetOs};
use super::{KeyPlatform, Phase, UiState, banner, capture_ext};

pub const TAKE_CONTROL: &str = "Take control";
pub const RETURN_CONTROL: &str = "Return control";
/// The primary button while control is waiting for keys to be let go.
pub const CANCEL: &str = "Cancel";

/// The grab toggle as keycaps: `["Right ⌥", "Right ⌥"]` for a double tap,
/// `["Ctrl", "Alt", "Space"]` for a chord.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct HotkeyCaps {
    pub keys: Vec<String>,
    /// Press the (single) key twice; `keys` then holds it twice.
    pub double_tap: bool,
}

impl HotkeyCaps {
    /// One compact cap for tight spots (macro slots): "⌥⌥", "Alt Alt", "Ctrl+Alt+Space".
    pub fn compact(&self) -> String {
        if self.double_tap {
            let k = self.keys.first().map(String::as_str).unwrap_or("");
            let sym = k.strip_prefix("Right ").or_else(|| k.strip_prefix("Left ")).unwrap_or(k);
            if sym.chars().count() == 1 { format!("{sym}{sym}") } else { format!("{sym} {sym}") }
        } else {
            self.keys.join("+")
        }
    }
}

/// One key name as printed on a keycap.
pub fn cap_label(token: &str, p: KeyPlatform) -> String {
    let long = banner::key_label(token, p);
    if p == KeyPlatform::Mac {
        for word in [" Option", " Control", " Command", " Shift"] {
            if let Some(s) = long.strip_suffix(word) {
                return s.to_string();
            }
        }
    }
    long
}

pub fn hotkey_caps(h: &HotkeyConfig, p: KeyPlatform) -> HotkeyCaps {
    let raw = h.to_string();
    match raw.strip_prefix("double-tap ") {
        Some(key) => {
            let k = cap_label(key, p);
            HotkeyCaps { keys: vec![k.clone(), k], double_tap: true }
        }
        None => HotkeyCaps { keys: raw.split('+').map(|t| cap_label(t, p)).collect(), double_tap: false },
    }
}

/// "this Mac" / "this computer" (lower case, for the middle of a sentence).
pub fn host(p: KeyPlatform) -> &'static str {
    if p == KeyPlatform::Mac { "this Mac" } else { "this computer" }
}

/// "This Mac" / "This computer" (route diagram node).
pub fn host_title(p: KeyPlatform) -> &'static str {
    if p == KeyPlatform::Mac { "This Mac" } else { "This computer" }
}

/// Whether a receiver name could be mistaken for the app ("HIDCast",
/// "HIDCast 2", the default names from `hidcast flash`).
pub fn shares_app_name(name: &str) -> bool {
    name.trim().to_lowercase().starts_with("hidcast")
}

/// The receiver as a label (headings, lists): its name, or "HIDCast
/// receiver" when the bare name would read as the app.
pub fn target_label(name: &str) -> String {
    if shares_app_name(name) { format!("{name} receiver") } else { name.to_string() }
}

/// The receiver in the middle of a sentence: its name, or "the HIDCast
/// receiver" ("Everything you type goes to the HIDCast receiver.").
pub fn target_phrase(name: &str) -> String {
    if shares_app_name(name) { format!("the {name} receiver") } else { name.to_string() }
}

fn target(s: &UiState) -> String {
    match &s.target {
        Some(t) => target_phrase(t),
        None => "the receiver".into(),
    }
}

/// How the hero's heading reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Plain,
    /// All is well (a green tick next to it).
    Ok,
    /// Something went wrong (a red warning sign next to it).
    Problem,
}

/// The hero's heading: what the state is, in a few words. The receiver
/// view's headings ([`super::usb_view::heading`]) read the same way
/// ("Ready to deploy" there, "Ready to control" here).
pub fn hero_heading(s: &UiState) -> (String, Tone) {
    let plain = |t: &str| (t.to_string(), Tone::Plain);
    match &s.phase {
        Phase::NoReceivers => plain("No receiver chosen"),
        // Found, but it holds no key or another computer's (the red line).
        Phase::Searching if s.link_refused => ("The receiver has a different key".into(), Tone::Problem),
        Phase::Searching if s.search_long => plain("Receiver not found"),
        Phase::Searching => plain("Looking for the receiver…"),
        Phase::Connecting => plain("Connecting…"),
        Phase::Released if s.link_up && s.capture.running && s.control_blocked.is_none() => ("Ready to control".into(), Tone::Ok),
        Phase::Released if s.link_up => plain("Connected"),
        Phase::Released => plain("Not connected"),
        Phase::Pending => plain("Waiting to take control"),
        // The command layer is one key long: only the line under the button
        // changes for it ([`command_line`]).
        Phase::Captured | Phase::CommandLayer => (format!("Controlling {}", target(s)), Tone::Plain),
        // Control never left this computer in these two.
        Phase::AutoReleased { reason, .. } if matches!(reason.as_str(), capture_ext::PENDING_TIMEOUT | capture_ext::GRAB_FAILED) => {
            ("Control did not start".into(), Tone::Problem)
        }
        Phase::AutoReleased { .. } => (format!("Control returned to {}", host(s.platform)), Tone::Problem),
    }
}

/// The target computer as the route node names it.
pub fn os_node_label(os: TargetOs) -> Option<&'static str> {
    Some(match os {
        TargetOs::Unknown => return None,
        TargetOs::Windows => "Windows PC",
        TargetOs::MacOs => "Mac",
        TargetOs::Linux => "Linux PC",
        TargetOs::Ios => "iPad/iPhone",
        TargetOs::Bios => "In BIOS/UEFI",
    })
}

/// The OS label the node shows, if any: the override, or (while connected)
/// what the receiver detected. Unknown / old firmware: none.
fn node_os(s: &UiState) -> Option<&'static str> {
    if s.os_override.is_none() && !s.link_up {
        return None;
    }
    os_node_label(s.effective_os)
}

/// The receiver node's small second line in the route diagram: the target
/// computer's system once it is known, nothing otherwise (the heading says
/// what is going on).
pub fn target_node_label(s: &UiState) -> &'static str {
    match s.phase {
        Phase::Searching | Phase::Connecting => "",
        _ => node_os(s).unwrap_or(""),
    }
}

/// Tooltip on the receiver node: why the last connection attempt failed,
/// or where the OS label comes from.
pub fn target_node_tip(s: &UiState) -> Option<String> {
    if let Some(d) = s.link_detail.as_ref().filter(|_| !s.link_up) {
        return Some(format!("Last try: {d}"));
    }
    if target_node_label(s).is_empty() {
        return None;
    }
    Some(if s.os_override.is_some() { "Set in settings.".into() } else { "Detected from USB. Change in settings.".into() })
}

/// A "Target computer" choice: `None` = "Automatic".
pub fn os_choice(o: Option<TargetOs>) -> &'static str {
    match o {
        None => "Automatic",
        Some(TargetOs::MacOs) => "Mac",
        Some(o) => target::os_name(o),
    }
}

/// The line under the "Target computer" choices: what the receiver
/// detected, once it has. Empty until then (the choice shown needs no
/// explaining).
pub fn os_choice_note(detected: Option<TargetOs>) -> String {
    match detected {
        Some(TargetOs::Unknown) => "Detected: not sure, so HIDCast uses the Windows keys.".to_string(),
        Some(o) => format!("Detected: {}.", target::os_name(o)),
        None => String::new(),
    }
}

const READY: &str = "Take control to use this keyboard and mouse on the other computer.";
const CONTROLLING: &str = "This keyboard and mouse now work on the other computer.";

/// The one sentence under the hero's heading: what to do next, what is
/// under way, or why control can't be taken or came back. `None` when the
/// heading says it all.
pub fn link_line(s: &UiState) -> Option<String> {
    let t = target(s);
    Some(match &s.phase {
        Phase::NoReceivers if s.receivers.is_empty() => return None,
        Phase::NoReceivers => "Choose a receiver to control.".into(),
        // The heading says it; the details are in the node's tooltip.
        Phase::Searching if s.link_refused => "Plug it into this computer to set it up again.".into(),
        Phase::Searching if s.search_long => "Is it plugged in and nearby?".into(),
        Phase::Searching => return None,
        Phase::Connecting => return None,
        // Why Take control is off right now.
        Phase::Released if s.control_blocked.is_some() => s.control_blocked.clone().unwrap_or_default(),
        Phase::Released if s.link_up && s.capture.running => READY.into(),
        Phase::Released => return None,
        // Why control came back.
        Phase::AutoReleased { reason, .. } => auto_release_text(reason, s.platform),
        Phase::Pending => format!("Let go of all keys and mouse buttons to control {t}."),
        Phase::Captured | Phase::CommandLayer if !s.link_up => {
            format!("Bluetooth link lost. Control returns to {} in 2 s unless it reconnects.", host(s.platform))
        }
        Phase::Captured | Phase::CommandLayer => CONTROLLING.into(),
    })
}

/// Why the grab ended on its own, as a full sentence.
pub fn auto_release_text(reason: &str, p: KeyPlatform) -> String {
    let what = match reason {
        "the link to the receiver was lost" => "Bluetooth link lost".to_string(),
        "maximum capture time reached" => "The time limit for control ran out".to_string(),
        "the OS turned input capture off" => {
            if p == KeyPlatform::Mac { "macOS turned input capture off".into() } else { "The system turned input capture off".into() }
        }
        r if r.starts_with("released by HIDCast") => "HIDCast stopped control (an error, or quitting)".into(),
        // Control never left this computer in these two.
        capture_ext::PENDING_TIMEOUT => {
            return "Control did not start because a key or mouse button stayed down. Let go of everything, then try again.".into();
        }
        capture_ext::GRAB_FAILED => {
            return format!("HIDCast could not take over the keyboard and mouse, so control stayed on {}.", host(p));
        }
        // Already a full explanation (e.g. the receiver is plugged in here).
        r if r.ends_with('.') => return r.to_string(),
        r => {
            let mut c = r.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        }
    };
    format!("{what}, so control returned to {}.", host(p))
}

/// Why Take control and the shortcut are off while the session is not the
/// user's to type in (see [`super::session`]).
pub fn session_blocked(a: Away, p: KeyPlatform) -> String {
    match a {
        Away::Locked => format!("{} is locked. Unlock it to take control.", host_title(p)),
        Away::Inactive => format!("Another session is in front on {}. Switch back to yours to take control.", host(p)),
        Away::Sleeping => format!("{} is going to sleep.", host_title(p)),
    }
}

/// Why control came back when the session went away. Shown once the user
/// is back, as the reason of the auto-release banner (a full sentence, so
/// [`auto_release_text`] leaves it as it is).
pub fn session_returned(a: Away, p: KeyPlatform) -> String {
    match a {
        Away::Locked => format!("{} was locked, so control returned to it.", host_title(p)),
        Away::Inactive => format!("You switched to another session, so control returned to {}.", host(p)),
        Away::Sleeping => format!("{} went to sleep, so control returned to it.", host_title(p)),
    }
}

/// Why keys sent now would not reach the target computer, going by what the
/// receiver last reported about its USB side. `None`: nothing known to be
/// in the way (also when it has not reported anything).
///
/// Short on purpose: these end a one-line notice ("Screenshot was not sent.
/// The target computer is asleep.").
pub fn target_unreachable(usb: Option<DeviceStatus>) -> Option<&'static str> {
    let u = usb?;
    if !u.usb_configured {
        Some("The receiver is not plugged into a running computer.")
    } else if u.usb_suspended {
        Some("The target computer is asleep.")
    } else {
        None
    }
}

/// The receiver reported that its target is asleep.
pub fn asleep(usb: Option<DeviceStatus>) -> bool {
    usb.is_some_and(|u| u.usb_configured && u.usb_suspended)
}

/// Why nothing can be sent to the target now, and nothing sent would change
/// that: [`target_unreachable`], except a sleeping target that the receiver
/// can wake (a key wakes it, as on its own keyboard). The buttons that send
/// are off while this says why.
pub fn send_blocked(s: &UiState) -> Option<&'static str> {
    if asleep(s.usb) && s.can_wake { None } else { target_unreachable(s.usb) }
}

/// The target was asked to wake up and did not within the time it gets.
pub const DID_NOT_WAKE: &str = "The target computer did not wake up.";
/// Text or a macro for a sleeping target: it is woken, and nothing is sent.
pub const WAKING: &str = "The target computer was asleep and is waking up.";

/// The target woke up for `keys` (a button's name), but was not taking keys
/// yet when they followed.
pub fn just_woke(keys: &str) -> String {
    format!("The target computer just woke up. Send {keys} again.")
}

/// A key combination sent from the window, as the user knows it: the name
/// on the button they pressed ("Screenshot"), else the keys in the words of
/// the target's keyboard ("Shift+Cmd+4" for a Mac, not "Shift+Win+4").
pub fn sent_keys_name(keys: &[hidcast_capture::HidKey], os: TargetOs) -> String {
    if let Some(k) = hidcast_macros::soft_keys(os).into_iter().find(|k| k.keys() == keys) {
        return k.label.to_string();
    }
    let mac = hidcast_macros::KeySet::for_os(os) == hidcast_macros::KeySet::Mac;
    keys.iter()
        .map(|k| match (mac, hidcast_macros::key_name(*k).as_str()) {
            (true, "Win") => "Cmd".to_string(),
            (true, "RWin") => "RCmd".to_string(),
            (true, "Alt") => "Option".to_string(),
            (true, "AltGr") => "ROption".to_string(),
            (_, name) => name.to_string(),
        })
        .collect::<Vec<_>>()
        .join("+")
}

/// What to say when the receiver did not confirm that keys reached the
/// target: the reason if its USB state gives one, else what to do about not
/// knowing.
pub fn not_delivered(usb: Option<DeviceStatus>) -> &'static str {
    target_unreachable(usb).unwrap_or("Check what arrived on the target computer before sending again.")
}

/// The same for one key combination (`keys`: a button's name), short enough
/// for one line of the window.
pub fn keys_unconfirmed(keys: &str, usb: Option<DeviceStatus>) -> String {
    match target_unreachable(usb) {
        Some(why) => format!("{keys} did not go through. {why}"),
        None => format!("{keys} may not have arrived. Check before sending it again."),
    }
}

/// Window title: "HIDCast", "HIDCast: controlling Line 4", or "HIDCast:
/// receiver on USB".
pub fn window_title(s: &UiState) -> String {
    if banner::is_captured(&s.phase) {
        format!("HIDCast: controlling {}", target(s))
    } else if super::usb_view::ui_mode(s) == super::usb_view::UiMode::LocalReceiver {
        super::usb_view::WINDOW_TITLE.into()
    } else {
        "HIDCast".into()
    }
}

/// Command-layer keys: (cap, what it does), in the target's terms.
pub fn command_keys(s: &UiState) -> Vec<(String, String)> {
    let del = if s.platform == KeyPlatform::Mac { "⌫" } else { "Del" };
    vec![
        (del.to_string(), hidcast_macros::del_key(s.effective_os).label.to_string()),
        ("L".to_string(), hidcast_macros::lock_key(s.effective_os).label.to_string()),
        ("1–9".to_string(), "Run a macro".to_string()),
        ("Esc".to_string(), RETURN_CONTROL.to_string()),
    ]
}

/// The command layer in the window, on the line under the button: the way
/// back first (the line before it ended in "then Esc"), short enough for
/// the narrowest window.
pub fn command_line(s: &UiState) -> Vec<(String, String)> {
    let mut keys = command_keys(s);
    if let Some(i) = keys.iter().position(|(k, _)| k == "Esc") {
        let esc = keys.remove(i);
        keys.insert(0, esc);
    }
    for (k, what) in &mut keys {
        if k == "1–9" {
            *what = "Macro".into();
        }
    }
    keys
}

/// Overlay pill: the words before the keycaps. `None`: no pill. The pill
/// means "what you type goes to the target", so there is none while control
/// is only pending.
pub fn overlay_lead(s: &UiState) -> Option<String> {
    match s.phase {
        Phase::Captured => Some(format!("Controlling {}. {RETURN_CONTROL}:", target(s))),
        Phase::CommandLayer => {
            Some(format!("{}: press one key", s.target.as_deref().map(target_label).unwrap_or_else(|| "Receiver".into())))
        }
        _ => None,
    }
}

/// The pill while control is about to come back: the link dropped. `None`:
/// the ordinary pill.
pub fn overlay_problem(s: &UiState) -> Option<String> {
    (banner::is_captured(&s.phase) && !s.link_up).then(|| link_line(s)).flatten()
}

/// What the pill's alerts go by: the part of the state whose changes are
/// worth telling someone who is not looking at the window.
#[derive(Clone, Debug, PartialEq)]
pub struct AlertView {
    phase: Phase,
    link_up: bool,
    target: Option<String>,
    platform: KeyPlatform,
    /// The receiver view is showing: a dongle is plugged in here, and what
    /// the link does then is no news.
    local: bool,
    /// The link is dropped while "Pair a phone" is open: asked for, so no
    /// news either.
    paused: bool,
}

impl AlertView {
    pub fn of(s: &UiState) -> Self {
        AlertView {
            phase: s.phase.clone(),
            link_up: s.link_up,
            target: s.target.clone(),
            platform: s.platform,
            local: super::usb_view::ui_mode(s) == super::usb_view::UiMode::LocalReceiver,
            paused: s.pairing.as_ref().is_some_and(|p| p.link_paused),
        }
    }
}

/// A short message in the pill at the top of the screen, gone after `secs`.
#[derive(Clone, Debug, PartialEq)]
pub struct PillAlert {
    pub text: String,
    /// [`Tone::Ok`] (green) or [`Tone::Problem`] (red).
    pub tone: Tone,
    pub secs: f32,
}

/// The longest text the pill shows whole.
const PILL_CHARS: usize = 80;

/// The alert for the step from `was` to `now`, if it is one: control came
/// back (and why, when nobody asked for it), the connection to the receiver
/// was lost, or is there again.
pub fn pill_alert(was: &AlertView, now: &AlertView) -> Option<PillAlert> {
    let captured = |v: &AlertView| banner::is_captured(&v.phase);
    let auto = |v: &AlertView| matches!(v.phase, Phase::AutoReleased { .. });
    let target = || now.target.as_deref().map(target_phrase).unwrap_or_else(|| "the receiver".into());
    let alert = |text: String, tone, secs| Some(PillAlert { text, tone, secs });
    if let (Phase::AutoReleased { reason, .. }, false) = (&now.phase, auto(was)) {
        // The full sentence where it fits, else what the window's heading says.
        let full = auto_release_text(reason, now.platform);
        let text = if full.chars().count() <= PILL_CHARS {
            full
        } else if matches!(reason.as_str(), capture_ext::PENDING_TIMEOUT | capture_ext::GRAB_FAILED) {
            "Control did not start".into()
        } else {
            format!("Control returned to {}", host(now.platform))
        };
        return alert(text, Tone::Problem, 5.);
    }
    if captured(was) && !captured(now) && !auto(now) {
        return alert(format!("Control returned to {}", host(now.platform)), Tone::Ok, 2.5);
    }
    // The link, for the receiver that was already chosen. A drop while in
    // control is the pill's own red text, then the auto-release above.
    if was.target != now.target || now.local || now.paused || captured(now) || auto(now) {
        return None;
    }
    match (was.link_up, now.link_up) {
        (true, false) => alert(format!("Lost the connection to {}", target()), Tone::Problem, 4.),
        (false, true) => alert(format!("Connected to {}", target()), Tone::Ok, 2.5),
        _ => None,
    }
}

// ------------------------------------------------------------ key backup ---

/// In the dialog that asks for a new backup's password.
pub const BACKUP_WARNING: &str = "Anyone with the file and the password can control those computers, until each receiver is given a new key. A forgotten password can't be recovered.";

/// With a phone-pairing invite, wherever one is shown. `name`: the receiver.
pub fn pair_warning(name: &str) -> String {
    format!("This QR code is the key: anyone who scans or photographs it can control “{name}”, until its receiver is given a new key.")
}

/// Under the QR code: where to scan it.
pub const PAIR_SCAN: &str = "Scan it in HIDCast on the phone, under Add a receiver.";

/// In place of the QR code once a phone has connected.
pub const PAIR_CONNECTED: &str = "Paired with your phone";

/// Under [`PAIR_CONNECTED`]: what to do next. `name`: the receiver, which
/// is plugged into this computer (only then is a connection seen at all).
/// It either moves to the computer to control, or stays to control this
/// one from the phone. For that HIDCast has to go: it would take the
/// receiver's one connection back from the phone, and capture what the
/// receiver types here.
pub fn pair_connected(name: &str, p: KeyPlatform) -> String {
    let (host, quit) = (host(p), if p == KeyPlatform::Mac { "quit" } else { "close" });
    format!("Unplug “{name}” and plug it into the computer you want to control. To control {host} from the phone, leave it plugged in and {quit} HIDCast.")
}

/// The button that ends the app, next to [`pair_connected`].
pub fn quit_app(p: KeyPlatform) -> &'static str {
    if p == KeyPlatform::Mac { "Quit HIDCast" } else { "Close HIDCast" }
}

/// In the dialog that asks for a backup's password to load it.
pub const BACKUP_LOAD_WHAT: &str = "Receivers that aren't saved on this computer yet are added. The ones saved here stay as they are.";

/// What a new backup will hold.
pub fn backup_holds(receivers: usize) -> String {
    match receivers {
        1 => "The file will hold the key of your 1 saved receiver.".into(),
        n => format!("The file will hold the keys of your {n} saved receivers."),
    }
}

/// Why the two entries for a new backup's password can't be used, if so.
pub fn backup_password_problem(password: &str, again: &str) -> Option<&'static str> {
    if password.chars().count() < hidcast_core::backup::MIN_PASSWORD_CHARS {
        Some("Use at least 8 characters.")
    } else if password != again {
        Some("The two passwords are different.")
    } else {
        None
    }
}

/// Signal strength 0–4 from a scan RSSI (`None` = unknown).
// The top bar now uses the live `UiState::signal_bars`; this one is left for
// scan RSSI (e.g. the receiver picker).
#[allow(dead_code)]
pub fn signal_bars(rssi: Option<i16>) -> Option<u8> {
    rssi.map(|r| match r {
        r if r >= -60 => 4,
        r if r >= -70 => 3,
        r if r >= -80 => 2,
        _ => 1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_passwords() {
        assert_eq!(hidcast_core::backup::MIN_PASSWORD_CHARS, 8, "the message below says 8");
        assert_eq!(backup_password_problem("", ""), Some("Use at least 8 characters."));
        assert_eq!(backup_password_problem("1234567", "1234567"), Some("Use at least 8 characters."));
        assert_eq!(backup_password_problem("12345678", "12345679"), Some("The two passwords are different."));
        assert_eq!(backup_password_problem("12345678", "12345678"), None);
        assert_eq!(backup_holds(1), "The file will hold the key of your 1 saved receiver.");
        assert_eq!(backup_holds(3), "The file will hold the keys of your 3 saved receivers.");
    }

    fn st(phase: Phase, p: KeyPlatform) -> UiState {
        UiState { phase, target: Some("Line 4".into()), link_up: true, platform: p, ..UiState::default() }
    }

    #[test]
    fn caps() {
        let h = HotkeyConfig::default();
        let m = hotkey_caps(&h, KeyPlatform::Mac);
        assert_eq!(m.keys, ["Right ⌥", "Right ⌥"]);
        assert!(m.double_tap);
        assert_eq!(m.compact(), "⌥⌥");
        let o = hotkey_caps(&h, KeyPlatform::Other);
        assert_eq!(o.keys, ["Right Alt", "Right Alt"]);
        assert_eq!(o.compact(), "Alt Alt");
        let c = hotkey_caps(&HotkeyConfig::parse("Ctrl+Alt+Space").unwrap(), KeyPlatform::Mac);
        assert_eq!(c.keys, ["⌃", "⌥", "Space"]);
        assert_eq!(c.compact(), "⌃+⌥+Space");
    }

    #[test]
    fn sentences() {
        let r = st(Phase::Released, KeyPlatform::Mac);
        assert_eq!(hero_heading(&r), ("Connected".into(), Tone::Plain), "capture is not running in this state");
        let mut ready = r.clone();
        ready.capture.running = true;
        assert_eq!(hero_heading(&ready), ("Ready to control".into(), Tone::Ok));
        assert_eq!(link_line(&ready).unwrap(), "Take control to use this keyboard and mouse on the other computer.");
        assert_eq!(window_title(&r), "HIDCast");
        let c = st(Phase::Captured, KeyPlatform::Other);
        assert_eq!(hero_heading(&c), ("Controlling Line 4".into(), Tone::Plain));
        assert_eq!(link_line(&c).unwrap(), "This keyboard and mouse now work on the other computer.");
        assert_eq!(window_title(&c), "HIDCast: controlling Line 4");
        assert_eq!(overlay_lead(&c).unwrap(), "Controlling Line 4. Return control:");
        assert!(overlay_lead(&r).is_none());
        assert_eq!(
            auto_release_text("the link to the receiver was lost", KeyPlatform::Mac),
            "Bluetooth link lost, so control returned to this Mac."
        );
        assert!(auto_release_text("something new", KeyPlatform::Other).starts_with("Something new, so"));
        let mut down = c.clone();
        down.link_up = false;
        assert!(link_line(&down).unwrap().contains("link lost"));
    }

    #[test]
    fn pending_is_not_captured() {
        let w = st(Phase::Pending, KeyPlatform::Other);
        assert_eq!(hero_heading(&w), ("Waiting to take control".into(), Tone::Plain));
        assert_eq!(link_line(&w).unwrap(), "Let go of all keys and mouse buttons to control Line 4.");
        assert_eq!(window_title(&w), "HIDCast");
        assert!(overlay_lead(&w).is_none());
        assert_eq!(
            auto_release_text(capture_ext::PENDING_TIMEOUT, KeyPlatform::Other),
            "Control did not start because a key or mouse button stayed down. Let go of everything, then try again."
        );
        assert_eq!(
            auto_release_text(capture_ext::GRAB_FAILED, KeyPlatform::Mac),
            "HIDCast could not take over the keyboard and mouse, so control stayed on this Mac."
        );
    }

    #[test]
    fn session_words() {
        let p = KeyPlatform::Other;
        assert_eq!(session_blocked(Away::Locked, p), "This computer is locked. Unlock it to take control.");
        assert_eq!(
            session_blocked(Away::Inactive, p),
            "Another session is in front on this computer. Switch back to yours to take control."
        );
        assert_eq!(session_blocked(Away::Sleeping, KeyPlatform::Mac), "This Mac is going to sleep.");
        // The reasons are full sentences: the banner shows them as they are.
        for a in [Away::Locked, Away::Inactive, Away::Sleeping] {
            let r = session_returned(a, p);
            assert_eq!(auto_release_text(&r, p), r);
        }
        assert_eq!(session_returned(Away::Locked, p), "This computer was locked, so control returned to it.");
        assert_eq!(session_returned(Away::Inactive, p), "You switched to another session, so control returned to this computer.");
        assert_eq!(session_returned(Away::Sleeping, p), "This computer went to sleep, so control returned to it.");
        // While it lasts, the window says why Take control is off.
        let mut s = st(Phase::Released, p);
        s.control_blocked = Some(session_blocked(Away::Locked, p));
        assert_eq!(link_line(&s).unwrap(), "This computer is locked. Unlock it to take control.");
        s.control_blocked = None;
        assert_eq!(hero_heading(&s), ("Connected".into(), Tone::Plain), "not ready while it is blocked or capture is off");
        s.control_blocked = None;
        s.capture.running = true;
        assert_eq!(hero_heading(&s).1, Tone::Ok);
        assert_eq!(
            auto_release_text("released by HIDCast (error or shutdown)", p),
            "HIDCast stopped control (an error, or quitting), so control returned to this computer."
        );
    }

    #[test]
    fn searching_words() {
        let mut s = st(Phase::Searching, KeyPlatform::Mac);
        s.link_up = false;
        s.link_detail = Some("not found".into());
        assert_eq!(hero_heading(&s).0, "Looking for the receiver…");
        assert_eq!(link_line(&s), None);
        assert_eq!(target_node_label(&s), "");
        assert_eq!(target_node_tip(&s).unwrap(), "Last try: not found");
        s.search_long = true;
        assert_eq!(hero_heading(&s).0, "Receiver not found");
        assert_eq!(link_line(&s).unwrap(), "Is it plugged in and nearby?");
        assert_eq!(target_node_label(&s), "");
        // It answered, and refused: no key on it, or another computer's.
        s.link_refused = true;
        assert_eq!(hero_heading(&s), ("The receiver has a different key".to_string(), Tone::Problem));
        assert_eq!(link_line(&s).unwrap(), "Plug it into this computer to set it up again.");
        let r = st(Phase::Released, KeyPlatform::Mac);
        assert_eq!(target_node_label(&r), "");
        assert_eq!(target_node_tip(&r), None);
    }

    #[test]
    fn blocked_release_text() {
        // The controller's safety net still releases with this reason.
        let r = "This receiver is plugged into this Mac. Plug it into the computer you want to control.";
        assert_eq!(auto_release_text(r, KeyPlatform::Mac), r);
    }

    #[test]
    fn app_named_receiver() {
        let mut c = st(Phase::Captured, KeyPlatform::Mac);
        c.target = Some("HIDCast".into());
        assert_eq!(hero_heading(&c).0, "Controlling the HIDCast receiver");
        assert_eq!(window_title(&c), "HIDCast: controlling the HIDCast receiver");
        assert_eq!(overlay_lead(&c).unwrap(), "Controlling the HIDCast receiver. Return control:");
        let mut r = c.clone();
        r.phase = Phase::Released;
        r.target = Some("HIDCast 2".into());
        assert_eq!(link_line(&r), None);
        assert_eq!(target_label("Line 4"), "Line 4");
        assert_eq!(target_phrase("Line 4"), "Line 4");
    }

    #[test]
    fn os_labels_and_tips() {
        let mut s = st(Phase::Released, KeyPlatform::Mac);
        assert_eq!(target_node_label(&s), "", "unknown / old firmware");
        assert_eq!(target_node_tip(&s), None);
        for (os, l) in [
            (TargetOs::Windows, "Windows PC"),
            (TargetOs::MacOs, "Mac"),
            (TargetOs::Linux, "Linux PC"),
            (TargetOs::Ios, "iPad/iPhone"),
            (TargetOs::Bios, "In BIOS/UEFI"),
        ] {
            s.target_os = Some(os);
            s.effective_os = os;
            assert_eq!(target_node_label(&s), l);
            assert_eq!(target_node_tip(&s).unwrap(), "Detected from USB. Change in settings.");
        }
        s.target_os = Some(TargetOs::Unknown);
        s.effective_os = TargetOs::Unknown;
        assert_eq!(target_node_label(&s), "");
        s.os_override = Some(TargetOs::Linux);
        s.effective_os = TargetOs::Linux;
        assert_eq!(target_node_label(&s), "Linux PC");
        assert_eq!(target_node_tip(&s).unwrap(), "Set in settings.");
        // Searching wins over the OS.
        s.phase = Phase::Searching;
        s.link_up = false;
        assert_eq!(target_node_label(&s), "");
        assert_eq!(os_choice_note(Some(TargetOs::Windows)), "Detected: Windows.");
        assert_eq!(os_choice_note(None), "", "nothing to say until it is plugged into a target");
    }

    #[test]
    fn command_words() {
        let cmd = |os| {
            let mut c = st(Phase::CommandLayer, KeyPlatform::Mac);
            c.effective_os = os;
            command_keys(&c)
        };
        assert_eq!(cmd(TargetOs::Windows)[0].1, "Ctrl+Alt+Del");
        assert_eq!(cmd(TargetOs::Unknown)[0].1, "Ctrl+Alt+Del");
        assert_eq!(cmd(TargetOs::MacOs)[0].1, "Force Quit");
        assert_eq!(cmd(TargetOs::MacOs)[1].1, "Lock");
        // In the window: the same keys, the way back first.
        let mut c = st(Phase::CommandLayer, KeyPlatform::Mac);
        c.effective_os = TargetOs::Windows;
        let line: Vec<String> = command_line(&c).into_iter().map(|(k, what)| format!("{k} {what}")).collect();
        assert_eq!(line, ["Esc Return control", "⌫ Ctrl+Alt+Del", "L Lock", "1–9 Macro"]);
        // The rest of the window reads as it does while controlling.
        c.link_up = true;
        let mut cap = c.clone();
        cap.phase = Phase::Captured;
        assert_eq!(hero_heading(&c), hero_heading(&cap));
        assert_eq!(link_line(&c), link_line(&cap));
    }

    #[test]
    fn pill_alerts() {
        let view = |phase: Phase, link_up: bool| {
            let mut s = st(phase, KeyPlatform::Mac);
            s.link_up = link_up;
            AlertView::of(&s)
        };
        let auto = |reason: &str| Phase::AutoReleased { reason: reason.into(), until: std::time::Instant::now() };
        let text = |a: Option<PillAlert>| a.map(|a| (a.text, a.tone));
        let released = view(Phase::Released, true);
        let captured = view(Phase::Captured, true);

        // Nothing changed that is worth a pill.
        assert_eq!(pill_alert(&released, &released), None);
        assert_eq!(pill_alert(&released, &captured), None, "the blue pill says it");
        assert_eq!(pill_alert(&captured, &view(Phase::CommandLayer, true)), None);
        assert_eq!(pill_alert(&released, &view(Phase::Pending, true)), None);

        // Control came back because the user said so.
        let back = pill_alert(&captured, &released).unwrap();
        assert_eq!((back.text.as_str(), back.tone), ("Control returned to this Mac", Tone::Ok));
        assert_eq!(text(pill_alert(&view(Phase::CommandLayer, true), &released)).unwrap().0, "Control returned to this Mac");

        // …or on its own: why, in red, and for longer.
        let lost = pill_alert(&view(Phase::Captured, false), &view(auto("the link to the receiver was lost"), false)).unwrap();
        assert_eq!((lost.text.as_str(), lost.tone), ("Bluetooth link lost, so control returned to this Mac.", Tone::Problem));
        assert!(lost.secs > back.secs);
        // Said once, not again while that state lasts or when it ends.
        let a = view(auto("the link to the receiver was lost"), false);
        assert_eq!(pill_alert(&a, &a), None);
        assert_eq!(pill_alert(&a, &view(Phase::Searching, false)), None);
        // A sentence too long for the pill: the heading instead.
        let stuck = pill_alert(&view(Phase::Pending, true), &view(auto(capture_ext::PENDING_TIMEOUT), true)).unwrap();
        assert_eq!((stuck.text.as_str(), stuck.tone), ("Control did not start", Tone::Problem));

        // The link to the chosen receiver, while not in control.
        let gone = view(Phase::Searching, false);
        assert_eq!(text(pill_alert(&released, &gone)).unwrap(), ("Lost the connection to Line 4".to_string(), Tone::Problem));
        assert_eq!(text(pill_alert(&gone, &released)).unwrap(), ("Connected to Line 4".to_string(), Tone::Ok));
        // A receiver named like the app reads as "the HIDCast receiver".
        let mut named = st(Phase::Released, KeyPlatform::Mac);
        named.link_up = true;
        named.target = Some("HIDCast".into());
        let mut down = named.clone();
        down.phase = Phase::Searching;
        down.link_up = false;
        assert_eq!(text(pill_alert(&AlertView::of(&named), &AlertView::of(&down))).unwrap().0, "Lost the connection to the HIDCast receiver");
        // While in control a drop is the pill's own text, not an alert.
        assert_eq!(pill_alert(&captured, &view(Phase::Captured, false)), None);
        let mut s = st(Phase::Captured, KeyPlatform::Mac);
        assert_eq!(overlay_problem(&s), None);
        s.link_up = false;
        assert!(overlay_problem(&s).unwrap().starts_with("Bluetooth link lost."));
        // Another receiver chosen: its link starting down is no loss.
        let mut other = st(Phase::Searching, KeyPlatform::Mac);
        other.link_up = false;
        other.target = Some("Bench".into());
        assert_eq!(pill_alert(&released, &AlertView::of(&other)), None);
        other.phase = Phase::Released;
        let mut up = other.clone();
        up.link_up = true;
        assert_eq!(text(pill_alert(&AlertView::of(&other), &AlertView::of(&up))).unwrap().0, "Connected to Bench");
    }

    #[test]
    fn sent_keys_are_named_as_the_user_knows_them() {
        let keys = |c: &str| hidcast_capture::parse_chord(c).unwrap();
        // The button's name, for the target it was shown for.
        assert_eq!(sent_keys_name(&keys("Shift+Win+4"), TargetOs::MacOs), "Screenshot");
        assert_eq!(sent_keys_name(&keys("Win+R"), TargetOs::Windows), "Run");
        assert_eq!(sent_keys_name(&keys("Ctrl+Alt+Del"), TargetOs::Unknown), "Ctrl+Alt+Del");
        // No button for it: the keys, in the target keyboard's words.
        assert_eq!(sent_keys_name(&keys("Shift+Win+9"), TargetOs::MacOs), "Shift+Cmd+9");
        assert_eq!(sent_keys_name(&keys("Alt+Win+9"), TargetOs::MacOs), "Option+Cmd+9");
        assert_eq!(sent_keys_name(&keys("Shift+Win+9"), TargetOs::Windows), "Shift+Win+9");
    }

    #[test]
    fn bars() {
        assert_eq!(signal_bars(Some(-58)), Some(4));
        assert_eq!(signal_bars(Some(-75)), Some(2));
        assert_eq!(signal_bars(Some(-95)), Some(1));
        assert_eq!(signal_bars(None), None);
    }
}
