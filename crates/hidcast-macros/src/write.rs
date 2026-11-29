//! Writing `macros.toml` back (the app's macro editor).
//!
//! Comments inside the file can't be kept through a parse/serialise round
//! trip, so the file is regenerated cleanly. Its leading comment block (the
//! header [`TEMPLATE`](crate::TEMPLATE) starts with, or the user's own) is
//! kept; a file without one gets [`HEADER`].

use std::path::Path;

use crate::names::chord_name;
use crate::{Macro, MacroError, MacroSet, Result, Step, TargetOs};

/// The header written above regenerated macros.
pub const HEADER: &str = "# HIDCast macros, saved by the HIDCast app.\n\
# Each [[macro]] is a named list of steps sent to the target as keystrokes.\n\
# Steps: { chord = \"Ctrl+Alt+Del\" }, { press = \"Shift\" }, { release = \"Shift\" },\n\
#        { type = \"text\" }, { delay_ms = 500 }.\n";

/// The `os = [...]` name of `os` (parses back with [`crate::parse_os`]).
pub fn os_id(os: TargetOs) -> &'static str {
    match os {
        TargetOs::Windows => "windows",
        TargetOs::MacOs => "mac",
        TargetOs::Linux => "linux",
        TargetOs::Ios => "ios",
        TargetOs::Bios => "bios",
        TargetOs::Unknown => "windows",
    }
}

/// A TOML basic string, escaped.
fn quote(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

fn list(items: impl IntoIterator<Item = String>) -> String {
    format!("[{}]", items.into_iter().collect::<Vec<_>>().join(", "))
}

fn step(s: &Step) -> String {
    match s {
        Step::Chord(k) => format!("{{ chord = {} }}", quote(&chord_name(k))),
        Step::Press(k) => format!("{{ press = {} }}", quote(&chord_name(k))),
        Step::Release(k) => format!("{{ release = {} }}", quote(&chord_name(k))),
        Step::Type(t) => format!("{{ type = {} }}", quote(t)),
        Step::Delay(d) => format!("{{ delay_ms = {} }}", d.as_millis()),
    }
}

fn write_macro(out: &mut String, m: &Macro) {
    out.push_str("[[macro]]\n");
    out.push_str(&format!("name = {}\n", quote(&m.name)));
    if let Some(s) = m.slot {
        out.push_str(&format!("slot = {s}\n"));
    }
    if let Some(t) = &m.targets {
        out.push_str(&format!("targets = {}\n", list(t.iter().map(|n| quote(n)))));
    }
    if let Some(os) = &m.os {
        out.push_str(&format!("os = {}\n", list(os.iter().map(|o| quote(os_id(*o))))));
    }
    if m.confirm {
        out.push_str("confirm = true\n");
    }
    if m.steps.len() == 1 {
        out.push_str(&format!("steps = [{}]\n", step(&m.steps[0])));
    } else {
        out.push_str("steps = [\n");
        for s in &m.steps {
            out.push_str(&format!("    {},\n", step(s)));
        }
        out.push_str("]\n");
    }
}

/// The leading comment block of `src` (comment and blank lines before the
/// first other line), without trailing blank lines; `None` if there is none.
pub fn leading_comments(src: &str) -> Option<String> {
    let mut lines = Vec::new();
    for l in src.lines() {
        let t = l.trim_start();
        if t.starts_with('#') || t.is_empty() {
            lines.push(l);
        } else {
            break;
        }
    }
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    if lines.is_empty() {
        return None;
    }
    let mut s = lines.join("\n");
    s.push('\n');
    Some(s)
}

impl MacroSet {
    /// The set as `macros.toml` text under `header` (comment lines).
    /// Parses back to the same set.
    pub fn to_toml(&self, header: &str) -> String {
        let mut out = String::from(header);
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        for m in &self.macros {
            out.push('\n');
            write_macro(&mut out, m);
        }
        out
    }

    /// Write the set to `path` atomically (a temporary file, then a
    /// rename), keeping the existing file's leading comment block (or
    /// writing [`HEADER`]). The set is checked by parsing the output first,
    /// so an invalid set never replaces a good file.
    pub fn save(&self, path: &Path) -> Result<()> {
        let io = |source| MacroError::Io { path: path.into(), source };
        let header = match std::fs::read_to_string(path) {
            Ok(old) => leading_comments(&old).unwrap_or_else(|| HEADER.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => HEADER.to_string(),
            Err(e) => return Err(io(e)),
        };
        let text = self.to_toml(&header);
        crate::parse::parse(&text, &path.display().to_string())?;
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(io)?;
        }
        let tmp = path.with_extension("toml.tmp");
        {
            use std::io::Write;
            let mut f = std::fs::File::create(&tmp).map_err(io)?;
            f.write_all(text.as_bytes()).map_err(io)?;
            f.sync_all().map_err(io)?;
        }
        std::fs::rename(&tmp, path).map_err(io)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::names::chord_keys;

    fn sample() -> MacroSet {
        MacroSet {
            macros: vec![
                Macro {
                    name: "Login \"quoted\"".into(),
                    slot: Some(4),
                    steps: vec![
                        Step::Chord(chord_keys("Ctrl+Alt+Del").unwrap()),
                        Step::Delay(Duration::from_millis(800)),
                        Step::Type("oper\\ator\n\ttab £".into()),
                        Step::Press(chord_keys("Shift").unwrap()),
                        Step::Release(chord_keys("Shift").unwrap()),
                        Step::Chord(chord_keys("VolumeUp").unwrap()),
                    ],
                    targets: Some(vec!["bench-1".into(), "line 3".into()]),
                    confirm: true,
                    os: Some(vec![TargetOs::Windows, TargetOs::Bios]),
                },
                Macro { name: "One".into(), slot: None, steps: vec![Step::Chord(chord_keys("F12").unwrap())], targets: None, confirm: false, os: None },
            ],
        }
    }

    #[test]
    fn round_trips() {
        let s = sample();
        let text = s.to_toml(HEADER);
        assert!(text.starts_with("# HIDCast macros"), "{text}");
        assert_eq!(MacroSet::from_toml(&text, "t").unwrap(), s, "{text}");
        assert!(text.contains("steps = [{ chord = \"F12\" }]"), "{text}");
        let b = MacroSet::builtin();
        assert_eq!(MacroSet::from_toml(&b.to_toml(""), "t").unwrap(), b);
        assert_eq!(MacroSet::from_toml(&MacroSet::default().to_toml(HEADER), "t").unwrap(), MacroSet::default());
        for o in TargetOs::ALL.into_iter().filter(|o| *o != TargetOs::Unknown) {
            assert_eq!(crate::parse_os(os_id(o)), Some(o));
        }
    }

    #[test]
    fn header_kept() {
        assert_eq!(leading_comments("# a\n#b\n\n[[macro]]\n"), Some("# a\n#b\n".into()));
        assert_eq!(leading_comments("[[macro]]\n# late\n"), None);
        assert_eq!(leading_comments(""), None);
        assert_eq!(leading_comments(crate::TEMPLATE).unwrap().lines().next(), Some("# HIDCast macros."));
    }

    #[test]
    fn save_is_atomic_and_keeps_the_header() {
        let d = std::env::temp_dir().join(format!("hidcast-macros-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let p = d.join("macros.toml");
        // New file: the default header.
        sample().save(&p).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.starts_with(HEADER));
        assert_eq!(MacroSet::load(&p).unwrap(), sample());
        // The user's own header survives.
        std::fs::write(&p, "# mine\n# all mine\n\n[[macro]]\nname = \"x\"\nsteps = [{ chord = \"A\" }]\n").unwrap();
        MacroSet::builtin().save(&p).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.starts_with("# mine\n# all mine\n\n[[macro]]"), "{text}");
        assert_eq!(MacroSet::load(&p).unwrap(), MacroSet::builtin());
        assert!(!p.with_extension("toml.tmp").exists());
        // An invalid set (duplicate names) never replaces the file.
        let mut bad = sample();
        bad.macros[1].name = bad.macros[0].name.clone();
        assert!(bad.save(&p).is_err());
        assert_eq!(MacroSet::load(&p).unwrap(), MacroSet::builtin());
        std::fs::remove_dir_all(&d).ok();
    }
}
