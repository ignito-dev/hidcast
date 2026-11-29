//! Adapter over `hidcast-macros`: the controller and GUI only use the types
//! and functions here, so an API change there is a one-file fix.

use std::time::Duration;

use hidcast_capture::HidKey;
use hidcast_link::{Layout, LinkHandle};
use hidcast_macros::{Macro, MacroError, MacroSet};
use tokio_util::sync::CancellationToken;

/// One macro, as the controller and UI see it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacroEntry {
    pub name: String,
    /// Command-layer key 1–9.
    pub slot: Option<u8>,
    /// Always ask before running.
    pub confirm: bool,
    inner: Macro,
}

impl MacroEntry {
    pub fn new(m: Macro) -> Self {
        Self { name: m.name.clone(), slot: m.slot, confirm: m.confirm, inner: m }
    }

    /// Exactly what the macro will send, one line per step.
    pub fn describe(&self) -> Vec<String> {
        hidcast_macros::describe(&self.inner)
    }

    /// Why it can't run on a target with `layout` (e.g. a character the
    /// layout can't type), if anything.
    pub fn problem(&self, layout: Layout) -> Option<String> {
        hidcast_macros::validate(&self.inner, layout).err().map(|e| e.to_string())
    }

    /// Test helper: `chords` are chord strings, each followed by `delay_ms`.
    #[cfg(test)]
    pub fn test(name: &str, slot: Option<u8>, confirm: bool, chords: &[&str], delay_ms: u64) -> Self {
        let mut steps = Vec::new();
        for c in chords {
            steps.push(hidcast_macros::Step::Chord(hidcast_capture::parse_chord(c).expect("test chord")));
            if delay_ms > 0 {
                steps.push(hidcast_macros::Step::Delay(Duration::from_millis(delay_ms)));
            }
        }
        Self::new(Macro { name: name.into(), slot, steps, targets: None, confirm })
    }
}

/// The macros in `set` offered for the receiver called `target`.
pub fn for_target(set: &MacroSet, target: &str) -> Vec<MacroEntry> {
    set.for_target(target).into_iter().cloned().map(MacroEntry::new).collect()
}

/// Error text for a cancelled run (the controller reports it as a notice,
/// not an error).
pub const CANCELLED: &str = "cancelled";

/// Run `m` on the target, reporting `(steps done, total)` after each step.
/// Stops (and releases everything) when `cancel` fires.
pub async fn run(
    link: &LinkHandle,
    m: &MacroEntry,
    layout: Layout,
    key_delay: Duration,
    cancel: &CancellationToken,
    progress: impl FnMut(usize, usize) + Send,
) -> Result<(), String> {
    hidcast_macros::run(link, &m.inner, layout, key_delay, cancel, progress).await.map_err(|e| match e {
        MacroError::Cancelled => CANCELLED.to_string(),
        e => e.to_string(),
    })
}

/// One soft-key panel button.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoftKeyEntry {
    pub label: String,
    pub group: String,
    pub chord: Vec<HidKey>,
}

/// The built-in soft keys, in panel order.
pub fn soft_keys() -> Vec<SoftKeyEntry> {
    hidcast_macros::soft_keys()
        .iter()
        .map(|k| SoftKeyEntry { label: k.label.to_string(), group: k.group.to_string(), chord: k.keys() })
        .filter(|k| !k.chord.is_empty())
        .collect()
}

/// Soft-key group names, in panel order.
pub fn soft_key_groups() -> Vec<String> {
    hidcast_macros::soft_key_groups().iter().map(|g| g.to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soft_keys_parse() {
        let k = soft_keys();
        assert!(k.iter().any(|s| s.label.contains("Del")), "{k:?}");
        assert!(soft_key_groups().iter().all(|g| k.iter().any(|s| &s.group == g)));
    }

    #[test]
    fn describe_lists_steps() {
        let m = MacroEntry::test("x", Some(1), false, &["Win+R"], 50);
        assert_eq!(m.describe().len(), 2);
        assert!(m.problem(Layout::EnUs).is_none());
    }
}
