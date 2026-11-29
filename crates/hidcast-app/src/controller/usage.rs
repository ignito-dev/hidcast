//! Which soft keys the user sends, per target OS, so the "Send keys" row
//! shows their own most-used shortcuts (frecency: recent use counts more
//! than many old uses). Pure: the file I/O is the front-end's
//! [`AppStore`](super::AppStore).

use hidcast_capture::HidKey;
use hidcast_macros::{KeySet, TargetOs, chord_name};
use serde::{Deserialize, Serialize};

use super::macros::SoftKeyEntry;

/// Shortest "Send keys" row.
pub const ROW: usize = 5;
/// Entries kept (the least recently used are dropped beyond this).
const MAX_ENTRIES: usize = 300;
/// A use loses half its weight every this many days.
const HALF_LIFE_DAYS: f64 = 7.0;

/// The usage history (`usage.toml` on desktop).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    #[serde(default, rename = "key")]
    pub entries: Vec<UsageEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageEntry {
    /// The soft-key set: "windows", "mac", "linux", "bios".
    pub os: String,
    /// The chord as [`chord_name`] writes it ("Ctrl+Alt+Del").
    pub chord: String,
    pub count: u32,
    /// Unix seconds.
    pub last_used: u64,
}

/// The id of the soft-key set `os` uses (an unknown OS is Windows).
pub fn set_id(os: TargetOs) -> &'static str {
    match KeySet::for_os(os) {
        KeySet::Windows => "windows",
        KeySet::Mac => "mac",
        KeySet::Linux => "linux",
        KeySet::Bios => "bios",
    }
}

/// Recent use weighted over count: `(1 + ln(1 + count))`, halved every
/// [`HALF_LIFE_DAYS`] since the last use. One use a minute ago beats fifty
/// a month ago; within the same day, more uses win.
pub fn frecency(count: u32, last_used: u64, now: u64) -> f64 {
    if count == 0 {
        return 0.0;
    }
    let age_days = now.saturating_sub(last_used) as f64 / 86_400.0;
    (1.0 + (1.0 + count as f64).ln()) * 0.5f64.powf(age_days / HALF_LIFE_DAYS)
}

impl Usage {
    /// One use of `keys` on a target running `os` at `now`.
    pub fn record(&mut self, os: TargetOs, keys: &[HidKey], now: u64) {
        if keys.is_empty() {
            return;
        }
        let (os, chord) = (set_id(os), chord_name(keys));
        match self.entries.iter_mut().find(|e| e.os == os && e.chord == chord) {
            Some(e) => {
                e.count = e.count.saturating_add(1);
                e.last_used = e.last_used.max(now);
            }
            None => self.entries.push(UsageEntry { os: os.into(), chord, count: 1, last_used: now }),
        }
        if self.entries.len() > MAX_ENTRIES {
            self.entries.sort_by_key(|e| std::cmp::Reverse(e.last_used));
            self.entries.truncate(MAX_ENTRIES);
        }
    }

    fn score(&self, os: &str, keys: &[HidKey], now: u64) -> f64 {
        let chord = chord_name(keys);
        self.entries.iter().find(|e| e.os == os && e.chord == chord).map_or(0.0, |e| frecency(e.count, e.last_used, now))
    }
}

/// The "Send keys" row for a target running `os`: the most-used keys of its
/// set by [`frecency`], then its default keys to fill the row. With no
/// history this is exactly the defaults. The row is as long as the defaults,
/// and at least [`ROW`]. Each chord appears once.
pub fn rank(keys: &[SoftKeyEntry], usage: &Usage, os: TargetOs, now: u64) -> Vec<SoftKeyEntry> {
    let id = set_id(os);
    let defaults: Vec<&SoftKeyEntry> = keys.iter().filter(|k| k.primary).collect();
    let n = defaults.len().max(ROW);
    let mut used: Vec<(f64, usize)> =
        keys.iter().enumerate().map(|(i, k)| (usage.score(id, &k.chord, now), i)).filter(|(s, _)| *s > 0.0).collect();
    // Highest score first; ties keep the panel order.
    used.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut row: Vec<SoftKeyEntry> = Vec::with_capacity(n);
    let candidates = used.iter().map(|&(_, i)| &keys[i]).chain(defaults.iter().copied());
    for k in candidates {
        if row.len() == n {
            break;
        }
        if !row.iter().any(|r| r.chord == k.chord) {
            row.push(k.clone());
        }
    }
    row
}

/// Seconds since the Unix epoch.
pub fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller::macros::soft_keys;

    const DAY: u64 = 86_400;
    const NOW: u64 = 1_800_000_000;

    fn labels(row: &[SoftKeyEntry]) -> Vec<&str> {
        row.iter().map(|k| k.label.as_str()).collect()
    }

    fn chord(s: &str) -> Vec<HidKey> {
        hidcast_capture::parse_chord(s).unwrap()
    }

    #[test]
    fn no_history_gives_the_defaults() {
        for os in TargetOs::ALL {
            let keys = soft_keys(os);
            let row = rank(&keys, &Usage::default(), os, NOW);
            let defaults: Vec<&str> = keys.iter().filter(|k| k.primary).map(|k| k.label.as_str()).collect();
            assert_eq!(labels(&row)[..defaults.len()], defaults[..], "{os:?}");
            assert!(row.len() >= ROW.min(defaults.len()));
        }
        let w = rank(&soft_keys(TargetOs::Windows), &Usage::default(), TargetOs::Windows, NOW);
        assert_eq!(labels(&w), ["Ctrl+Alt+Del", "Lock", "Run", "Task Manager", "Alt+Tab"]);
        // Linux has four defaults and no history: just those.
        assert_eq!(rank(&soft_keys(TargetOs::Linux), &Usage::default(), TargetOs::Linux, NOW).len(), 4);
    }

    #[test]
    fn frecency_prefers_recent_use() {
        assert!(frecency(1, NOW - 60, NOW) > frecency(50, NOW - 30 * DAY, NOW));
        assert!(frecency(20, NOW - 60, NOW) > frecency(1, NOW - 60, NOW));
        assert!(frecency(3, NOW - DAY, NOW) > frecency(3, NOW - 2 * DAY, NOW));
        assert_eq!(frecency(0, NOW, NOW), 0.0);
        // A clock that went backwards counts as "now".
        assert_eq!(frecency(1, NOW + 100, NOW), frecency(1, NOW, NOW));
    }

    #[test]
    fn used_keys_move_to_the_front() {
        let os = TargetOs::Windows;
        let keys = soft_keys(os);
        let mut u = Usage::default();
        for _ in 0..3 {
            u.record(os, &chord("Alt+F4"), NOW - 5 * DAY);
        }
        u.record(os, &chord("F5"), NOW - 60);
        u.record(os, &chord("Win+L"), NOW - 40 * DAY);
        let row = rank(&keys, &u, os, NOW);
        assert_eq!(labels(&row), ["F5", "Alt+F4", "Lock", "Ctrl+Alt+Del", "Run"]);
        // Another OS's history doesn't count, and unknown means Windows.
        assert_eq!(labels(&rank(&soft_keys(TargetOs::MacOs), &u, TargetOs::MacOs, NOW))[0], "Lock");
        assert_eq!(rank(&keys, &u, TargetOs::Unknown, NOW), row);
        // More than a row's worth: only the top ones.
        for (i, c) in ["F1", "F2", "F3", "F4", "F6", "F7"].iter().enumerate() {
            u.record(os, &chord(c), NOW - i as u64);
        }
        let row = rank(&keys, &u, os, NOW);
        assert_eq!(labels(&row), ["F1", "F2", "F3", "F4", "F6"]);
    }

    #[test]
    fn record_counts_and_dedups() {
        let mut u = Usage::default();
        u.record(TargetOs::Unknown, &chord("Ctrl+Alt+Del"), 10);
        u.record(TargetOs::Windows, &chord("ctrl+alt+delete"), 20);
        u.record(TargetOs::Bios, &chord("Ctrl+Alt+Del"), 30);
        u.record(TargetOs::Windows, &[], 40);
        assert_eq!(u.entries.len(), 2);
        assert_eq!(u.entries[0], UsageEntry { os: "windows".into(), chord: "Ctrl+Alt+Del".into(), count: 2, last_used: 20 });
        // BIOS F2 is in two groups but appears once.
        let mut b = Usage::default();
        b.record(TargetOs::Bios, &chord("F2"), NOW);
        let row = rank(&soft_keys(TargetOs::Bios), &b, TargetOs::Bios, NOW);
        assert_eq!(row.iter().filter(|k| k.label == "F2").count(), 1);
        assert_eq!(row[0].label, "F2");
        let text = toml::to_string(&u).unwrap();
        assert_eq!(toml::from_str::<Usage>(&text).unwrap(), u);
        assert_eq!(toml::from_str::<Usage>("").unwrap(), Usage::default());
    }

    #[test]
    fn history_is_bounded() {
        let mut u = Usage::default();
        for i in 0..(MAX_ENTRIES as u64 + 20) {
            u.record(TargetOs::Windows, &[HidKey::Keyboard(0x04 + (i % 200) as u8), HidKey::Keyboard(0x2C)], i);
            u.record(TargetOs::Linux, &[HidKey::Keyboard(0x04 + (i % 200) as u8)], i);
        }
        assert!(u.entries.len() <= MAX_ENTRIES);
        assert!(u.entries.iter().any(|e| e.last_used == MAX_ENTRIES as u64 + 19));
    }
}
