//! UI-agnostic helpers for the settings and the macro editor: turning a
//! pressed key combination into a chord name, hotkey presets and safety
//! checks, and editable macro drafts (validation, slot clashes, the set to
//! save).

use std::time::Duration;

use hidcast_capture::HotkeyConfig;
use hidcast_macros::{Macro, MacroSet, Step, TargetOs, chord_keys, chord_name};

use super::KeyPlatform;
use super::banner;

// ------------------------------------------------------- key combinations ---

/// Modifiers held with a key press, as the UI toolkit reports them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// ⌘ on a Mac, the Windows key elsewhere.
    pub platform: bool,
}

/// A toolkit key name ("a", "escape", "f5", "pagedown", "-") as a HIDCast
/// key name ("A", "Esc", "F5", "PageDown", "Minus"); `None` for a modifier
/// on its own or a key HIDCast can't send.
pub fn key_from_ui(key: &str) -> Option<String> {
    let k = key.trim().to_ascii_lowercase();
    let named = match k.as_str() {
        "" | "shift" | "control" | "ctrl" | "alt" | "option" | "cmd" | "command" | "platform" | "super" | "win" | "fn" | "function" => {
            return None;
        }
        "escape" | "esc" => "Esc",
        "enter" | "return" => "Enter",
        "tab" => "Tab",
        "space" | " " => "Space",
        "backspace" => "Backspace",
        "delete" | "del" => "Del",
        "insert" => "Insert",
        "home" => "Home",
        "end" => "End",
        "pageup" => "PageUp",
        "pagedown" => "PageDown",
        "up" => "Up",
        "down" => "Down",
        "left" => "Left",
        "right" => "Right",
        "-" => "Minus",
        "=" => "Equal",
        _ => "",
    };
    if !named.is_empty() {
        return Some(named.into());
    }
    if k.chars().count() == 1 && k.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Some(k.to_ascii_uppercase());
    }
    // F1..F24 and anything else the key-name parser knows.
    let parsed = hidcast_capture::parse_key_name(&k)?;
    Some(hidcast_macros::key_name(parsed))
}

/// The chord for a key press: "Ctrl+Alt+Del", "Cmd+Space" (Mac) or
/// "Win+L". `None` when `key` isn't a key HIDCast can send.
pub fn chord_from_ui(m: Mods, key: &str, host: KeyPlatform) -> Option<String> {
    let k = key_from_ui(key)?;
    let mut parts: Vec<&str> = Vec::new();
    if m.ctrl {
        parts.push("Ctrl");
    }
    if m.alt {
        parts.push("Alt");
    }
    if m.shift {
        parts.push("Shift");
    }
    if m.platform {
        parts.push(if host == KeyPlatform::Mac { "Cmd" } else { "Win" });
    }
    parts.push(&k);
    Some(parts.join("+"))
}

/// Parse a typed chord ("ctrl + alt + del") into its canonical name
/// ("Ctrl+Alt+Del"), or a readable error.
pub fn normalise_chord(text: &str) -> Result<String, String> {
    let cleaned: String = text.split('+').map(str::trim).collect::<Vec<_>>().join("+");
    chord_keys(&cleaned).map(|k| chord_name(&k))
}

// ----------------------------------------------------------------- hotkey ---

/// The hotkey choices offered in settings (config strings).
pub const HOTKEY_PRESETS: [&str; 4] = ["double-tap RAlt", "double-tap RCtrl", "double-tap LAlt", "Ctrl+Alt+Space"];

/// A hotkey's name for a menu: "Double-tap Right ⌥ Option", "Ctrl+Alt+Space".
pub fn hotkey_label(h: &HotkeyConfig, p: KeyPlatform) -> String {
    let t = banner::hotkey_text(h, p);
    let mut c = t.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => t,
    }
}

/// Which preset `h` is, if any.
pub fn hotkey_preset(h: &HotkeyConfig) -> Option<usize> {
    HOTKEY_PRESETS.iter().position(|p| HotkeyConfig::parse(p).ok().as_ref() == Some(h))
}

/// Refuse hotkeys that would break normal typing: a plain key on its own
/// (a letter, Esc, Enter…), Shift plus a typing key, or a double tap of a
/// non-modifier key. Function keys F13–F24, Pause and Scroll Lock may stand
/// alone.
pub fn check_hotkey(h: &HotkeyConfig) -> Result<(), String> {
    use hidcast_capture::HidKey;
    use hidcast_capture::FinalKey;
    use hidcast_proto::hid::modifier as m;
    match h {
        HotkeyConfig::DoubleTap { key, .. } => {
            if key.is_modifier() {
                Ok(())
            } else {
                Err("A double tap only works with Ctrl, Alt, Shift or ⌘/Win. Any other key would stop typing twice.".into())
            }
        }
        HotkeyConfig::Chord(c) => {
            let alone_ok = |k: &FinalKey| match k {
                FinalKey::Key(HidKey::Keyboard(u)) => matches!(*u, 0x68..=0x73 | 0x47 | 0x48),
                _ => false,
            };
            let mods = c.modifiers.iter().fold(0u8, |a, b| a | b);
            let final_mod = matches!(c.key, FinalKey::AnyModifier(_)) || matches!(c.key, FinalKey::Key(k) if k.is_modifier());
            if c.modifiers.is_empty() && !final_mod && !alone_ok(&c.key) {
                let name = h.to_string();
                return Err(if c.key == FinalKey::Key(HidKey::Keyboard(hidcast_proto::hid::usage::ESCAPE)) {
                    "Esc on its own is needed everywhere. Add Ctrl, Alt or ⌘/Win.".into()
                } else {
                    format!("“{name}” on its own would stop working for typing. Add Ctrl, Alt or ⌘/Win.")
                });
            }
            let shift_only = mods != 0 && mods & !(m::LEFT_SHIFT | m::RIGHT_SHIFT) == 0;
            if shift_only && !final_mod && !alone_ok(&c.key) {
                return Err(format!("“{h}” just types a character. Add Ctrl, Alt or ⌘/Win."));
            }
            Ok(())
        }
    }
}

/// Parse and check a hotkey string.
pub fn parse_hotkey(s: &str) -> Result<HotkeyConfig, String> {
    let h = HotkeyConfig::parse(s).map_err(|e| format!("“{s}” isn't a shortcut HIDCast understands ({e})."))?;
    check_hotkey(&h)?;
    Ok(h)
}

// ------------------------------------------------------------ macro drafts ---

/// What a step does, as the editor offers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepKind {
    /// Press a key combination and release it.
    Keys,
    /// Type text with the receiver's layout.
    Type,
    /// Wait (ms).
    Wait,
    /// Press and hold (kept from files; not offered for new steps).
    Press,
    Release,
}

impl StepKind {
    /// The kinds offered for new steps.
    pub const OFFERED: [StepKind; 3] = [StepKind::Keys, StepKind::Type, StepKind::Wait];
    pub fn label(self) -> &'static str {
        match self {
            StepKind::Keys => "Key combination",
            StepKind::Type => "Type text",
            StepKind::Wait => "Wait",
            StepKind::Press => "Hold keys",
            StepKind::Release => "Let go of keys",
        }
    }
}

/// One editable step. `text` is the chord ("Ctrl+Alt+Del"), the text to
/// type, or the wait in milliseconds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepDraft {
    pub kind: StepKind,
    pub text: String,
}

impl StepDraft {
    pub fn new(kind: StepKind) -> Self {
        let text = match kind {
            StepKind::Wait => "500".into(),
            _ => String::new(),
        };
        StepDraft { kind, text }
    }
    fn from_step(s: &Step) -> Self {
        let (kind, text) = match s {
            Step::Chord(k) => (StepKind::Keys, chord_name(k)),
            Step::Press(k) => (StepKind::Press, chord_name(k)),
            Step::Release(k) => (StepKind::Release, chord_name(k)),
            Step::Type(t) => (StepKind::Type, t.clone()),
            Step::Delay(d) => (StepKind::Wait, d.as_millis().to_string()),
        };
        StepDraft { kind, text }
    }
    /// The step, or what's wrong with it.
    pub fn to_step(&self) -> Result<Step, String> {
        match self.kind {
            StepKind::Keys | StepKind::Press | StepKind::Release => {
                if self.text.trim().is_empty() {
                    return Err("Press a key combination, or type one such as Ctrl+Alt+Del.".into());
                }
                let keys = chord_keys(&self.text.split('+').map(str::trim).collect::<Vec<_>>().join("+"))?;
                Ok(match self.kind {
                    StepKind::Keys => Step::Chord(keys),
                    StepKind::Press => Step::Press(keys),
                    _ => Step::Release(keys),
                })
            }
            StepKind::Type => {
                if self.text.is_empty() {
                    Err("Enter the text to type.".into())
                } else {
                    Ok(Step::Type(self.text.clone()))
                }
            }
            StepKind::Wait => match self.text.trim().parse::<u64>() {
                Ok(ms) if Duration::from_millis(ms) <= hidcast_macros::MAX_DELAY => Ok(Step::Delay(Duration::from_millis(ms))),
                Ok(_) => Err(format!("A wait can be at most {} ms.", hidcast_macros::MAX_DELAY.as_millis())),
                Err(_) => Err("Enter the wait in milliseconds, such as 500.".into()),
            },
        }
    }
}


/// The OS choices in the editor (besides "Any").
pub const OS_CHOICES: [TargetOs; 4] = [TargetOs::Windows, TargetOs::MacOs, TargetOs::Linux, TargetOs::Bios];

/// One editable macro.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacroDraft {
    pub name: String,
    pub slot: Option<u8>,
    /// Empty = any OS.
    pub os: Vec<TargetOs>,
    pub confirm: bool,
    /// Receiver names (kept as they were; not edited here).
    pub targets: Option<Vec<String>>,
    pub steps: Vec<StepDraft>,
}

impl MacroDraft {
    pub fn new(name: String) -> Self {
        MacroDraft { name, slot: None, os: Vec::new(), confirm: false, targets: None, steps: vec![StepDraft::new(StepKind::Keys)] }
    }
    pub fn from_macro(m: &Macro) -> Self {
        MacroDraft {
            name: m.name.clone(),
            slot: m.slot,
            os: m.os.clone().unwrap_or_default(),
            confirm: m.confirm,
            targets: m.targets.clone(),
            steps: m.steps.iter().map(StepDraft::from_step).collect(),
        }
    }
    /// Toggle one OS; "Any" is [`MacroDraft::set_any_os`].
    pub fn toggle_os(&mut self, os: TargetOs) {
        if let Some(i) = self.os.iter().position(|o| *o == os) {
            self.os.remove(i);
        } else {
            self.os.push(os);
            self.os.sort_by_key(|o| TargetOs::ALL.iter().position(|a| a == o));
        }
    }
    pub fn set_any_os(&mut self) {
        self.os.clear();
    }
    pub fn to_macro(&self) -> Result<Macro, String> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err("Give the macro a name.".into());
        }
        if self.steps.is_empty() {
            return Err(format!("“{name}” has no steps."));
        }
        let mut steps = Vec::with_capacity(self.steps.len());
        for (i, s) in self.steps.iter().enumerate() {
            steps.push(s.to_step().map_err(|e| format!("“{name}”, step {}: {e}", i + 1))?);
        }
        let m = Macro {
            name: name.to_string(),
            slot: self.slot,
            steps,
            targets: self.targets.clone(),
            confirm: self.confirm,
            os: if self.os.is_empty() { None } else { Some(self.os.clone()) },
        };
        // Structure (held keys, delays); the layout only matters for
        // `type`, which is checked per receiver.
        if let Err(e) = hidcast_macros::validate_structure(&m) {
            let text = e.to_string();
            return Err(text.split_once(": ").map(|(_, r)| format!("“{name}”: {r}")).unwrap_or(text));
        }
        Ok(m)
    }
    /// One line under the name in the list: "Windows, Linux · 3 steps".
    pub fn subtitle(&self) -> String {
        let os = if self.os.is_empty() {
            "Any computer".to_string()
        } else {
            self.os.iter().map(|o| super::target::os_name(*o)).collect::<Vec<_>>().join(", ")
        };
        let n = self.steps.len();
        format!("{os} · {n} step{}", if n == 1 { "" } else { "s" })
    }
}

fn overlap(a: &MacroDraft, b: &MacroDraft) -> bool {
    let rx = match (&a.targets, &b.targets) {
        (Some(x), Some(y)) => x.iter().any(|n| y.contains(n)),
        _ => true,
    };
    let os = a.os.is_empty() || b.os.is_empty() || a.os.iter().any(|o| b.os.contains(o));
    rx && os
}

/// The other macro using draft `i`'s slot on the same computers, if any.
pub fn slot_clash(drafts: &[MacroDraft], i: usize) -> Option<usize> {
    let d = drafts.get(i)?;
    let s = d.slot?;
    drafts.iter().enumerate().find(|(j, o)| *j != i && o.slot == Some(s) && overlap(d, o)).map(|(j, _)| j)
}

/// Every problem that blocks saving, as (macro index, text).
pub fn problems(drafts: &[MacroDraft]) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (i, d) in drafts.iter().enumerate() {
        if let Err(e) = d.to_macro() {
            out.push((i, e));
        }
        let name = d.name.trim();
        if !name.is_empty() && drafts[..i].iter().any(|o| o.name.trim() == name) {
            out.push((i, format!("Two macros are called “{name}”.")));
        }
        if let Some(j) = slot_clash(drafts, i)
            && j < i
        {
            out.push((
                i,
                format!(
                    "“{}” and “{}” both use key {} on the same computers. Choose another key, or different target computers.",
                    drafts[j].name.trim(),
                    name,
                    d.slot.unwrap_or_default()
                ),
            ));
        }
    }
    out
}

/// The set to save, or the first problem.
pub fn to_set(drafts: &[MacroDraft]) -> Result<MacroSet, String> {
    if let Some((_, e)) = problems(drafts).into_iter().next() {
        return Err(e);
    }
    Ok(MacroSet { macros: drafts.iter().map(|d| d.to_macro()).collect::<Result<_, _>>()? })
}

/// A name not used by any draft: "New macro", "New macro 2", …
pub fn new_name(drafts: &[MacroDraft]) -> String {
    let taken = |n: &str| drafts.iter().any(|d| d.name.trim() == n);
    if !taken("New macro") {
        return "New macro".into();
    }
    (2..).map(|i| format!("New macro {i}")).find(|n| !taken(n)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_from_the_toolkit() {
        let m = Mods { ctrl: true, alt: true, ..Default::default() };
        assert_eq!(chord_from_ui(m, "delete", KeyPlatform::Other).as_deref(), Some("Ctrl+Alt+Del"));
        let cmd = Mods { platform: true, ..Default::default() };
        assert_eq!(chord_from_ui(cmd, "space", KeyPlatform::Mac).as_deref(), Some("Cmd+Space"));
        assert_eq!(chord_from_ui(cmd, "l", KeyPlatform::Other).as_deref(), Some("Win+L"));
        assert_eq!(chord_from_ui(Mods::default(), "f12", KeyPlatform::Mac).as_deref(), Some("F12"));
        assert_eq!(chord_from_ui(Mods::default(), "pagedown", KeyPlatform::Mac).as_deref(), Some("PageDown"));
        assert_eq!(chord_from_ui(Mods::default(), "shift", KeyPlatform::Mac), None);
        assert_eq!(chord_from_ui(Mods::default(), "é", KeyPlatform::Mac), None);
        for k in ["a", "7", "escape", "enter", "tab", "backspace", "up", "f24", "-", "home"] {
            let c = chord_from_ui(m, k, KeyPlatform::Other).unwrap();
            assert!(chord_keys(&c).is_ok(), "{k} -> {c}");
        }
        assert_eq!(normalise_chord(" ctrl + alt +delete ").unwrap(), "Ctrl+Alt+Del");
        assert_eq!(normalise_chord("cmd+space").unwrap(), "Win+Space");
        assert!(normalise_chord("Ctrl+Bogus").unwrap_err().contains("Bogus"));
    }

    #[test]
    fn hotkey_safety() {
        for p in HOTKEY_PRESETS {
            let h = parse_hotkey(p).unwrap();
            assert_eq!(hotkey_preset(&h), HOTKEY_PRESETS.iter().position(|x| *x == p));
        }
        assert_eq!(hotkey_preset(&HotkeyConfig::default()), Some(0));
        for bad in ["A", "Esc", "Enter", "Space", "Shift+A", "Shift+1", "double-tap A", "F5"] {
            assert!(parse_hotkey(bad).is_err(), "{bad} accepted");
        }
        assert!(parse_hotkey("Esc").unwrap_err().contains("Esc"));
        assert!(parse_hotkey("bogus+x").is_err());
        for ok in ["Ctrl+Alt+Space", "Ctrl+Shift+F12", "F13", "Pause", "Win+Alt+K", "double-tap RShift", "Alt+Esc"] {
            assert!(parse_hotkey(ok).is_ok(), "{ok} refused");
        }
        let h = HotkeyConfig::default();
        assert_eq!(hotkey_label(&h, KeyPlatform::Mac), "Double-tap Right ⌥ Option");
        assert_eq!(hotkey_label(&h, KeyPlatform::Other), "Double-tap Right Alt");
    }

    fn d(name: &str, slot: Option<u8>, os: &[TargetOs]) -> MacroDraft {
        MacroDraft {
            name: name.into(),
            slot,
            os: os.to_vec(),
            confirm: false,
            targets: None,
            steps: vec![StepDraft { kind: StepKind::Keys, text: "Win+L".into() }],
        }
    }

    #[test]
    fn slot_clashes_unless_the_os_lists_differ() {
        use TargetOs::*;
        let v = vec![d("a", Some(1), &[Windows, Linux]), d("b", Some(1), &[MacOs]), d("c", Some(1), &[])];
        assert_eq!(slot_clash(&v, 0), Some(2));
        assert_eq!(slot_clash(&v, 1), Some(2));
        let v2 = vec![v[0].clone(), v[1].clone()];
        assert_eq!(slot_clash(&v2, 0), None);
        assert!(problems(&v2).is_empty());
        let p = problems(&v);
        assert_eq!(p.len(), 1, "{p:?}");
        assert!(p[0].1.contains("key 1"), "{p:?}");
        assert!(to_set(&v).is_err());
        let mut t = v.clone();
        t[2].targets = Some(vec!["x".into()]);
        t[0].targets = Some(vec!["y".into()]);
        t[1].targets = Some(vec!["y".into()]);
        assert!(problems(&t).is_empty());
        let dup = vec![d("a", None, &[]), d(" a ", None, &[])];
        assert!(problems(&dup)[0].1.contains("Two macros"));
    }

    #[test]
    fn drafts_round_trip_and_validate() {
        let set = MacroSet::builtin();
        let drafts: Vec<MacroDraft> = set.macros.iter().map(MacroDraft::from_macro).collect();
        assert_eq!(to_set(&drafts).unwrap(), set);
        let mut x = d("x", None, &[]);
        x.steps = vec![
            StepDraft { kind: StepKind::Keys, text: "ctrl + alt + del".into() },
            StepDraft { kind: StepKind::Wait, text: " 800 ".into() },
            StepDraft { kind: StepKind::Type, text: "operator\n".into() },
        ];
        let m = x.to_macro().unwrap();
        assert_eq!(hidcast_macros::describe(&m)[0], "chord Ctrl+Alt+Del");
        assert_eq!(m.steps[1], Step::Delay(Duration::from_millis(800)));
        for (kind, text, want) in [
            (StepKind::Keys, "", "key combination"),
            (StepKind::Keys, "Ctrl+Nope", "Nope"),
            (StepKind::Wait, "soon", "milliseconds"),
            (StepKind::Wait, "600000", "at most"),
            (StepKind::Type, "", "text"),
        ] {
            x.steps = vec![StepDraft { kind, text: text.into() }];
            let e = x.to_macro().unwrap_err();
            assert!(e.contains(want) && e.contains("step 1"), "{e}");
        }
        x.steps.clear();
        assert!(x.to_macro().unwrap_err().contains("no steps"));
        x.name = "  ".into();
        assert!(x.to_macro().unwrap_err().contains("name"));
        // Held keys must be let go of before typing.
        let mut h = d("h", None, &[]);
        h.steps = vec![StepDraft { kind: StepKind::Press, text: "Shift".into() }, StepDraft { kind: StepKind::Release, text: "Ctrl".into() }];
        assert!(h.to_macro().is_err());
        let mut o = d("o", None, &[]);
        o.toggle_os(TargetOs::Linux);
        o.toggle_os(TargetOs::Windows);
        assert_eq!(o.os, vec![TargetOs::Windows, TargetOs::Linux]);
        assert_eq!(o.subtitle(), "Windows, Linux · 1 step");
        o.toggle_os(TargetOs::Windows);
        o.set_any_os();
        assert!(o.to_macro().unwrap().os.is_none());
        assert_eq!(new_name(&[d("New macro", None, &[]), d("New macro 2", None, &[])]), "New macro 3");
    }
}
