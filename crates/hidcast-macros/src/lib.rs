//! HIDCast macros, soft keys and the macro runner.
//!
//! - [`MacroSet`]: user macros from `<config dir>/macros.toml` (see
//!   [`TEMPLATE`] for the format, written by `hidcast macros init`).
//! - [`validate`] / [`describe`]: check a macro against a target layout and
//!   list exactly what it sends (for confirmation dialogs).
//! - [`run`]: play a macro over a [`LinkHandle`], cancellable through a
//!   [`CancellationToken`].
//! - [`soft_keys`]: the built-in soft-key panel per target OS (chords the
//!   host OS would otherwise intercept: Ctrl+Alt+Del, Win+L, ⌘Space, …),
//!   and the command layer's [`lock_key`] / [`del_key`].
//!
//! ```toml
//! [[macro]]
//! name = "Login"
//! slot = 1                 # command layer: hotkey prefix, then 1
//! targets = ["bench-1"]    # receiver names; omit for all
//! os = ["windows"]         # target OS (windows, mac, linux, ios, bios); omit for all
//! confirm = true           # always ask before running
//! steps = [{ chord = "Ctrl+Alt+Del" }, { delay_ms = 800 }, { type = "operator" }, { chord = "Tab" }]
//! ```

use std::path::{Path, PathBuf};
use std::time::Duration;

use hidcast_capture::HidKey;
use hidcast_capture::layout::LayoutError;

mod names;
mod parse;
#[cfg(feature = "desktop")]
mod runner;
mod softkeys;
mod write;

pub use hidcast_capture::layout::Layout;
#[cfg(feature = "desktop")]
pub use hidcast_link::LinkHandle;
/// Re-exported so callers don't need their own `tokio-util` dependency.
#[cfg(feature = "desktop")]
pub use tokio_util::sync::CancellationToken;

pub use names::{chord_name, chord_keys, key_name};
pub use parse::TEMPLATE;
#[cfg(feature = "desktop")]
pub use runner::run;
pub use hidcast_proto::os_detect::TargetOs;
pub use write::{HEADER, leading_comments, os_id};
pub use softkeys::{CommandKey, KeySet, SoftKey, del_key, lock_key, soft_key_groups, soft_keys};

/// Longest single `delay_ms` step accepted (60 s).
pub const MAX_DELAY: Duration = Duration::from_secs(60);

/// One macro step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Press the keys in order, hold briefly, release them (`{ chord = "Ctrl+Alt+Del" }`).
    Chord(Vec<HidKey>),
    /// Press and keep holding (`{ press = "Shift" }`).
    Press(Vec<HidKey>),
    /// Release keys held by an earlier `Press` (`{ release = "Shift" }`).
    Release(Vec<HidKey>),
    /// Type text with the target's layout (`{ type = "operator" }`).
    Type(String),
    /// Wait (`{ delay_ms = 800 }`).
    Delay(Duration),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Macro {
    pub name: String,
    /// Command-layer key 1..=9 (hotkey prefix, then the digit).
    pub slot: Option<u8>,
    pub steps: Vec<Step>,
    /// Receiver names this macro is offered for; `None` = all receivers.
    pub targets: Option<Vec<String>>,
    /// Always ask before running (in addition to any first-use confirmation the UI shows).
    pub confirm: bool,
    /// Target operating systems this macro is offered for (`os = ["windows"]`);
    /// `None` = every OS. Never contains [`TargetOs::Unknown`].
    pub os: Option<Vec<TargetOs>>,
}

impl Macro {
    /// Offered for receiver `name`?
    pub fn applies_to(&self, name: &str) -> bool {
        self.targets.as_ref().is_none_or(|t| t.iter().any(|n| n == name))
    }

    /// Offered for a target running `os`? An unknown OS counts as Windows,
    /// like the soft keys ([`KeySet::for_os`]).
    pub fn applies_to_os(&self, os: TargetOs) -> bool {
        let os = if os == TargetOs::Unknown { TargetOs::Windows } else { os };
        self.os.as_ref().is_none_or(|l| l.contains(&os))
    }
}

/// Parse an `os = [...]` entry: `windows`, `mac` / `macos`, `linux`, `ios`
/// (iPhone / iPad), `bios` (BIOS / UEFI).
pub fn parse_os(s: &str) -> Option<TargetOs> {
    match s.trim().to_ascii_lowercase().as_str() {
        "windows" | "win" => Some(TargetOs::Windows),
        "mac" | "macos" | "osx" => Some(TargetOs::MacOs),
        "linux" => Some(TargetOs::Linux),
        "ios" | "ipados" | "ipad" | "iphone" => Some(TargetOs::Ios),
        "bios" | "uefi" => Some(TargetOs::Bios),
        _ => None,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MacroSet {
    pub macros: Vec<Macro>,
}

#[derive(Debug, thiserror::Error)]
pub enum MacroError {
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: std::io::Error },
    /// TOML syntax or content error. `line`/`column` are 1-based.
    #[error("{file}:{line}:{column}: {message}")]
    Parse { file: String, line: usize, column: usize, message: String },
    #[error("macro {name:?}: {message}")]
    Invalid { name: String, message: String },
    #[error("no macro {0:?}")]
    NotFound(String),
    #[error("{} already exists (use --force to overwrite)", .0.display())]
    Exists(PathBuf),
    #[error("macro cancelled")]
    Cancelled,
    #[cfg(feature = "desktop")]
    #[error(transparent)]
    Link(#[from] hidcast_link::LinkError),
    #[error("could not determine the user's config directory")]
    NoConfigDir,
}

pub type Result<T, E = MacroError> = std::result::Result<T, E>;

/// `<config dir>/macros.toml` (the same directory as `receivers.toml`).
#[cfg(feature = "desktop")]
pub fn default_path() -> Result<PathBuf> {
    directories::ProjectDirs::from("", "", "hidcast")
        .map(|p| p.config_dir().join("macros.toml"))
        .ok_or(MacroError::NoConfigDir)
}

impl MacroSet {
    /// Load and check (chords, slots, names) a macros file.
    pub fn load(path: &Path) -> Result<Self> {
        let src = std::fs::read_to_string(path).map_err(|source| MacroError::Io { path: path.into(), source })?;
        parse::parse(&src, &path.display().to_string())
    }

    /// [`default_path`]; a missing file gives [`MacroSet::builtin`].
    #[cfg(feature = "desktop")]
    pub fn load_default() -> Result<Self> {
        let p = default_path()?;
        if p.exists() { Self::load(&p) } else { Ok(Self::builtin()) }
    }

    /// Parse TOML text (`origin` names it in error messages).
    pub fn from_toml(src: &str, origin: &str) -> Result<Self> {
        parse::parse(src, origin)
    }

    /// The examples in [`TEMPLATE`].
    pub fn builtin() -> Self {
        parse::parse(TEMPLATE, "<built-in>").expect("built-in template parses")
    }

    /// Macros offered for receiver `name`, in file order (any OS).
    pub fn for_target(&self, name: &str) -> Vec<&Macro> {
        self.macros.iter().filter(|m| m.applies_to(name)).collect()
    }

    /// Macros offered for receiver `name` when its target runs `os`.
    pub fn for_target_os(&self, name: &str, os: TargetOs) -> Vec<&Macro> {
        self.macros.iter().filter(|m| m.applies_to(name) && m.applies_to_os(os)).collect()
    }

    /// The macro bound to command-layer key `slot` for receiver `target`.
    pub fn by_slot(&self, slot: u8, target: &str) -> Option<&Macro> {
        self.macros.iter().find(|m| m.slot == Some(slot) && m.applies_to(target))
    }

    /// By exact name, else case-insensitive name, else a slot number "1".."9".
    pub fn find(&self, sel: &str, target: Option<&str>) -> Result<&Macro> {
        let ok = |m: &&Macro| target.is_none_or(|t| m.applies_to(t));
        let by_name = self.macros.iter().filter(ok).find(|m| m.name == sel);
        let by_name = by_name.or_else(|| self.macros.iter().filter(ok).find(|m| m.name.eq_ignore_ascii_case(sel)));
        if let Some(m) = by_name {
            return Ok(m);
        }
        if let Ok(slot) = sel.trim().parse::<u8>() {
            let hit = match target {
                Some(t) => self.by_slot(slot, t),
                None => self.macros.iter().find(|m| m.slot == Some(slot)),
            };
            if let Some(m) = hit {
                return Ok(m);
            }
        }
        Err(MacroError::NotFound(sel.to_string()))
    }
}

/// Write [`TEMPLATE`] to `path` (refuses to overwrite unless `force`).
pub fn write_template(path: &Path, force: bool) -> Result<()> {
    if path.exists() && !force {
        return Err(MacroError::Exists(path.into()));
    }
    let io = |source| MacroError::Io { path: path.into(), source };
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(io)?;
    }
    std::fs::write(path, TEMPLATE).map_err(io)
}

/// Check `m` can run on a target with `layout`: every `type` character exists
/// in the layout, delays are sane, `release` only releases pressed keys, and
/// no `type` step runs while `press` keys are held (typing would drop them).
pub fn validate(m: &Macro, layout: Layout) -> Result<()> {
    check(m, Some(layout))
}

/// [`validate`] without the layout check: the structure only (name, slot,
/// steps, held keys, delays). For editors, where the layout isn't known.
pub fn validate_structure(m: &Macro) -> Result<()> {
    check(m, None)
}

fn check(m: &Macro, layout: Option<Layout>) -> Result<()> {
    let bad = |message: String| Err(MacroError::Invalid { name: m.name.clone(), message });
    if m.name.trim().is_empty() {
        return bad("name is empty".into());
    }
    if let Some(s) = m.slot
        && !(1..=9).contains(&s)
    {
        return bad(format!("slot {s} is out of range (1..=9)"));
    }
    if m.steps.is_empty() {
        return bad("has no steps".into());
    }
    let mut held: Vec<HidKey> = Vec::new();
    for (i, s) in m.steps.iter().enumerate() {
        let n = i + 1;
        match s {
            Step::Chord(k) | Step::Press(k) | Step::Release(k) if k.is_empty() => {
                return bad(format!("step {n}: no keys"));
            }
            Step::Chord(_) => {}
            Step::Press(k) => {
                for &key in k {
                    if !held.contains(&key) {
                        held.push(key);
                    }
                }
            }
            Step::Release(k) => {
                for key in k {
                    let Some(p) = held.iter().position(|h| h == key) else {
                        return bad(format!("step {n}: releases {} which no earlier step pressed", key_name(*key)));
                    };
                    held.remove(p);
                }
            }
            Step::Type(t) => {
                if !held.is_empty() {
                    return bad(format!("step {n}: `type` while {} held; release first", chord_name(&held)));
                }
                if let Some(Err(e)) = layout.map(|l| l.strokes(t)) {
                    return bad(match e {
                        LayoutError::Unsupported { ch, pos, layout } => format!(
                            "step {n}: character {ch:?} (U+{:04X}) at position {pos} can't be typed with layout {layout}",
                            ch as u32
                        ),
                        e => format!("step {n}: {e}"),
                    });
                }
            }
            Step::Delay(d) if *d > MAX_DELAY => {
                return bad(format!("step {n}: delay {} ms is longer than {} s", d.as_millis(), MAX_DELAY.as_secs()));
            }
            Step::Delay(_) => {}
        }
    }
    Ok(())
}

/// Human-readable list of exactly what `m` sends, one line per step (plus a
/// final "release all" line if `press` keys are still held at the end).
pub fn describe(m: &Macro) -> Vec<String> {
    let mut out = Vec::with_capacity(m.steps.len() + 1);
    let mut held: Vec<HidKey> = Vec::new();
    for s in &m.steps {
        out.push(match s {
            Step::Chord(k) => format!("chord {}", chord_name(k)),
            Step::Press(k) => {
                held.extend(k.iter().filter(|x| !held.contains(x)).collect::<Vec<_>>());
                format!("press and hold {}", chord_name(k))
            }
            Step::Release(k) => {
                held.retain(|h| !k.contains(h));
                format!("release {}", chord_name(k))
            }
            Step::Type(t) => {
                let n = t.chars().filter(|&c| c != '\r').count();
                format!("type {t:?} ({n} key{})", if n == 1 { "" } else { "s" })
            }
            Step::Delay(d) => format!("wait {} ms", d.as_millis()),
        });
    }
    if !held.is_empty() {
        out.push(format!("release {} (still held at the end)", chord_name(&held)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use hidcast_proto::hid::usage;

    fn m(steps: Vec<Step>) -> Macro {
        Macro { name: "t".into(), slot: None, steps, targets: None, confirm: false, os: None }
    }
    const SHIFT: HidKey = HidKey::Keyboard(usage::LEFT_SHIFT);

    #[test]
    fn validate_layouts() {
        let x = m(vec![Step::Type("a£b".into())]);
        assert!(validate(&x, Layout::EnGb).is_ok());
        let e = validate(&x, Layout::EnUs).unwrap_err().to_string();
        assert!(e.contains("'£'") && e.contains("position 1") && e.contains("en-US"), "{e}");
    }

    #[test]
    fn validate_structure() {
        assert!(validate(&m(vec![]), Layout::EnUs).is_err());
        assert!(validate(&m(vec![Step::Chord(vec![])]), Layout::EnUs).is_err());
        assert!(validate(&m(vec![Step::Release(vec![SHIFT])]), Layout::EnUs).is_err());
        assert!(validate(&m(vec![Step::Press(vec![SHIFT]), Step::Type("a".into())]), Layout::EnUs).is_err());
        assert!(
            validate(&m(vec![Step::Press(vec![SHIFT]), Step::Release(vec![SHIFT]), Step::Type("a".into())]), Layout::EnUs)
                .is_ok()
        );
        assert!(validate(&m(vec![Step::Delay(Duration::from_secs(61))]), Layout::EnUs).is_err());
        let mut s = m(vec![Step::Delay(Duration::ZERO)]);
        s.slot = Some(10);
        assert!(validate(&s, Layout::EnUs).is_err());
    }

    #[test]
    fn describe_lists_every_step() {
        let x = m(vec![
            Step::Chord(chord_keys("Ctrl+Alt+Del").unwrap()),
            Step::Delay(Duration::from_millis(800)),
            Step::Type("operator".into()),
            Step::Press(vec![SHIFT]),
            Step::Chord(chord_keys("Tab").unwrap()),
        ]);
        assert_eq!(
            describe(&x),
            vec![
                "chord Ctrl+Alt+Del",
                "wait 800 ms",
                "type \"operator\" (8 keys)",
                "press and hold Shift",
                "chord Tab",
                "release Shift (still held at the end)",
            ]
        );
    }

    #[test]
    fn set_lookup() {
        let set = MacroSet::from_toml(
            r#"
[[macro]]
name = "A"
slot = 1
targets = ["bench-1"]
steps = [{ chord = "Win+L" }]
[[macro]]
name = "B"
slot = 1
targets = ["bench-2"]
steps = [{ chord = "Win+R" }]
[[macro]]
name = "All"
steps = [{ type = "x" }]
"#,
            "t",
        )
        .unwrap();
        assert_eq!(set.for_target("bench-1").iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["A", "All"]);
        assert_eq!(set.by_slot(1, "bench-2").unwrap().name, "B");
        assert!(set.by_slot(1, "other").is_none());
        assert!(set.by_slot(2, "bench-1").is_none());
        assert_eq!(set.find("all", None).unwrap().name, "All");
        assert_eq!(set.find("1", Some("bench-2")).unwrap().name, "B");
        assert!(set.find("A", Some("bench-2")).is_err());
        assert!(matches!(set.find("nope", None), Err(MacroError::NotFound(_))));
    }

    #[test]
    fn os_scoped_macros() {
        let set = MacroSet::from_toml(
            r#"
[[macro]]
name = "Lock (Windows)"
slot = 1
os = ["windows", "linux"]
steps = [{ chord = "Win+L" }]
[[macro]]
name = "Lock (Mac)"
slot = 1
os = ["mac"]
steps = [{ chord = "Ctrl+Cmd+Q" }]
[[macro]]
name = "Any"
steps = [{ type = "x" }]
"#,
            "t",
        )
        .unwrap();
        let names = |os| set.for_target_os("bench", os).iter().map(|m| m.name.as_str()).collect::<Vec<_>>();
        assert_eq!(names(TargetOs::Windows), ["Lock (Windows)", "Any"]);
        assert_eq!(names(TargetOs::Unknown), ["Lock (Windows)", "Any"], "unknown counts as Windows");
        assert_eq!(names(TargetOs::Linux), ["Lock (Windows)", "Any"]);
        assert_eq!(names(TargetOs::MacOs), ["Lock (Mac)", "Any"]);
        assert_eq!(names(TargetOs::Bios), ["Any"]);
        assert_eq!(set.for_target("bench").len(), 3);
        assert_eq!(set.macros[1].os, Some(vec![TargetOs::MacOs]));
        // Same slot on overlapping OS lists is still an error; bad names too.
        let dup = "[[macro]]\nname = \"a\"\nslot = 1\nos = [\"mac\"]\nsteps = [{ chord = \"A\" }]\n[[macro]]\nname = \"b\"\nslot = 1\nsteps = [{ chord = \"B\" }]\n";
        assert!(MacroSet::from_toml(dup, "t").unwrap_err().to_string().contains("slot 1"));
        let bad = "[[macro]]\nname = \"a\"\nos = [\"amiga\"]\nsteps = [{ chord = \"A\" }]\n";
        let e = MacroSet::from_toml(bad, "t").unwrap_err().to_string();
        assert!(e.contains("amiga") && e.contains("t:3:"), "{e}");
        assert_eq!(parse_os("macOS"), Some(TargetOs::MacOs));
        assert_eq!(parse_os("unknown"), None);
    }

    #[test]
    fn builtin_examples_valid_everywhere() {
        let b = MacroSet::builtin();
        assert!(!b.macros.is_empty());
        for m in &b.macros {
            for l in [Layout::EnUs, Layout::EnGb, Layout::EnGbMac] {
                validate(m, l).unwrap();
            }
            assert!(!describe(m).is_empty());
        }
    }

    #[test]
    fn write_template_refuses_overwrite() {
        let d = std::env::temp_dir().join(format!("hidcast-macros-tpl-{}", std::process::id()));
        let p = d.join("sub/macros.toml");
        let _ = std::fs::remove_dir_all(&d);
        write_template(&p, false).unwrap();
        assert!(matches!(write_template(&p, false), Err(MacroError::Exists(_))));
        write_template(&p, true).unwrap();
        assert_eq!(MacroSet::load(&p).unwrap(), MacroSet::builtin());
        std::fs::remove_dir_all(&d).ok();
    }
}
