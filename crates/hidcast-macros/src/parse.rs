//! `macros.toml` parsing with line/column error positions.

use std::ops::Range;
use std::time::Duration;

use serde::Deserialize;
use toml::Spanned;

use crate::names::chord_keys;
use crate::{Macro, MacroError, MacroSet, Result, Step};

/// The commented example file `hidcast macros init` writes. Its macros are
/// also the built-in set used when no `macros.toml` exists.
pub const TEMPLATE: &str = r#"# HIDCast macros.
#
# Each [[macro]] is a named list of steps sent to the target as keystrokes.
#
#   name     shown in the app and used by `hidcast send --macro NAME`
#   slot     optional 1..9: run it while captured with the hotkey prefix
#            (double-tap Right Alt) followed by that digit
#   targets  optional list of receiver names; omit to offer it for every receiver
#   os       optional list of target operating systems: "windows", "mac", "linux",
#            "ios", "bios". HIDCast detects the target's OS from USB (an unknown
#            one counts as Windows); omit to offer it everywhere
#   confirm  true = always ask before running (default false)
#   steps    run in order; each step is one of
#              { chord = "Ctrl+Alt+Del" }   press the keys in order, then release all
#              { press = "Shift" }          press and keep holding
#              { release = "Shift" }        release keys held by `press`
#              { type = "text" }            type text using the receiver's keyboard
#                                           layout (`hidcast receivers set-layout`)
#              { delay_ms = 500 }           wait (at most 60000)
#
# Key names: letters, digits, F1..F24, Enter, Esc, Tab, Space, Backspace, Del,
# Insert, Home, End, PageUp, PageDown, Up/Down/Left/Right, PrintScreen, Menu,
# Ctrl/Shift/Alt/Win (left side; Cmd = Super = Win, Option = Alt) or
# RCtrl/RShift/AltGr/RWin, KP0..KP9,
# VolumeUp, VolumeDown, Mute, PlayPause, Power, Sleep, Wake, or a raw HID
# keyboard usage such as 0x46.
#
# Check this file with `hidcast macros check`.

[[macro]]
name = "Lock screen"
slot = 1
os = ["windows", "linux"]
steps = [{ chord = "Win+L" }]

[[macro]]
name = "Lock screen (Mac)"
slot = 1
os = ["mac"]
steps = [{ chord = "Ctrl+Cmd+Q" }]

[[macro]]
name = "Task Manager"
slot = 2
os = ["windows"]
steps = [{ chord = "Ctrl+Shift+Esc" }]

[[macro]]
name = "Open Notepad"
slot = 3
os = ["windows"]
confirm = true
steps = [
    { chord = "Win+R" },
    { delay_ms = 600 },
    { type = "notepad" },
    { chord = "Enter" },
]

# A login sequence for one receiver only (remove the leading '#' to use it):
# [[macro]]
# name = "Login"
# slot = 4
# targets = ["bench-1"]
# confirm = true
# steps = [
#     { chord = "Ctrl+Alt+Del" },
#     { delay_ms = 800 },
#     { type = "operator" },
#     { chord = "Tab" },
# ]
"#;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    #[serde(default, rename = "macro")]
    macros: Vec<Spanned<RawMacro>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMacro {
    name: Spanned<String>,
    #[serde(default)]
    slot: Option<Spanned<i64>>,
    #[serde(default)]
    targets: Option<Vec<String>>,
    #[serde(default)]
    confirm: bool,
    #[serde(default)]
    os: Option<Spanned<Vec<String>>>,
    steps: Spanned<Vec<Spanned<RawStep>>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStep {
    chord: Option<String>,
    press: Option<String>,
    release: Option<String>,
    #[serde(rename = "type")]
    text: Option<String>,
    delay_ms: Option<u64>,
}

/// 1-based (line, column) of byte offset `off`.
fn line_col(src: &str, off: usize) -> (usize, usize) {
    let off = off.min(src.len());
    let before = &src[..off];
    let line = before.matches('\n').count() + 1;
    let col = before.rfind('\n').map_or(off, |nl| off - nl - 1) + 1;
    (line, col)
}

pub(crate) fn parse(src: &str, file: &str) -> Result<MacroSet> {
    let err_at = |span: Option<Range<usize>>, message: String| {
        let (line, column) = span.map_or((1, 1), |s| line_col(src, s.start));
        MacroError::Parse { file: file.to_string(), line, column, message }
    };
    let raw: RawFile = toml::from_str(src).map_err(|e| err_at(e.span(), e.message().trim().to_string()))?;

    let mut out: Vec<Macro> = Vec::with_capacity(raw.macros.len());
    for rm in raw.macros {
        let span = rm.span();
        let rm = rm.into_inner();
        let name = rm.name.get_ref().trim().to_string();
        if name.is_empty() {
            return Err(err_at(Some(rm.name.span()), "macro name is empty".into()));
        }
        if out.iter().any(|m| m.name == name) {
            return Err(err_at(Some(rm.name.span()), format!("duplicate macro name {name:?}")));
        }
        let slot = match rm.slot {
            None => None,
            Some(s) => match u8::try_from(*s.get_ref()) {
                Ok(v @ 1..=9) => Some(v),
                _ => return Err(err_at(Some(s.span()), format!("slot must be 1..9, got {}", s.get_ref()))),
            },
        };
        if rm.steps.get_ref().is_empty() {
            return Err(err_at(Some(rm.steps.span()), format!("macro {name:?} has no steps")));
        }
        let mut steps = Vec::new();
        for st in rm.steps.into_inner() {
            let sspan = st.span();
            let s = st.into_inner();
            let set = [s.chord.is_some(), s.press.is_some(), s.release.is_some(), s.text.is_some(), s.delay_ms.is_some()];
            if set.iter().filter(|b| **b).count() != 1 {
                return Err(err_at(
                    Some(sspan),
                    "each step needs exactly one of `chord`, `press`, `release`, `type`, `delay_ms`".into(),
                ));
            }
            let keys = |c: &str| chord_keys(c).map_err(|e| err_at(Some(sspan.clone()), e));
            steps.push(if let Some(c) = &s.chord {
                Step::Chord(keys(c)?)
            } else if let Some(c) = &s.press {
                Step::Press(keys(c)?)
            } else if let Some(c) = &s.release {
                Step::Release(keys(c)?)
            } else if let Some(t) = s.text {
                Step::Type(t)
            } else {
                let ms = s.delay_ms.unwrap_or(0);
                let d = Duration::from_millis(ms);
                if d > crate::MAX_DELAY {
                    return Err(err_at(Some(sspan), format!("delay_ms {ms} is more than {}", crate::MAX_DELAY.as_millis())));
                }
                Step::Delay(d)
            });
        }
        let targets = rm.targets.map(|t| t.into_iter().map(|s| s.trim().to_string()).collect::<Vec<_>>());
        let os = match rm.os {
            None => None,
            Some(list) => {
                let mut v = Vec::new();
                for o in list.get_ref() {
                    let Some(t) = crate::parse_os(o) else {
                        return Err(err_at(
                            Some(list.span()),
                            format!("unknown os {o:?} (use \"windows\", \"mac\", \"linux\", \"ios\" or \"bios\")"),
                        ));
                    };
                    if !v.contains(&t) {
                        v.push(t);
                    }
                }
                Some(v)
            }
        };
        let m = Macro { name, slot, steps, targets, confirm: rm.confirm, os };
        if let Some(s) = m.slot
            && let Some(other) = out.iter().find(|o| o.slot == Some(s) && targets_overlap(o, &m))
        {
            return Err(err_at(
                Some(span),
                format!("slot {s} is already used by macro {:?} for the same receiver(s)", other.name),
            ));
        }
        out.push(m);
    }
    Ok(MacroSet { macros: out })
}

/// Could both macros be offered on the same receiver at once (same
/// receiver and same target OS)?
fn targets_overlap(a: &Macro, b: &Macro) -> bool {
    let rx = match (&a.targets, &b.targets) {
        (Some(x), Some(y)) => x.iter().any(|n| y.contains(n)),
        _ => true,
    };
    let os = match (&a.os, &b.os) {
        (Some(x), Some(y)) => x.iter().any(|o| y.contains(o)),
        _ => true,
    };
    rx && os
}

#[cfg(test)]
mod tests {
    use super::*;
    use hidcast_capture::HidKey;
    use hidcast_proto::hid::usage;

    fn err(src: &str) -> (usize, usize, String) {
        match parse(src, "m.toml").unwrap_err() {
            MacroError::Parse { file, line, column, message } => {
                assert_eq!(file, "m.toml");
                (line, column, message)
            }
            e => panic!("unexpected {e:?}"),
        }
    }

    #[test]
    fn spec_example() {
        let s = parse(
            r#"
[[macro]]
name = "Login"
slot = 1
targets = ["bench-1"]
confirm = true
steps = [{ chord = "Ctrl+Alt+Del" }, { delay_ms = 800 }, { type = "operator" }, { chord = "Tab" }, { press = "Shift" }, { release = "Shift" }]
"#,
            "x",
        )
        .unwrap();
        let m = &s.macros[0];
        assert_eq!(m.name, "Login");
        assert_eq!(m.slot, Some(1));
        assert_eq!(m.targets.as_deref(), Some(&["bench-1".to_string()][..]));
        assert!(m.confirm);
        let shift = HidKey::Keyboard(usage::LEFT_SHIFT);
        assert_eq!(
            m.steps,
            vec![
                Step::Chord(vec![
                    HidKey::Keyboard(usage::LEFT_CTRL),
                    HidKey::Keyboard(usage::LEFT_ALT),
                    HidKey::Keyboard(usage::DELETE)
                ]),
                Step::Delay(Duration::from_millis(800)),
                Step::Type("operator".into()),
                Step::Chord(vec![HidKey::Keyboard(0x2B)]),
                Step::Press(vec![shift]),
                Step::Release(vec![shift]),
            ]
        );
    }

    #[test]
    fn empty_file_is_empty_set() {
        assert!(parse("", "x").unwrap().macros.is_empty());
        assert!(parse("# only comments\n", "x").unwrap().macros.is_empty());
    }

    #[test]
    fn syntax_error_has_line() {
        let (line, _, msg) = err("[[macro]]\nname = \"a\"\nsteps = [{ chord = \"Win\" }\n");
        assert!(line >= 3, "line {line}: {msg}");
    }

    #[test]
    fn bad_chord_points_at_step() {
        let (line, col, msg) = err("[[macro]]\nname = \"a\"\nsteps = [\n  { chord = \"Win\" },\n  { chord = \"Ctrl+Bogus\" },\n]\n");
        assert_eq!((line, col), (5, 3), "{msg}");
        assert!(msg.contains("Bogus"), "{msg}");
    }

    #[test]
    fn content_errors_have_lines() {
        // Unknown field.
        let (line, _, msg) = err("[[macro]]\nname = \"a\"\nsteps = [{ chord = \"Win\" }]\ncolour = 1\n");
        assert_eq!(line, 4, "{msg}");
        // Unknown step kind.
        let (line, _, msg) = err("[[macro]]\nname = \"a\"\nsteps = [{ chrd = \"Win\" }]\n");
        assert_eq!(line, 3, "{msg}");
        // Two kinds in one step.
        let (line, _, msg) = err("[[macro]]\nname = \"a\"\nsteps = [{ chord = \"Win\", delay_ms = 3 }]\n");
        assert_eq!(line, 3);
        assert!(msg.contains("exactly one"), "{msg}");
        // Slot out of range.
        let (line, col, msg) = err("[[macro]]\nname = \"a\"\nslot = 10\nsteps = [{ chord = \"Win\" }]\n");
        assert_eq!((line, col), (3, 8), "{msg}");
        // Missing steps.
        let (_, _, msg) = err("[[macro]]\nname = \"a\"\n");
        assert!(msg.contains("steps"), "{msg}");
        // No steps.
        let (line, _, _) = err("[[macro]]\nname = \"a\"\nsteps = []\n");
        assert_eq!(line, 3);
        // Delay too long.
        let (line, _, _) = err("[[macro]]\nname = \"a\"\nsteps = [{ delay_ms = 600000 }]\n");
        assert_eq!(line, 3);
    }

    #[test]
    fn duplicates() {
        let two = |a: &str, b: &str| {
            format!("[[macro]]\nname = \"a\"\n{a}\nsteps = [{{ chord = \"Win\" }}]\n[[macro]]\nname = \"b\"\n{b}\nsteps = [{{ chord = \"Win\" }}]\n")
        };
        let (line, _, msg) = err(&two("slot = 1", "slot = 1"));
        assert_eq!(line, 5, "{msg}");
        assert!(msg.contains("slot 1"), "{msg}");
        assert!(parse(&two("slot = 1\ntargets = [\"x\"]", "slot = 1\ntargets = [\"y\"]"), "x").is_ok());
        assert!(parse(&two("slot = 1\ntargets = [\"x\"]", "slot = 1"), "x").is_err());
        let (line, _, msg) = err("[[macro]]\nname = \"a\"\nsteps = [{ chord = \"Win\" }]\n[[macro]]\nname = \"a\"\nsteps = [{ chord = \"Win\" }]\n");
        assert_eq!(line, 5);
        assert!(msg.contains("duplicate"), "{msg}");
    }

    #[test]
    fn line_col_math() {
        assert_eq!(line_col("abc\ndef", 0), (1, 1));
        assert_eq!(line_col("abc\ndef", 5), (2, 2));
        assert_eq!(line_col("abc\n", 99), (2, 1));
    }
}
