//! A receiver plugged into THIS computer: detection, the "receiver panel"
//! view, and the setup / update / replace-key jobs.
//!
//! UI-agnostic like the rest of the controller: the USB side (detection,
//! bootloader entry, writing firmware) is injected through [`LocalUsb`], the
//! key store through [`super::ReceiverSource`], and Bluetooth through
//! [`super::Radio`]. Blocking [`LocalUsb`] calls run on tokio's blocking pool.

use std::sync::Arc;
use std::time::{Duration, Instant};

use hidcast_link::{Connector, Layout, Link, LinkConfig, LinkEvent};
use hidcast_proto::crypto::Psk;
use hidcast_proto::keypage::KeyPage;
use hidcast_proto::usb::{Flavor, ResetInfo};

use super::{KeyPlatform, Radio, ReceiverInfo, ReceiverSource, copy};

// ------------------------------------------------------------- detection ---

/// What a running receiver says about itself (USB `GET_INFO`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FwInfo {
    /// `None`: blank key page (never set up).
    pub dev_id: Option<u64>,
    pub version: (u8, u8, u8),
    /// `None`: firmware too old to say.
    pub flavor: Option<Flavor>,
    pub board: String,
    pub last_reset: ResetInfo,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootloaderKind {
    /// Adafruit UF2: a USB drive (nice!nano and clones).
    Uf2,
    /// Nordic Open USB bootloader: a serial port (PCA10059).
    NordicDfu,
}

/// What a board in its bootloader has on its key page. A UF2 bootloader
/// shows the board's whole flash to the computer it is plugged into, so
/// this can be read; only the key's ID is kept here, the key itself is read
/// when it is needed ([`LocalUsb::read_key`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BootKey {
    /// Not read: a bootloader that doesn't show it (Nordic DFU), an
    /// unknown board, or the read failed.
    #[default]
    Unknown,
    /// No HIDCast key: never set up.
    Blank,
    /// A key with this ID.
    Id(u64),
}

/// One thing found on this computer's USB.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Detected {
    /// HIDCast firmware running. `info` is `Err` when `GET_INFO` failed.
    Running { serial: Option<String>, info: Result<FwInfo, String> },
    /// A bootloader. `board` = the board profile name when recognised;
    /// `location` = drive path or serial port (opaque, for the flasher).
    Bootloader { kind: BootloaderKind, location: String, board: Option<String>, model: Option<String>, key: BootKey },
}

/// The firmware bundled with the app for one board.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundledInfo {
    pub version: Option<(u8, u8, u8)>,
    pub flavor: Option<Flavor>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UsbBootloaderError {
    /// The firmware stalled the request (release firmware does).
    Refused,
    Failed(String),
}

/// What to write.
#[derive(Clone, Debug)]
pub enum WriteMode {
    /// Firmware only; the key on the board is kept.
    Update,
    /// Firmware plus this key.
    Provision(KeyPage),
    /// This key alone; the firmware on the board is kept (UF2 only).
    KeyOnly(KeyPage),
}

impl WriteMode {
    pub fn key(&self) -> Option<&KeyPage> {
        match self {
            WriteMode::Update => None,
            WriteMode::Provision(k) | WriteMode::KeyOnly(k) => Some(k),
        }
    }
}

/// A new key can be written without the firmware when the board already
/// runs exactly the firmware we would write (same version and flavor) and
/// its bootloader is UF2, which writes only the blocks it receives. Nordic
/// DFU needs a whole application image; outdated or unreadable firmware gets
/// the full image too (pure, tested).
pub fn key_only(running: Option<&FwInfo>, bundled: Option<&BundledInfo>, bootloader: BootloaderKind) -> bool {
    let (Some(r), Some(b)) = (running, bundled) else { return false };
    bootloader == BootloaderKind::Uf2
        && b.version == Some(r.version)
        && b.flavor.is_some()
        && b.flavor == r.flavor
}

/// Whether to recommend installing the bundled firmware over what runs
/// (the panel then makes "Update firmware" its main button).
///
/// Another version or the other flavor is worth offering, except in one
/// direction: development firmware is recommended only to a receiver that
/// already runs development firmware. An app built from source carries a
/// development image, and a receiver with one can be made to give up its
/// key by the computer it is plugged into, so the app must not nudge anyone
/// to put it over release firmware (or over firmware it can't identify).
/// Doing it on purpose stays possible.
pub fn update_recommended(running: &FwInfo, bundled: &BundledInfo) -> bool {
    if bundled.flavor == Some(Flavor::Dev) && running.flavor != Some(Flavor::Dev) {
        return false;
    }
    bundled.version.is_some_and(|v| v != running.version) || (bundled.flavor.is_some() && bundled.flavor != running.flavor)
}

/// Why a write failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriteError {
    /// Nothing was sent: the board is as it was.
    NotStarted(String),
    /// It failed after data went to the bootloader: the board may hold any
    /// part of the image, the key included.
    Interrupted(String),
}

/// This computer's USB, for receivers plugged into it.
pub trait LocalUsb: Send + Sync + 'static {
    /// One cheap poll. Called about every 1.5 s, never on the UI thread.
    fn detect(&self) -> Vec<Detected>;
    /// The bundled firmware for `board`, if this build has one.
    fn bundled(&self, board: &str) -> Option<BundledInfo>;
    /// Blink a running receiver's light (USB request).
    fn identify(&self, serial: Option<&str>) -> Result<(), String>;
    /// USB `ENTER_BOOTLOADER` (dev firmware only).
    fn enter_bootloader_usb(&self, serial: Option<&str>) -> Result<(), UsbBootloaderError>;
    /// Wait for the bootloader of `start`, a running `board` receiver that
    /// was just asked to restart. `before`: everything that was plugged in
    /// when it was asked, by which its bootloader is told from any other
    /// (see [`new_bootloader`]).
    fn wait_bootloader(&self, start: &Detected, board: &str, before: &[Detected], timeout: Duration) -> Result<Detected, NoBootloader>;
    /// Write the bundled firmware for `board` to the bootloader `target`.
    /// `progress` gets 0.0..=1.0.
    fn write(&self, target: &Detected, board: &str, mode: &WriteMode, progress: &mut dyn FnMut(f32)) -> Result<(), WriteError>;
    /// Read the key of the `board` in the bootloader `target` (UF2 only).
    /// `Ok(None)`: it has none.
    fn read_key(&self, target: &Detected, board: &str) -> Result<Option<KeyPage>, String>;
    /// Wait for the receiver that was written to start, and read it. Other
    /// receivers plugged in are not it (see [`look`]).
    fn wait_running(&self, expect: &Expect, timeout: Duration) -> Result<Restarted, RestartError>;
}

/// No USB access (tests).
#[cfg(test)]
pub struct NoLocalUsb;

#[cfg(test)]
impl LocalUsb for NoLocalUsb {
    fn detect(&self) -> Vec<Detected> {
        Vec::new()
    }
    fn bundled(&self, _: &str) -> Option<BundledInfo> {
        None
    }
    fn identify(&self, _: Option<&str>) -> Result<(), String> {
        Err(NO_USB.into())
    }
    fn enter_bootloader_usb(&self, _: Option<&str>) -> Result<(), UsbBootloaderError> {
        Err(UsbBootloaderError::Failed(NO_USB.into()))
    }
    fn wait_bootloader(&self, _: &Detected, _: &str, _: &[Detected], _: Duration) -> Result<Detected, NoBootloader> {
        Err(NoBootloader::NotYet)
    }
    fn write(&self, _: &Detected, _: &str, _: &WriteMode, _: &mut dyn FnMut(f32)) -> Result<(), WriteError> {
        Err(WriteError::NotStarted(NO_USB.into()))
    }
    fn read_key(&self, _: &Detected, _: &str) -> Result<Option<KeyPage>, String> {
        Err(NO_USB.into())
    }
    fn wait_running(&self, _: &Expect, _: Duration) -> Result<Restarted, RestartError> {
        Err(RestartError::NotSeen)
    }
}

#[cfg(test)]
const NO_USB: &str = "no USB access in this mode";

// ---------------------------------------------------- which one is which ---
//
// More than one board can be plugged into this computer. A setup or update
// follows one of them through two USB re-enumerations (into its bootloader,
// then back into HIDCast), and nothing here may take another board for it:
// that would put a key on the wrong board, or report on the wrong one.

/// The same device in two polls: a bootloader by where it is, a running
/// receiver by its USB serial (the chip's ID).
pub fn same_device(a: &Detected, b: &Detected) -> bool {
    match (a, b) {
        (Detected::Bootloader { kind: k1, location: l1, .. }, Detected::Bootloader { kind: k2, location: l2, .. }) => k1 == k2 && l1 == l2,
        (Detected::Running { serial: s1, .. }, Detected::Running { serial: s2, .. }) => s1 == s2,
        _ => false,
    }
}

/// Why a setup or update of one device can't start with what else is
/// plugged in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Conflict {
    /// Another bootloader that could be this board's: the same board, or
    /// one that can't be identified. `location`: where it is.
    OtherBootloader { location: String },
    /// Another running receiver with the same USB serial, or neither has
    /// one.
    SameSerial,
}

impl Conflict {
    pub fn message(&self) -> String {
        match self {
            Conflict::OtherBootloader { .. } => "Another board in update mode is plugged in. Unplug it first, so only this one can be written.".into(),
            Conflict::SameSerial => "Another HIDCast receiver is plugged in, and the two can't be told apart. Unplug the other one first.".into(),
        }
    }
}

/// Whether a setup or update of `start` could hit something else in `found`
/// (pure, tested). `board`: `start`'s board, `None` when unknown.
///
/// Other devices may stay plugged in as long as they can be told from
/// `start` at every step: running receivers by their serial, bootloaders of
/// another board by their board. Refused are:
/// - another bootloader of the same board, or an unidentified one. A UF2
///   drive doesn't say which USB device it is, so the bootloader `start`
///   restarts into could not be told from it for certain;
/// - another running receiver with `start`'s serial (or both without one).
pub fn conflict(found: &[Detected], start: &Detected, board: Option<&str>) -> Option<Conflict> {
    if matches!(start, Detected::Running { .. }) && found.iter().filter(|d| same_device(d, start)).count() > 1 {
        return Some(Conflict::SameSerial);
    }
    found.iter().find_map(|d| match d {
        Detected::Bootloader { location, board: b, .. }
            if !same_device(d, start) && (b.is_none() || board.is_none() || b.as_deref() == board) =>
        {
            Some(Conflict::OtherBootloader { location: location.clone() })
        }
        _ => None,
    })
}

/// Why no bootloader was accepted after a restart request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoBootloader {
    /// The receiver still runs, or nothing new is in update mode.
    NotYet,
    /// Something new in update mode, but not recognisably this board.
    /// `location`: where it is.
    Other { location: String },
    /// More than one new bootloader of this board.
    Several,
    /// Another receiver went away at the same time: the new bootloader may
    /// be that one's.
    Unsure,
}

/// One poll's answer to "has `start` reached its bootloader?" (pure,
/// tested). `before`: everything that was plugged in when it was asked to
/// restart.
///
/// A bootloader doesn't say which receiver it was (a UF2 drive is just a
/// drive), so it is taken for `start`'s only when nothing else can explain
/// it:
/// - `start` no longer runs;
/// - the bootloader was not there before;
/// - it says it is a `board` (any known board when `None`): a drive that
///   doesn't identify itself could be anything;
/// - it is the only such one, and every other receiver that ran before
///   still does (one that was reset by hand just then would look the same).
pub fn new_bootloader(found: &[Detected], start: &Detected, board: Option<&str>, before: &[Detected]) -> Result<Detected, NoBootloader> {
    if found.iter().any(|d| same_device(d, start)) {
        return Err(NoBootloader::NotYet);
    }
    let new = found.iter().filter(|d| matches!(d, Detected::Bootloader { .. }) && !before.iter().any(|p| same_device(p, d)));
    let (ours, other): (Vec<&Detected>, Vec<&Detected>) = new.partition(
        |d| matches!(d, Detected::Bootloader { board: Some(b), .. } if board.is_none_or(|want| want == b.as_str())),
    );
    let d = match (ours.as_slice(), other.first()) {
        ([d], _) => *d,
        ([], Some(Detected::Bootloader { location, .. })) => return Err(NoBootloader::Other { location: location.clone() }),
        ([], _) => return Err(NoBootloader::NotYet),
        _ => return Err(NoBootloader::Several),
    };
    let left = |b: &Detected| matches!(b, Detected::Running { .. }) && !same_device(b, start) && !found.iter().any(|f| same_device(f, b));
    if before.iter().any(left) {
        return Err(NoBootloader::Unsure);
    }
    Ok(d.clone())
}

/// Poll until [`new_bootloader`] finds the bootloader, or `timeout`.
/// Blocking: for [`LocalUsb::wait_bootloader`] implementations.
pub fn wait_new_bootloader(
    mut poll: impl FnMut() -> Vec<Detected>,
    start: &Detected,
    board: Option<&str>,
    before: &[Detected],
    timeout: Duration,
    every: Duration,
) -> Result<Detected, NoBootloader> {
    let t0 = Instant::now();
    loop {
        match new_bootloader(&poll(), start, board, before) {
            Ok(d) => return Ok(d),
            Err(e) if t0.elapsed() >= timeout => return Err(e),
            Err(_) => std::thread::sleep(every),
        }
    }
}

/// How to recognise, after a write, the receiver that was written.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Expect {
    /// Its USB serial, when the job started from it running. The serial is
    /// the chip's ID, so it is the same after any write. `None`: it started
    /// in its bootloader, which has no serial to go by.
    pub serial: Option<String>,
    /// The ID it must report: the key just written, or the key it keeps.
    pub dev_id: Option<u64>,
    /// The serials of the other receivers that were running before the
    /// write: none of them is the one written.
    pub bystanders: Vec<Option<String>>,
}

impl Expect {
    /// For a job on `start`, with `found` plugged in before the write.
    pub fn new(found: &[Detected], start: &Detected, dev_id: Option<u64>) -> Self {
        let serial = match start {
            Detected::Running { serial, .. } => serial.clone(),
            Detected::Bootloader { .. } => None,
        };
        let bystanders = found
            .iter()
            .filter(|d| !same_device(d, start))
            .filter_map(|d| match d {
                Detected::Running { serial, .. } => Some(serial.clone()),
                Detected::Bootloader { .. } => None,
            })
            .collect();
        Expect { serial, dev_id, bystanders }
    }
}

/// The receiver that came back after a write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Restarted {
    pub serial: Option<String>,
    pub info: FwInfo,
    /// It is the receiver that was written: it has its serial, or reports
    /// the expected ID. Otherwise it is only the one receiver that appeared
    /// since the write, which is most likely it.
    pub certain: bool,
}

/// One poll's answer to "is the written receiver back?".
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Look {
    Found(Restarted),
    /// Nothing that could be it (other receivers may be plugged in).
    NotYet,
    /// It is there, but `GET_INFO` failed.
    Unreadable(String),
    /// More than one candidate, and no telling which was written.
    Several,
}

/// Find the written receiver among what runs now (pure, tested):
/// 1. the one with its serial, whatever it reports;
/// 2. else the one that reports the expected ID, unless it is a bystander;
/// 3. else, for a board that started in its bootloader (no serial known),
///    the only receiver that was not running before the write.
///
/// A receiver that was already running before the write is never it.
pub fn look(found: &[Detected], expect: &Expect) -> Look {
    let running: Vec<(&Option<String>, &Result<FwInfo, String>)> = found
        .iter()
        .filter_map(|d| match d {
            Detected::Running { serial, info } => Some((serial, info)),
            Detected::Bootloader { .. } => None,
        })
        .collect();
    let one = |serial: &Option<String>, info: &Result<FwInfo, String>, certain: bool| match info {
        Ok(i) => Look::Found(Restarted { serial: serial.clone(), info: i.clone(), certain }),
        Err(e) => Look::Unreadable(e.clone()),
    };
    if expect.serial.is_some()
        && let Some((serial, info)) = running.iter().find(|(serial, _)| **serial == expect.serial)
    {
        return one(serial, info, true);
    }
    if let Some(id) = expect.dev_id {
        let named_bystander = |serial: &Option<String>| serial.is_some() && expect.bystanders.contains(serial);
        let by_id: Vec<_> =
            running.iter().filter(|(serial, info)| !named_bystander(serial) && info.as_ref().is_ok_and(|i| i.dev_id == Some(id))).collect();
        match by_id.as_slice() {
            [] => {}
            [(serial, info)] => return one(serial, info, true),
            _ => return Look::Several,
        }
    }
    if expect.serial.is_some() {
        return Look::NotYet;
    }
    let new: Vec<_> = running.iter().filter(|(serial, _)| !expect.bystanders.contains(serial)).collect();
    match new.as_slice() {
        [] => Look::NotYet,
        [(serial, info)] => one(serial, info, false),
        _ => Look::Several,
    }
}

/// Why the written receiver was not found running again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestartError {
    /// No receiver that could be it showed up in time.
    NotSeen,
    /// It showed up, but could not be read.
    Unreadable(String),
    /// More than one receiver showed up that could be it.
    Several,
}

/// How long a receiver that has shown up gets to answer `GET_INFO`: its
/// vendor interface can take a moment after it enumerates.
const READ_GRACE: Duration = Duration::from_secs(3);

/// Poll until [`look`] finds the written receiver, or `timeout`. Blocking:
/// for [`LocalUsb::wait_running`] implementations.
pub fn wait_restarted(
    mut poll: impl FnMut() -> Vec<Detected>,
    expect: &Expect,
    timeout: Duration,
    every: Duration,
) -> Result<Restarted, RestartError> {
    let mut deadline = Instant::now() + timeout;
    let mut graced = false;
    loop {
        let last = match look(&poll(), expect) {
            Look::Found(r) => return Ok(r),
            l => l,
        };
        let now = Instant::now();
        if matches!(last, Look::Unreadable(_)) && !graced {
            graced = true;
            deadline = deadline.max(now + READ_GRACE.min(timeout));
        }
        if now >= deadline {
            return Err(match last {
                Look::Unreadable(e) => RestartError::Unreadable(e),
                Look::Several => RestartError::Several,
                Look::NotYet | Look::Found(_) => RestartError::NotSeen,
            });
        }
        std::thread::sleep(every);
    }
}

// ------------------------------------------------------------------ view ---

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalKind {
    /// In its bootloader, board recognised: a new or blank dongle, ready to
    /// set up (or one whose key can't be read there).
    New(BootloaderKind),
    /// In its bootloader, and the key on it is in this computer's key store.
    BootKnown,
    /// In its bootloader, with a key this computer doesn't have (set up on
    /// another computer). Its key can be read and kept ([`LocalJobKind::Adopt`]).
    BootOther,
    /// In a bootloader, but not a board HIDCast knows.
    UnsupportedBoard,
    /// Running HIDCast, its key is in this computer's key store.
    Known,
    /// Running HIDCast with a key this computer doesn't have (set up on
    /// another computer).
    UnknownKey,
    /// Running HIDCast with no key (never set up).
    NoKey,
    /// Running HIDCast, but `GET_INFO` failed.
    Unreadable(String),
}

/// How the app gets a running receiver into its bootloader for an update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdatePath {
    /// USB request (dev firmware).
    Usb,
    /// USB request, then the sealed Bluetooth request if refused (flavor
    /// unknown, key known).
    UsbThenBle,
    /// The sealed `EnterBootloader` over Bluetooth (release firmware, key
    /// known). Safe: the receiver is on this computer's USB.
    Ble,
    /// Neither works: press the reset button twice.
    Manual,
    /// Already in the bootloader.
    Ready,
}

/// Pick the bootloader entry for a running receiver (pure, tested).
pub fn update_path(flavor: Option<Flavor>, key_known: bool) -> UpdatePath {
    match (flavor, key_known) {
        (Some(Flavor::Dev), _) => UpdatePath::Usb,
        (None, true) => UpdatePath::UsbThenBle,
        (None, false) => UpdatePath::Usb,
        (Some(Flavor::Release), true) => UpdatePath::Ble,
        (Some(Flavor::Release), false) => UpdatePath::Manual,
    }
}

/// The receiver panel's model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalDevice {
    pub kind: LocalKind,
    /// Board profile name ("nicenano").
    pub board: Option<String>,
    pub serial: Option<String>,
    pub fw: Option<FwInfo>,
    /// The ID of the key it holds, read in its bootloader (BootKnown,
    /// BootOther).
    pub boot_key: Option<u64>,
    /// Its name in the key store (Known, BootKnown).
    pub name: Option<String>,
    pub layout: Option<Layout>,
    /// Its "Target computer" setting (Known).
    pub os_override: Option<super::TargetOs>,
    /// Its "Swap ⌘ and Ctrl" setting (Known).
    pub swap: super::SwapSetting,
    /// It is the receiver selected for control: taking control would loop.
    pub is_target: bool,
    /// One line: what is plugged in.
    pub summary: String,
    /// `None`: this build has no firmware for the board.
    pub bundled: Option<BundledInfo>,
    /// Installing the bundled firmware is suggested ([`update_recommended`]).
    pub update_recommended: bool,
    pub update_path: UpdatePath,
    /// The last reset was a crash, watchdog or lockup.
    pub reset_problem: bool,
    /// Default name for a new receiver ("HIDCast", "HIDCast 2", …).
    pub default_name: String,
    /// More HIDCast dongles plugged in than this one.
    pub others: usize,
    /// One of the others makes writing this one unsafe ([`conflict`]).
    pub conflict: Option<Conflict>,
}

impl LocalDevice {
    pub fn dev_id(&self) -> Option<u64> {
        self.fw.as_ref().and_then(|f| f.dev_id).or(self.boot_key)
    }
    pub fn is_running(&self) -> bool {
        matches!(self.kind, LocalKind::Known | LocalKind::UnknownKey | LocalKind::NoKey | LocalKind::Unreadable(_))
    }
    /// Setup / update need bundled firmware for a known board, and nothing
    /// else plugged in that it could be confused with.
    pub fn can_write(&self) -> bool {
        self.bundled.is_some() && self.conflict.is_none() && !matches!(self.kind, LocalKind::UnsupportedBoard | LocalKind::Unreadable(_))
    }
    /// Setup and update would install development firmware
    /// ([`DEV_FIRMWARE_WARNING`]).
    pub fn bundled_is_dev(&self) -> bool {
        self.bundled.as_ref().is_some_and(|b| b.flavor == Some(Flavor::Dev))
    }
    pub fn bundled_text(&self) -> String {
        match &self.bundled {
            Some(b) => fw_text(b.version, b.flavor),
            None => "none in this build".into(),
        }
    }
    pub fn fw_text(&self) -> Option<String> {
        self.fw.as_ref().map(|f| fw_text(Some(f.version), f.flavor))
    }
    pub fn reset_text(&self) -> Option<String> {
        self.fw.as_ref().map(|f| cap(f.last_reset.describe()))
    }
}

/// "0.1.0 (release)".
pub fn fw_text(v: Option<(u8, u8, u8)>, flavor: Option<Flavor>) -> String {
    let v = v.map(|(a, b, c)| format!("{a}.{b}.{c}")).unwrap_or_else(|| "?".into());
    match flavor {
        Some(f) => format!("{v} ({})", f.name()),
        None => v,
    }
}

fn cap(s: &str) -> String {
    super::banner::cap_first(s)
}

/// "HIDCast", or "HIDCast 2", "HIDCast 3"… when taken (case-insensitive).
pub fn default_receiver_name<'a>(taken: impl IntoIterator<Item = &'a str>) -> String {
    let taken: Vec<String> = taken.into_iter().map(str::to_lowercase).collect();
    (1u32..)
        .map(|n| if n == 1 { "HIDCast".to_string() } else { format!("HIDCast {n}") })
        .find(|c| !taken.contains(&c.to_lowercase()))
        .unwrap_or_else(|| "HIDCast".into())
}

/// The device the panel shows: a running receiver that is the selected
/// target first, then other running ones, then bootloaders.
pub fn pick(found: &[Detected], selected: Option<u64>) -> Option<&Detected> {
    let rank = |d: &Detected| match d {
        Detected::Running { info: Ok(i), .. } if i.dev_id.is_some() && i.dev_id == selected => 0,
        Detected::Running { .. } => 1,
        Detected::Bootloader { board: Some(_), .. } => 2,
        Detected::Bootloader { .. } => 3,
    };
    found.iter().min_by_key(|d| rank(d))
}

/// Turn a poll into the panel model (pure, tested). A running receiver that
/// is the selected target comes first, then other running ones, then
/// bootloaders.
pub fn resolve(
    found: &[Detected],
    receivers: &[ReceiverInfo],
    selected: Option<u64>,
    bundled: &dyn Fn(&str) -> Option<BundledInfo>,
    platform: KeyPlatform,
) -> Option<LocalDevice> {
    let d = pick(found, selected)?;
    let default_name = default_receiver_name(receivers.iter().map(|r| r.name.as_str()));
    let host = copy::host(platform);
    let mut dev = match d {
        Detected::Bootloader { kind, board, model, key, .. } => {
            let label = model.clone().unwrap_or_else(|| "A board".into());
            let boot_key = match key {
                BootKey::Id(id) => Some(*id),
                BootKey::Blank | BootKey::Unknown => None,
            };
            let known = boot_key.and_then(|id| receivers.iter().find(|r| r.dev_id == id));
            match board {
                Some(b) => LocalDevice {
                    kind: match (boot_key, known) {
                        (Some(_), Some(_)) => LocalKind::BootKnown,
                        (Some(_), None) => LocalKind::BootOther,
                        (None, _) => LocalKind::New(*kind),
                    },
                    board: Some(b.clone()),
                    serial: None,
                    fw: None,
                    boot_key,
                    name: known.map(|k| k.name.clone()),
                    layout: known.map(|k| k.layout),
                    os_override: known.and_then(|k| k.os_override),
                    swap: known.map(|k| k.swap).unwrap_or_default(),
                    is_target: false,
                    summary: match (boot_key, known) {
                        (Some(_), Some(k)) => format!("{} is plugged into {host}, in update mode.", copy::target_label(&k.name)),
                        (Some(_), None) => format!("A HIDCast receiver set up on another computer is plugged into {host}, in update mode."),
                        (None, _) => format!("{label} is plugged into {host}, ready to be set up."),
                    },
                    bundled: bundled(b),
                    update_recommended: false,
                    update_path: UpdatePath::Ready,
                    reset_problem: false,
                    default_name,
                    others: 0,
                    conflict: None,
                },
                None => LocalDevice {
                    kind: LocalKind::UnsupportedBoard,
                    board: None,
                    serial: None,
                    fw: None,
                    boot_key: None,
                    name: None,
                    layout: None,
                    os_override: None,
                    swap: Default::default(),
                    is_target: false,
                    summary: format!("{label} in update mode is plugged into {host}, but HIDCast doesn't support this board."),
                    bundled: None,
                    update_recommended: false,
                    update_path: UpdatePath::Manual,
                    reset_problem: false,
                    default_name,
                    others: 0,
                    conflict: None,
                },
            }
        }
        Detected::Running { serial, info: Err(e) } => LocalDevice {
            kind: LocalKind::Unreadable(e.clone()),
            board: None,
            serial: serial.clone(),
            fw: None,
            boot_key: None,
            name: None,
            layout: None,
            os_override: None,
            swap: Default::default(),
            is_target: false,
            summary: format!("A HIDCast receiver is plugged into {host}, but it can't be read: {e}"),
            bundled: None,
            update_recommended: false,
            update_path: UpdatePath::Manual,
            reset_problem: false,
            default_name,
            others: 0,
            conflict: None,
        },
        Detected::Running { serial, info: Ok(i) } => {
            let known = i.dev_id.and_then(|id| receivers.iter().find(|r| r.dev_id == id));
            let kind = match (i.dev_id, known) {
                (None, _) => LocalKind::NoKey,
                (Some(_), Some(_)) => LocalKind::Known,
                (Some(_), None) => LocalKind::UnknownKey,
            };
            let b = bundled(&i.board);
            let update_recommended = b.as_ref().is_some_and(|b| update_recommended(i, b));
            let r = i.last_reset;
            let summary = match (&kind, known) {
                (LocalKind::Known, Some(k)) => format!("{} is plugged into {host}.", copy::target_label(&k.name)),
                (LocalKind::NoKey, _) => format!("A HIDCast receiver that isn't set up is plugged into {host}."),
                _ => format!("A HIDCast receiver set up on another computer is plugged into {host}."),
            };
            LocalDevice {
                update_path: update_path(i.flavor, known.is_some()),
                kind,
                board: Some(i.board.clone()),
                serial: serial.clone(),
                fw: Some(i.clone()),
                boot_key: None,
                name: known.map(|k| k.name.clone()),
                layout: known.map(|k| k.layout),
                os_override: known.and_then(|k| k.os_override),
                swap: known.map(|k| k.swap).unwrap_or_default(),
                is_target: known.is_some() && i.dev_id == selected,
                summary,
                bundled: b,
                update_recommended,
                reset_problem: r.panic || r.resetreas & (ResetInfo::DOG | ResetInfo::LOCKUP) != 0,
                default_name,
                others: 0,
                conflict: None,
            }
        }
    };
    dev.others = found.len() - 1;
    dev.conflict = dev.board.as_deref().and_then(|b| conflict(found, d, Some(b)));
    Some(dev)
}

/// Why take control is off while `d` is plugged in here.
pub fn loop_reason(p: KeyPlatform) -> String {
    format!("This receiver is plugged into {}. Plug it into the computer you want to control.", copy::host(p))
}

/// Two presses of the reset button. Firmware 2.5.0 and later waits 3 s for
/// the second one and shows it on the LED; before that the bootloader's own
/// half second applies. "Twice quickly" works for both.
pub const MANUAL_BOOTLOADER: &str = "Press the receiver's button twice quickly to put it in update mode.";

/// The same step as [`MANUAL_BOOTLOADER`], as the window's card: a title and
/// what follows from it.
pub const BUTTON_TITLE: &str = "Press the receiver's button twice quickly";
pub const BUTTON_THEN_SET_UP: &str = "That puts it in update mode, and you can set it up here.";
/// For a receiver from another computer.
pub const BUTTON_THEN_CHOOSE: &str = "That puts it in update mode. Then you can use it from this computer too, or set it up again.";
pub const BUTTON_THEN_UPDATE: &str = "That puts it in update mode. Then choose \"Update firmware only\".";

pub const REPLACE_KEY_WARNING: &str = "Any other computer paired with this receiver will stop working with it.";

/// Under the button that keeps the key of a receiver from another computer.
pub const ADOPT_WHAT: &str =
    "Keeps its key, so the computers that already use it keep working. The key is copied to this computer and the receiver's firmware is updated.";
/// The other choice, next to its button.
pub const NEW_KEY_INSTEAD: &str = "Or give it a new key. Any other computer paired with this receiver will stop working with it.";
/// Under "Update firmware" for a receiver of this computer in update mode.
pub const UPDATE_KEEPS_KEY: &str = "Its key stays as it is. To leave update mode without updating, unplug it and plug it in again.";

/// Shown above setup and update when the app's firmware for the board is a
/// development build (an app built from source, not a release).
pub const DEV_FIRMWARE_WARNING: &str =
    "This build of HIDCast installs development firmware. Whatever computer the receiver is then plugged into can read its key. For development only.";

// ------------------------------------------------------------------- jobs ---

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalJobKind {
    /// New key + firmware (new dongle, "Set up again", "Replace key").
    SetUp,
    /// Firmware only, key kept.
    Update,
    /// A receiver set up on another computer, in its bootloader: read its
    /// key, save it here, then write the firmware and keep the key (which
    /// also restarts it). Other computers that have the key keep working.
    Adopt,
}

/// A setup or update in progress, or its result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalJobView {
    pub kind: LocalJobKind,
    /// "Setting up the receiver".
    pub title: String,
    /// What it is doing now.
    pub step: String,
    /// Writing progress in percent, `None` while waiting.
    pub percent: Option<u8>,
    /// `Some` once finished: Ok(message) or Err(error).
    pub outcome: Option<Result<String, String>>,
    /// The receiver's name for the USB view while it re-enumerates (its
    /// stored name, or the name it is being set up with).
    pub device: Option<String>,
    /// The dongle was seen on USB again after the job finished; when it
    /// then goes away, the result is cleared (it was unplugged).
    pub seen_after: bool,
}

impl LocalJobView {
    pub fn running(&self) -> bool {
        self.outcome.is_none()
    }
}

/// Progress from a job to the controller.
#[derive(Clone, Debug)]
pub enum JobStep {
    Step(String),
    Fraction(f32),
}

/// A job request, resolved by the controller from the panel state.
#[derive(Clone)]
pub struct JobRequest {
    pub kind: LocalJobKind,
    /// What the panel saw when the user clicked.
    pub start: Detected,
    pub board: String,
    /// The key in our store for this receiver (it is replaced on SetUp).
    pub old: Option<ReceiverInfo>,
    /// SetUp: name and layout for the new key.
    pub name: String,
    pub layout: Layout,
    /// Adjust the temporary Bluetooth link (tests).
    pub link_tweak: Option<super::LinkTweak>,
    pub bootloader_timeout: Duration,
    pub restart_timeout: Duration,
}

pub struct JobCtx {
    pub usb: Arc<dyn LocalUsb>,
    pub store: Arc<dyn ReceiverSource>,
    pub radio: Arc<dyn Radio>,
    pub progress: Arc<dyn Fn(JobStep) + Send + Sync>,
}

impl JobCtx {
    fn step(&self, s: impl Into<String>) {
        (self.progress)(JobStep::Step(s.into()))
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.map_err(|e| format!("internal: {e}"))
}

/// Open a session with `connector` and send the sealed `EnterBootloader`.
/// Shared by `hidcast bootloader` / `flash --update` and the window.
pub async fn enter_bootloader_over_link(
    connector: Box<dyn Connector>,
    cfg: LinkConfig,
    log: impl Fn(String) + Send + 'static,
) -> Result<(), String> {
    let (link, mut events) = Link::spawn(super::DynConnector(connector), cfg, None);
    let logger = tokio::spawn(async move {
        while let Some(e) = events.recv().await {
            match e {
                LinkEvent::Connecting { attempt } if attempt > 1 => log(format!("retrying (attempt {attempt})...")),
                LinkEvent::Disconnected(r) => log::info!("link: {r}"),
                LinkEvent::Error(m) => log(format!("link: {m}")),
                _ => {}
            }
        }
    });
    let r = async {
        link.wait_active(Duration::from_secs(30))
            .await
            .map_err(|e| format!("could not open a Bluetooth session to the receiver: {e}"))?;
        link.enter_bootloader().await.map_err(|e| format!("EnterBootloader over Bluetooth: {e}"))
    }
    .await;
    link.shutdown().await;
    logger.abort();
    r
}

/// Put a running receiver into its bootloader, by the path [`update_path`]
/// picks, and wait for the bootloader. Returns it unchanged if it already is
/// one. `found`: what was plugged in just before.
async fn ensure_bootloader(ctx: &JobCtx, req: &JobRequest, found: &[Detected]) -> Result<Detected, String> {
    let (serial, info) = match &req.start {
        Detected::Bootloader { .. } => return Ok(req.start.clone()),
        Detected::Running { serial, info } => (serial.clone(), info.clone()),
    };
    let flavor = info.as_ref().ok().and_then(|i| i.flavor);
    let key = req.old.as_ref().map(|o| (o.dev_id, o.psk));
    let path = update_path(flavor, key.is_some());
    let try_ble = |why: String| async move {
        let Some((dev_id, psk)) = key else { return Err(format!("{why}. {MANUAL_BOOTLOADER}")) };
        ctx.step("Asking the receiver over Bluetooth to restart in update mode…");
        ble_enter_bootloader(ctx, dev_id, psk, req.link_tweak.clone()).await.map_err(|e| format!("{e}. {MANUAL_BOOTLOADER}"))
    };
    match path {
        UpdatePath::Ready => {}
        UpdatePath::Manual => return Err(MANUAL_BOOTLOADER.into()),
        UpdatePath::Ble => try_ble("release firmware".into()).await?,
        UpdatePath::Usb | UpdatePath::UsbThenBle => {
            ctx.step("Restarting the receiver in update mode…");
            let usb = ctx.usb.clone();
            let s = serial.clone();
            match blocking(move || usb.enter_bootloader_usb(s.as_deref())).await? {
                Ok(()) => {}
                Err(UsbBootloaderError::Refused) => try_ble("The receiver refused the USB request".into()).await?,
                Err(UsbBootloaderError::Failed(e)) => try_ble(format!("USB request failed: {e}")).await?,
            }
        }
    }
    ctx.step("Waiting for update mode…");
    let usb = ctx.usb.clone();
    let (start, board, before, t) = (req.start.clone(), req.board.clone(), found.to_vec(), req.bootloader_timeout);
    blocking(move || usb.wait_bootloader(&start, &board, &before, t)).await?.map_err(|e| match e {
        NoBootloader::NotYet => format!("The receiver didn't reach update mode. {MANUAL_BOOTLOADER}"),
        NoBootloader::Other { .. } => {
            "A board reached update mode, but it isn't recognised as this receiver, so nothing was written. Unplug it and plug it in again.".into()
        }
        NoBootloader::Several => {
            "More than one board reached update mode at once, so nothing was written. Unplug all but this receiver and try again.".into()
        }
        NoBootloader::Unsure => {
            "Another receiver went away at the same moment, so it isn't certain which board is in update mode, and nothing was written. \
             Unplug the others and try again."
                .into()
        }
    })
}

async fn ble_enter_bootloader(ctx: &JobCtx, dev_id: u64, psk: Psk, tweak: Option<super::LinkTweak>) -> Result<(), String> {
    let rx = ReceiverInfo { dev_id, psk, ..Default::default() };
    let c = ctx.radio.connector(&rx).await?;
    let mut cfg = LinkConfig::new(dev_id, psk);
    cfg.reconnect = false;
    if let Some(t) = tweak {
        t(&mut cfg);
    }
    match enter_bootloader_over_link(c, cfg, |m| log::info!("{m}")).await {
        Ok(()) => Ok(()),
        // The ack can be lost when the receiver resets first: the caller
        // looks for the bootloader anyway.
        Err(e) if e.contains("acknowledge") => {
            log::info!("{e}; looking for the bootloader anyway");
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// The key-store side of a setup. The new key is stored before the write,
/// so a written board is never left with a key nobody has, and the key it
/// replaces stays in the store until the receiver is seen running with the
/// new one. While it isn't known which key the receiver holds, both are
/// kept: a key is only ever removed when the receiver certainly doesn't
/// have it.
///
/// Names are unique in the store, so a replaced key that has the new key's
/// name is parked under another name meanwhile.
///
/// Dropping it before the write started (the job was cancelled) undoes the
/// change.
struct PendingKey {
    store: Arc<dyn ReceiverSource>,
    new_id: u64,
    new_name: String,
    /// The new key is in the store.
    added: bool,
    old: Option<Replaced>,
    undo_on_drop: bool,
}

/// The key a setup replaces.
struct Replaced {
    dev_id: u64,
    name: String,
    /// The name it has in the store while the new key carries its own.
    parked_as: Option<String>,
}

/// A free name for a key whose own name goes to its replacement:
/// "bench-1 (previous key)", "bench-1 (previous key 2)", …
fn parked_name(name: &str, taken: &[String]) -> String {
    (1u32..)
        .map(|n| if n == 1 { format!("{name} (previous key)") } else { format!("{name} (previous key {n})") })
        .find(|c| !taken.contains(c))
        .unwrap_or_else(|| format!("{name} (previous key)"))
}

impl PendingKey {
    /// Store `rx`, the new key for a `board` receiver, next to the key it
    /// replaces (`old`).
    fn stage(store: Arc<dyn ReceiverSource>, rx: &ReceiverInfo, board: &str, old: Option<&ReceiverInfo>) -> Result<Self, String> {
        let mut pk = PendingKey {
            store,
            new_id: rx.dev_id,
            new_name: rx.name.clone(),
            added: false,
            old: old.map(|o| Replaced { dev_id: o.dev_id, name: o.name.clone(), parked_as: None }),
            undo_on_drop: true,
        };
        if let Some(o) = pk.old.as_mut().filter(|o| o.name == rx.name) {
            let parked = pk
                .store
                .list()
                .map(|l| parked_name(&o.name, &l.into_iter().map(|r| r.name).collect::<Vec<_>>()))
                .and_then(|parked| pk.store.rename(o.dev_id, &parked).map(|()| parked))
                .map_err(|e| format!("Could not replace the old key: {e}"))?;
            o.parked_as = Some(parked);
        }
        // On an error, dropping `pk` puts the old key's name back.
        pk.store.add(rx, board).map_err(|e| format!("Could not save the key: {e}"))?;
        pk.added = true;
        save_prefs(&*pk.store, rx).map_err(|e| format!("Could not save the key: {e}"))?;
        Ok(pk)
    }

    /// The write is about to start: from here the board may have the new
    /// key, so a cancelled job no longer undoes the change.
    fn hold(&mut self) {
        self.undo_on_drop = false;
    }

    /// The receiver certainly doesn't have the new key: remove it, and give
    /// the old key its name back.
    fn discard(&mut self) {
        self.undo_on_drop = false;
        if std::mem::take(&mut self.added)
            && let Err(e) = self.store.forget(self.new_id)
        {
            log::warn!("could not remove the unused key {:016x}: {e}", self.new_id);
        }
        if let Some(o) = &mut self.old
            && o.parked_as.take().is_some()
            && let Err(e) = self.store.rename(o.dev_id, &o.name)
        {
            log::warn!("could not restore the name of {:?}: {e}", o.name);
        }
    }

    /// The receiver runs with the new key: the old one is of no use now.
    fn commit(&mut self) {
        self.undo_on_drop = false;
        if let Some(o) = self.old.take()
            && let Err(e) = self.store.forget(o.dev_id)
        {
            log::warn!("could not remove the replaced key {:016x}: {e}", o.dev_id);
        }
    }

    /// It isn't known which key the receiver holds: keep both. Returns that
    /// as a sentence for the user.
    fn keep(&mut self) -> String {
        self.undo_on_drop = false;
        match &self.old {
            Some(o) => format!(
                "Both keys stay saved, in case the receiver has either: the new one as “{}”, the old one as “{}”.",
                self.new_name,
                o.parked_as.as_ref().unwrap_or(&o.name)
            ),
            None => format!("The new key stays saved as “{}”, in case the receiver has it.", self.new_name),
        }
    }
}

impl Drop for PendingKey {
    fn drop(&mut self) {
        if self.undo_on_drop {
            self.discard();
        }
    }
}

/// Store `rx`'s layout, and its target OS and swap settings when not automatic.
fn save_prefs(store: &dyn ReceiverSource, rx: &ReceiverInfo) -> Result<(), String> {
    store.set_layout(rx.dev_id, rx.layout)?;
    if rx.os_override.is_some() {
        store.set_target_os(rx.dev_id, rx.os_override)?;
    }
    if rx.swap != super::SwapSetting::Auto {
        store.set_swap(rx.dev_id, rx.swap)?;
    }
    if rx.typing != super::typing::TypeOptions::default() {
        store.set_typing(rx.dev_id, rx.typing)?;
    }
    Ok(())
}

fn new_key() -> Result<KeyPage, String> {
    let mut psk = [0u8; 32];
    getrandom::fill(&mut psk).map_err(|e| format!("random number generator failed: {e}"))?;
    let dev_id = getrandom::u64().map_err(|e| format!("random number generator failed: {e}"))?;
    Ok(KeyPage { dev_id, psk })
}

/// What came back after a write, against the key it must now report.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    /// The written receiver runs, with the right key.
    Verified(FwInfo),
    /// The written receiver runs, but with another key or none.
    NotApplied,
    /// It can't be said. Why, as sentences for the user.
    Unknown(String),
}

/// Judge the outcome of a write (pure, tested). `key`: the ID of the key
/// that was written, if one was.
fn verdict(key: Option<u64>, back: Result<Restarted, RestartError>) -> Verdict {
    match back {
        Ok(r) if key.is_none_or(|id| r.info.dev_id == Some(id)) => Verdict::Verified(r.info),
        Ok(r) if r.certain => Verdict::NotApplied,
        // Only "a receiver that wasn't there before": too little to throw
        // a key away on.
        Ok(_) => Verdict::Unknown(
            "A receiver started after the write, but it doesn't have the key that was written. If it is this receiver, set it up again.".into(),
        ),
        Err(RestartError::NotSeen) => Verdict::Unknown(
            "The receiver was written, but it didn't come back in time, so the result couldn't be checked. Unplug it and plug it in again.".into(),
        ),
        Err(RestartError::Unreadable(e)) => Verdict::Unknown(format!(
            "The receiver was written and restarted, but it can't be read ({e}), so the result couldn't be checked. Unplug it and plug it in again."
        )),
        Err(RestartError::Several) => Verdict::Unknown(
            "The receiver was written, but more than one receiver started at once, so the result couldn't be checked. Unplug the others, then plug this one in again."
                .into(),
        ),
    }
}

/// Run a setup or update to the end. Ok = the message for the panel.
pub async fn run_job(ctx: JobCtx, req: JobRequest) -> Result<String, String> {
    let name = req.name.trim();
    if req.kind != LocalJobKind::Update && name.is_empty() {
        return Err("Give the receiver a name.".into());
    }
    // What is plugged in right now: the panel's poll can be over a second
    // old, and everything below tells this receiver from the rest by it.
    let usb = ctx.usb.clone();
    let found = blocking(move || usb.detect()).await?;
    // Also what makes the Bluetooth request safe: it must reach a receiver
    // on this computer's USB, never one plugged into a target.
    if !found.iter().any(|d| same_device(d, &req.start)) {
        return Err("That receiver is gone. Plug it in again.".into());
    }
    if let Some(c) = conflict(&found, &req.start, Some(&req.board)) {
        return Err(c.message());
    }
    let target = ensure_bootloader(&ctx, &req, &found).await?;
    let is_dfu = matches!(target, Detected::Bootloader { kind: BootloaderKind::NordicDfu, .. });
    let running = match &req.start {
        Detected::Running { info: Ok(i), .. } => Some(i),
        _ => None,
    };

    let mut pending = None;
    let mut adopted = None;
    let mode = match req.kind {
        LocalJobKind::Adopt => {
            if is_dfu {
                return Err("This board's update mode doesn't show its key, so the key can't be kept. Set it up again instead.".into());
            }
            ctx.step("Reading the receiver's key…");
            let (usb, t, b) = (ctx.usb.clone(), target.clone(), req.board.clone());
            let k = blocking(move || usb.read_key(&t, &b))
                .await?
                .map_err(|e| format!("The receiver's key couldn't be read: {e}"))?
                .ok_or("This receiver has no key yet. Set it up instead.")?;
            adopted = Some(Adopted::save(&*ctx.store, &k, name, req.layout, &req.board)?);
            // The key page is left alone: the firmware is written so the
            // receiver is current, and restarts.
            WriteMode::Update
        }
        LocalJobKind::Update if is_dfu => {
            // The DFU bootloader erases the key page: re-send the known key.
            let o = req.old.as_ref().ok_or("A firmware-only update of this board needs its key. Set it up again instead.")?;
            WriteMode::Provision(KeyPage { dev_id: o.dev_id, psk: o.psk })
        }
        LocalJobKind::Update => WriteMode::Update,
        LocalJobKind::SetUp => {
            let k = new_key()?;
            // A new key for a known receiver keeps its target settings.
            let old = req.old.as_ref();
            let rx = ReceiverInfo {
                dev_id: k.dev_id,
                psk: k.psk,
                name: name.to_string(),
                layout: req.layout,
                os_override: old.and_then(|o| o.os_override),
                swap: old.map(|o| o.swap).unwrap_or_default(),
                typing: old.map(|o| o.typing).unwrap_or_default(),
            };
            pending = Some(PendingKey::stage(ctx.store.clone(), &rx, &req.board, old)?);
            let kind = match &target {
                Detected::Bootloader { kind, .. } => *kind,
                Detected::Running { .. } => BootloaderKind::Uf2,
            };
            if key_only(running, ctx.usb.bundled(&req.board).as_ref(), kind) {
                WriteMode::KeyOnly(k)
            } else {
                WriteMode::Provision(k)
            }
        }
    };
    // The key it reports afterwards: the one written, else the one it has.
    let key = mode.key().map(|k| k.dev_id).or(adopted.as_ref().map(|a: &Adopted| a.dev_id));
    let expect = Expect::new(&found, &req.start, key.or(running.and_then(|i| i.dev_id)));

    ctx.step(if matches!(mode, WriteMode::KeyOnly(_)) { "Writing the new key…" } else { "Writing firmware…" });
    (ctx.progress)(JobStep::Fraction(0.));
    if let Some(p) = pending.as_mut() {
        p.hold();
    }
    let usb = ctx.usb.clone();
    let progress = ctx.progress.clone();
    let p2 = progress.clone();
    let (t2, board, m2) = (target.clone(), req.board.clone(), mode.clone());
    let written = blocking(move || usb.write(&t2, &board, &m2, &mut |f| p2(JobStep::Fraction(f))))
        .await
        .unwrap_or_else(|e| Err(WriteError::Interrupted(e)));
    match written {
        Ok(()) => {}
        Err(WriteError::NotStarted(e)) => {
            if let Some(p) = pending.as_mut() {
                p.discard();
            }
            return Err(match &adopted {
                // The key was read from the receiver, so it is good
                // whatever became of the firmware.
                Some(a) => format!(
                    "Its key is saved on this computer as “{}”, but its firmware wasn't updated: {e}. Unplug the receiver and plug it in again to use it.",
                    a.name
                ),
                None => format!("Writing failed: {e}"),
            });
        }
        Err(WriteError::Interrupted(e)) => {
            return Err(match (pending.as_mut(), &adopted) {
                (Some(p), _) => format!("Writing failed: {e}. Part of it may have reached the receiver. {}", p.keep()),
                (None, Some(a)) => {
                    format!("Writing the firmware failed: {e}. Its key is saved on this computer as “{}”. Update its firmware to finish.", a.name)
                }
                (None, None) => format!("Writing failed: {e}"),
            });
        }
    }

    progress(JobStep::Step("Waiting for the receiver to restart…".into()));
    let usb = ctx.usb.clone();
    let t = req.restart_timeout;
    let back = blocking(move || usb.wait_running(&expect, t)).await.unwrap_or_else(|e| Err(RestartError::Unreadable(e)));
    match (verdict(key, back), pending.as_mut(), &adopted) {
        (Verdict::Verified(_), Some(p), _) => {
            p.commit();
            Ok("Done. Unplug it and plug it into the computer you want to control.".into())
        }
        (Verdict::Verified(_), None, Some(_)) => Ok(ADOPTED.into()),
        (Verdict::Verified(i), None, None) => Ok(format!("Updated to {}.", fw_text(Some(i.version), i.flavor))),
        (Verdict::NotApplied, Some(p), _) => {
            p.discard();
            Err("The receiver restarted without the new key. Try again.".into())
        }
        (Verdict::NotApplied, None, Some(a)) => {
            a.undo(&*ctx.store);
            Err("The receiver restarted with another key than the one read from it, so that key wasn't kept. Try again.".into())
        }
        (Verdict::NotApplied, None, None) => Err("The receiver restarted without its key. Set it up again.".into()),
        (Verdict::Unknown(why), Some(p), _) => Err(format!("{why} {}", p.keep())),
        (Verdict::Unknown(why), None, Some(a)) => Err(format!("{why} Its key is saved on this computer as “{}”.", a.name)),
        (Verdict::Unknown(why), None, None) => Err(why),
    }
}

/// What a finished [`LocalJobKind::Adopt`] says.
pub const ADOPTED: &str = "Done. Its key is saved on this computer, and the computers that already use it keep working.";

/// The key of a receiver from another computer, read from it and saved here.
struct Adopted {
    dev_id: u64,
    /// The name it is saved under.
    name: String,
    /// This job added it (it wasn't saved here already).
    added: bool,
}

impl Adopted {
    /// Save `k`, the key read from a `board` receiver, under `name`. A key
    /// that is saved here already is left as it is.
    fn save(store: &dyn ReceiverSource, k: &KeyPage, name: &str, layout: Layout, board: &str) -> Result<Self, String> {
        let saved = store.list().map_err(|e| format!("Could not read the saved receivers: {e}"))?;
        match saved.iter().find(|r| r.dev_id == k.dev_id) {
            Some(r) if r.psk == k.psk => Ok(Adopted { dev_id: k.dev_id, name: r.name.clone(), added: false }),
            Some(r) => Err(format!(
                "This computer has another key saved for this receiver, as “{}”. Forget that one first (Settings, Receivers and keys, Manage…), then try again.",
                r.name
            )),
            None => {
                let rx = ReceiverInfo { dev_id: k.dev_id, psk: k.psk, name: name.to_string(), layout, ..Default::default() };
                store.add(&rx, board).map_err(|e| format!("Could not save the key: {e}"))?;
                let a = Adopted { dev_id: k.dev_id, name: rx.name.clone(), added: true };
                if let Err(e) = save_prefs(store, &rx) {
                    a.undo(store);
                    return Err(format!("Could not save the key: {e}"));
                }
                Ok(a)
            }
        }
    }

    /// Remove the key again, if this job added it.
    fn undo(&self, store: &dyn ReceiverSource) {
        if self.added
            && let Err(e) = store.forget(self.dev_id)
        {
            log::warn!("could not remove the key {:016x}: {e}", self.dev_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rx(id: u64, name: &str) -> ReceiverInfo {
        ReceiverInfo { dev_id: id, psk: [1; 32], name: name.into(), layout: Layout::EnGb, ..Default::default() }
    }
    fn running(id: Option<u64>, flavor: Flavor, v: (u8, u8, u8)) -> Detected {
        Detected::Running {
            serial: Some("S1".into()),
            info: Ok(FwInfo { dev_id: id, version: v, flavor: Some(flavor), board: "nicenano".into(), last_reset: ResetInfo::default() }),
        }
    }
    fn bundled(_: &str) -> Option<BundledInfo> {
        Some(BundledInfo { version: Some((0, 2, 0)), flavor: Some(Flavor::Release) })
    }

    #[test]
    fn update_recommendations() {
        let fw = |v: (u8, u8, u8), flavor: Option<Flavor>| FwInfo {
            dev_id: Some(5),
            version: v,
            flavor,
            board: "nicenano".into(),
            last_reset: ResetInfo::default(),
        };
        let app = |v: Option<(u8, u8, u8)>, flavor: Option<Flavor>| BundledInfo { version: v, flavor };
        let (dev, rel) = (Some(Flavor::Dev), Some(Flavor::Release));

        // A release app: another version, or getting rid of dev firmware.
        let release = app(Some((2, 1, 0)), rel);
        assert!(update_recommended(&fw((2, 0, 0), rel), &release));
        assert!(!update_recommended(&fw((2, 1, 0), rel), &release), "already there");
        assert!(update_recommended(&fw((2, 1, 0), dev), &release), "dev firmware on the receiver");
        assert!(update_recommended(&fw((2, 0, 0), None), &release), "old firmware that doesn't say");

        // An app carrying dev firmware never suggests it over release
        // firmware, whatever the versions...
        let source = app(Some((2, 1, 0)), dev);
        assert!(!update_recommended(&fw((2, 0, 0), rel), &source), "older release");
        assert!(!update_recommended(&fw((2, 1, 0), rel), &source), "same version");
        assert!(!update_recommended(&fw((2, 2, 0), rel), &source));
        assert!(!update_recommended(&fw((2, 0, 0), None), &source), "can't tell what runs: not over that either");
        // ... but still to a receiver that runs dev firmware already.
        assert!(update_recommended(&fw((2, 0, 0), dev), &source));
        assert!(!update_recommended(&fw((2, 1, 0), dev), &source), "already there");

        // Bundled version or flavor not known.
        assert!(!update_recommended(&fw((2, 0, 0), rel), &app(None, rel)));
        assert!(update_recommended(&fw((2, 0, 0), dev), &app(None, rel)));
        assert!(update_recommended(&fw((2, 0, 0), rel), &app(Some((2, 1, 0)), None)));
        assert!(!update_recommended(&fw((2, 1, 0), rel), &app(Some((2, 1, 0)), None)));
    }

    #[test]
    fn dev_firmware_in_the_app() {
        let p = KeyPlatform::Other;
        let rs = [rx(5, "Line 4")];
        let dev_app = |_: &str| Some(BundledInfo { version: Some((0, 3, 0)), flavor: Some(Flavor::Dev) });
        // A release receiver: warned, not nudged, still possible.
        let d = resolve(&[running(Some(5), Flavor::Release, (0, 2, 0))], &rs, None, &dev_app, p).unwrap();
        assert!(d.bundled_is_dev());
        assert!(!d.update_recommended);
        assert!(d.can_write());
        assert_eq!(d.bundled_text(), "0.3.0 (dev)");
        // A dev receiver: the newer dev build is suggested, with the warning.
        let d = resolve(&[running(Some(5), Flavor::Dev, (0, 2, 0))], &rs, None, &dev_app, p).unwrap();
        assert!(d.bundled_is_dev());
        assert!(d.update_recommended);
        // A new dongle is warned about too.
        let boot = Detected::Bootloader { kind: BootloaderKind::Uf2, location: "/media/NICENANO".into(), board: Some("nicenano".into()), model: None, key: BootKey::Unknown };
        assert!(resolve(&[boot], &rs, None, &dev_app, p).unwrap().bundled_is_dev());
        // A release app: no warning. No firmware for the board: none either.
        assert!(!resolve(&[running(Some(5), Flavor::Dev, (0, 2, 0))], &rs, None, &bundled, p).unwrap().bundled_is_dev());
        assert!(!resolve(&[running(Some(5), Flavor::Dev, (0, 2, 0))], &rs, None, &|_| None, p).unwrap().bundled_is_dev());
    }

    #[test]
    fn names() {
        assert_eq!(default_receiver_name([]), "HIDCast");
        assert_eq!(default_receiver_name(["bench-1"]), "HIDCast");
        assert_eq!(default_receiver_name(["HIDCast"]), "HIDCast 2");
        assert_eq!(default_receiver_name(["hidcast", "HIDCast 2", "HIDCast 4"]), "HIDCast 3");
    }

    #[test]
    fn paths() {
        assert_eq!(update_path(Some(Flavor::Dev), false), UpdatePath::Usb);
        assert_eq!(update_path(Some(Flavor::Dev), true), UpdatePath::Usb);
        assert_eq!(update_path(Some(Flavor::Release), true), UpdatePath::Ble);
        assert_eq!(update_path(Some(Flavor::Release), false), UpdatePath::Manual);
        assert_eq!(update_path(None, true), UpdatePath::UsbThenBle);
        assert_eq!(update_path(None, false), UpdatePath::Usb);
    }

    #[test]
    fn resolve_kinds() {
        let p = KeyPlatform::Mac;
        let rs = [rx(5, "HIDCast"), rx(6, "Line 4")];
        assert!(resolve(&[], &rs, None, &bundled, p).is_none());

        let d = resolve(&[running(Some(5), Flavor::Release, (0, 2, 0))], &rs, Some(5), &bundled, p).unwrap();
        assert_eq!(d.kind, LocalKind::Known);
        assert!(d.is_target);
        assert!(!d.update_recommended);
        assert_eq!(d.update_path, UpdatePath::Ble);
        assert_eq!(d.name.as_deref(), Some("HIDCast"));
        assert_eq!(d.layout, Some(Layout::EnGb));
        assert_eq!(d.default_name, "HIDCast 2");
        assert_eq!(d.summary, "HIDCast receiver is plugged into this Mac.");

        // Another receiver selected: not the target.
        let d = resolve(&[running(Some(5), Flavor::Dev, (0, 2, 0))], &rs, Some(6), &bundled, p).unwrap();
        assert!(!d.is_target);
        assert!(d.update_recommended, "flavor differs");

        let d = resolve(&[running(Some(9), Flavor::Release, (0, 1, 0))], &rs, Some(9), &bundled, p).unwrap();
        assert_eq!(d.kind, LocalKind::UnknownKey);
        assert!(!d.is_target, "an unknown key can't be the selected target");
        assert!(d.update_recommended);
        assert_eq!(d.update_path, UpdatePath::Manual);

        let d = resolve(&[running(None, Flavor::Dev, (0, 2, 0))], &rs, None, &bundled, p).unwrap();
        assert_eq!(d.kind, LocalKind::NoKey);

        let boot = Detected::Bootloader { kind: BootloaderKind::Uf2, location: "/Volumes/NICENANO".into(), board: Some("nicenano".into()), model: Some("nice!nano".into()), key: BootKey::Unknown };
        let d = resolve(std::slice::from_ref(&boot), &rs, None, &bundled, p).unwrap();
        assert_eq!(d.kind, LocalKind::New(BootloaderKind::Uf2));
        assert!(d.can_write());
        let d = resolve(std::slice::from_ref(&boot), &rs, None, &|_| None, p).unwrap();
        assert!(!d.can_write(), "no bundled firmware");

        // In update mode the key on the board can be read: whose it is
        // decides what is offered.
        let boot_with = |key| Detected::Bootloader { kind: BootloaderKind::Uf2, location: "/Volumes/X".into(), board: Some("nicenano".into()), model: None, key };
        let d = resolve(&[boot_with(BootKey::Blank)], &rs, None, &bundled, p).unwrap();
        assert_eq!((d.kind.clone(), d.dev_id()), (LocalKind::New(BootloaderKind::Uf2), None));
        let d = resolve(&[boot_with(BootKey::Id(5))], &rs, None, &bundled, p).unwrap();
        assert_eq!((d.kind.clone(), d.dev_id(), d.name.as_deref()), (LocalKind::BootKnown, Some(5), Some("HIDCast")));
        assert!(!d.is_running() && d.can_write());
        let d = resolve(&[boot_with(BootKey::Id(9))], &rs, None, &bundled, p).unwrap();
        assert_eq!((d.kind.clone(), d.dev_id(), d.name.as_deref()), (LocalKind::BootOther, Some(9), None));
        assert!(d.summary.contains("set up on another computer"), "{}", d.summary);

        let other = Detected::Bootloader { kind: BootloaderKind::Uf2, location: "/Volumes/X".into(), board: None, model: None, key: BootKey::Unknown };
        let d = resolve(std::slice::from_ref(&other), &rs, None, &bundled, p).unwrap();
        assert_eq!(d.kind, LocalKind::UnsupportedBoard);

        // The target wins over the others.
        let d = resolve(&[boot, running(Some(6), Flavor::Release, (0, 2, 0)), other], &rs, Some(6), &bundled, p).unwrap();
        assert!(d.is_target);
        assert_eq!(d.others, 2);
    }

    #[test]
    fn key_only_when_firmware_is_current() {
        let fw = |v, f| FwInfo { dev_id: Some(5), version: v, flavor: f, board: "nicenano".into(), last_reset: ResetInfo::default() };
        let b = BundledInfo { version: Some((0, 2, 0)), flavor: Some(Flavor::Release) };
        let uf2 = BootloaderKind::Uf2;
        assert!(key_only(Some(&fw((0, 2, 0), Some(Flavor::Release))), Some(&b), uf2));
        assert!(!key_only(Some(&fw((0, 1, 0), Some(Flavor::Release))), Some(&b), uf2), "outdated");
        assert!(!key_only(Some(&fw((0, 2, 0), Some(Flavor::Dev))), Some(&b), uf2), "other flavor");
        assert!(!key_only(Some(&fw((0, 2, 0), None)), Some(&b), uf2), "flavor unknown");
        assert!(!key_only(Some(&fw((0, 2, 0), Some(Flavor::Release))), Some(&b), BootloaderKind::NordicDfu), "DFU needs the app");
        assert!(!key_only(None, Some(&b), uf2), "already in the bootloader: firmware unknown");
        assert!(!key_only(Some(&fw((0, 2, 0), Some(Flavor::Release))), None, uf2));
        let nb = BundledInfo { version: None, flavor: Some(Flavor::Release) };
        assert!(!key_only(Some(&fw((0, 2, 0), Some(Flavor::Release))), Some(&nb), uf2), "bundled version unknown");
    }

    #[test]
    fn reset_problems() {
        let mut d = running(Some(5), Flavor::Release, (0, 2, 0));
        if let Detected::Running { info: Ok(i), .. } = &mut d {
            i.last_reset = ResetInfo { resetreas: ResetInfo::DOG, panic: false };
        }
        let v = resolve(&[d], &[rx(5, "a")], None, &bundled, KeyPlatform::Other).unwrap();
        assert!(v.reset_problem);
        assert!(v.reset_text().unwrap().starts_with("Watchdog"));
    }

    // ------------------------------------------------ which one is which ---

    /// A running receiver with this serial, reporting this ID.
    fn run(serial: Option<&str>, id: Option<u64>) -> Detected {
        Detected::Running {
            serial: serial.map(str::to_owned),
            info: Ok(FwInfo { dev_id: id, version: (0, 2, 0), flavor: Some(Flavor::Release), board: "nicenano".into(), last_reset: ResetInfo::default() }),
        }
    }
    fn unreadable(serial: &str) -> Detected {
        Detected::Running { serial: Some(serial.into()), info: Err("stalled".into()) }
    }
    fn uf2(location: &str, board: Option<&str>) -> Detected {
        Detected::Bootloader { kind: BootloaderKind::Uf2, location: location.into(), board: board.map(str::to_owned), model: None, key: BootKey::Unknown }
    }
    fn dfu(location: &str) -> Detected {
        Detected::Bootloader { kind: BootloaderKind::NordicDfu, location: location.into(), board: Some("pca10059".into()), model: None, key: BootKey::Unknown }
    }

    #[test]
    fn conflicts() {
        let nn = Some("nicenano");
        let me = run(Some("S"), Some(5));
        let other_boot = |location: &str| Some(Conflict::OtherBootloader { location: location.into() });

        // Alone, or next to things that can be told apart from it.
        assert_eq!(conflict(std::slice::from_ref(&me), &me, nn), None);
        assert_eq!(conflict(&[run(Some("B"), Some(6)), me.clone()], &me, nn), None, "another serial");
        assert_eq!(conflict(&[run(None, Some(6)), me.clone()], &me, nn), None, "the other has no serial, this one does");
        assert_eq!(conflict(&[dfu("COM7"), me.clone()], &me, nn), None, "a bootloader of another board");

        // A bootloader this receiver's could be taken for.
        assert_eq!(conflict(&[me.clone(), uf2("/a", nn)], &me, nn), other_boot("/a"), "same board");
        assert_eq!(conflict(&[me.clone(), uf2("/a", None)], &me, nn), other_boot("/a"), "unidentified");
        assert_eq!(conflict(&[me.clone(), dfu("COM7")], &me, None), other_boot("COM7"), "own board unknown: any bootloader");

        // Two running receivers that can't be told apart.
        assert_eq!(conflict(&[run(Some("S"), Some(6)), me.clone()], &me, nn), Some(Conflict::SameSerial));
        let anon = run(None, Some(5));
        assert_eq!(conflict(&[run(None, Some(6)), anon.clone()], &anon, nn), Some(Conflict::SameSerial), "neither has a serial");
        assert_eq!(conflict(&[run(Some("B"), Some(6)), anon.clone()], &anon, nn), None);

        // Starting from a bootloader: the write goes to where it is.
        let boot = uf2("/a", nn);
        assert_eq!(conflict(std::slice::from_ref(&boot), &boot, nn), None);
        assert_eq!(conflict(&[run(Some("B"), Some(6)), boot.clone()], &boot, nn), None, "running receivers are no obstacle");
        assert_eq!(conflict(&[boot.clone(), uf2("/b", nn)], &boot, nn), other_boot("/b"));
        assert_eq!(conflict(&[uf2("/b", None), boot.clone()], &boot, nn), other_boot("/b"));
        assert_eq!(conflict(&[dfu("COM7"), boot.clone()], &boot, nn), None);

        // The panel model carries it, and turns writing off.
        let d = resolve(&[me.clone(), uf2("/a", nn)], &[rx(5, "a")], None, &bundled, KeyPlatform::Other).unwrap();
        assert_eq!(d.conflict, other_boot("/a"));
        assert!(!d.can_write());
        let d = resolve(&[me.clone(), run(Some("B"), Some(6))], &[rx(5, "a")], Some(5), &bundled, KeyPlatform::Other).unwrap();
        assert_eq!((d.conflict.clone(), d.others), (None, 1));
        assert!(d.can_write());
    }

    #[test]
    fn the_receivers_bootloader_is_the_one_that_appears() {
        let nn = Some("nicenano");
        let me = run(Some("S"), Some(5));
        let other = |location: &str| Err(NoBootloader::Other { location: location.into() });
        let alone = std::slice::from_ref(&me);
        assert_eq!(new_bootloader(&[], &me, nn, alone), Err(NoBootloader::NotYet));
        assert_eq!(new_bootloader(&[uf2("/a", nn)], &me, nn, alone), Ok(uf2("/a", nn)));
        // While the receiver still runs, a bootloader is someone else's.
        assert_eq!(new_bootloader(&[me.clone(), uf2("/a", nn)], &me, nn, alone), Err(NoBootloader::NotYet));

        // One that was there before the request is never it.
        let before = [me.clone(), uf2("/a", nn)];
        assert_eq!(new_bootloader(&[uf2("/a", nn)], &me, nn, &before), Err(NoBootloader::NotYet));
        assert_eq!(new_bootloader(&[uf2("/a", nn), uf2("/b", nn)], &me, nn, &before), Ok(uf2("/b", nn)));
        // Also when it only now says what it is.
        assert_eq!(new_bootloader(&[uf2("/a", nn)], &me, nn, &[me.clone(), uf2("/a", None)]), Err(NoBootloader::NotYet));

        // It must say it is this board.
        assert_eq!(new_bootloader(&[uf2("/a", None)], &me, nn, alone), other("/a"), "unidentified drive");
        assert_eq!(new_bootloader(&[dfu("COM7")], &me, nn, alone), other("COM7"), "another board");
        assert_eq!(new_bootloader(&[uf2("/a", None), uf2("/b", nn)], &me, nn, alone), Ok(uf2("/b", nn)));
        assert_eq!(new_bootloader(&[uf2("/a", nn), uf2("/b", nn)], &me, nn, alone), Err(NoBootloader::Several));

        // Board unknown: any board that identifies itself.
        assert_eq!(new_bootloader(&[dfu("COM7")], &me, None, alone), Ok(dfu("COM7")));
        assert_eq!(new_bootloader(&[uf2("/a", None)], &me, None, alone), other("/a"));

        // Another receiver keeps running next to it: fine. It went away
        // too: the bootloader may be either one's.
        let bystander = run(Some("B"), Some(6));
        let before = [bystander.clone(), me.clone()];
        assert_eq!(new_bootloader(&[bystander.clone(), uf2("/a", nn)], &me, nn, &before), Ok(uf2("/a", nn)));
        assert_eq!(new_bootloader(&[uf2("/a", nn)], &me, nn, &before), Err(NoBootloader::Unsure));
        // The bystander was reset by hand and the receiver never restarted.
        assert_eq!(new_bootloader(&[me.clone(), uf2("/a", nn)], &me, nn, &before), Err(NoBootloader::NotYet));

        let mut polls = 0;
        let poll = || {
            polls += 1;
            if polls < 3 { vec![me.clone(), uf2("/a", nn)] } else { vec![uf2("/b", nn), uf2("/a", nn)] }
        };
        let ms = Duration::from_millis;
        let before = [me.clone(), uf2("/a", nn)];
        assert_eq!(wait_new_bootloader(poll, &me, nn, &before, ms(2000), ms(1)), Ok(uf2("/b", nn)));
        assert_eq!(wait_new_bootloader(|| vec![uf2("/a", nn)], &me, nn, &before, ms(20), ms(1)), Err(NoBootloader::NotYet));
    }

    #[test]
    fn finds_the_written_receiver_among_others() {
        let found = |r: &Detected, certain: bool| match r {
            Detected::Running { serial, info: Ok(i) } => Look::Found(Restarted { serial: serial.clone(), info: i.clone(), certain }),
            _ => unreachable!(),
        };
        let bystander = run(Some("B"), Some(6));

        // Started running (serial S), next to a bystander that is listed
        // first and is the only one there right after the write.
        let me = run(Some("S"), Some(5));
        let e = Expect::new(&[bystander.clone(), me.clone()], &me, Some(7));
        assert_eq!(e, Expect { serial: Some("S".into()), dev_id: Some(7), bystanders: vec![Some("B".into())] });
        assert_eq!(look(std::slice::from_ref(&bystander), &e), Look::NotYet, "the bystander is never it");
        let back = run(Some("S"), Some(7));
        assert_eq!(look(&[bystander.clone(), back.clone()], &e), found(&back, true));
        // It is back with its old key: still it, for certain.
        assert_eq!(look(&[bystander.clone(), me.clone()], &e), found(&me, true));
        assert_eq!(look(&[bystander.clone(), unreadable("S")], &e), Look::Unreadable("stalled".into()));
        // A stranger plugged in meanwhile is not it either.
        assert_eq!(look(&[bystander.clone(), run(Some("X"), Some(8))], &e), Look::NotYet);
        // Its serial is unreadable this time, but nothing else has that ID.
        let anon = run(None, Some(7));
        assert_eq!(look(&[bystander.clone(), anon.clone()], &e), found(&anon, true));
        // A bystander is not it even if it reports the same ID (a copied key).
        let kept = Expect { dev_id: Some(6), ..e.clone() };
        assert_eq!(look(std::slice::from_ref(&bystander), &kept), Look::NotYet);
        assert_eq!(look(&[run(Some("X"), Some(7)), run(Some("Y"), Some(7))], &e), Look::Several);

        // Started in its bootloader: no serial to go by.
        let boot = uf2("/a", Some("nicenano"));
        let e = Expect::new(&[bystander.clone(), boot.clone()], &boot, Some(7));
        assert_eq!(e, Expect { serial: None, dev_id: Some(7), bystanders: vec![Some("B".into())] });
        assert_eq!(look(std::slice::from_ref(&bystander), &e), Look::NotYet);
        let back = run(Some("N"), Some(7));
        assert_eq!(look(&[bystander.clone(), back.clone()], &e), found(&back, true), "it reports the key just written");
        // The only newcomer, with another key: probably it, not certainly.
        let odd = run(Some("N"), None);
        assert_eq!(look(&[bystander.clone(), odd.clone()], &e), found(&odd, false));
        assert_eq!(look(&[bystander.clone(), unreadable("N")], &e), Look::Unreadable("stalled".into()));
        assert_eq!(look(&[run(Some("N"), None), run(Some("M"), None)], &e), Look::Several);
        // Two newcomers, one with the new key: that one.
        assert_eq!(look(&[run(Some("M"), None), back.clone()], &e), found(&back, true));

        // A firmware-only update from the bootloader: nothing known but who
        // was there before.
        let e = Expect::new(&[bystander.clone(), run(None, Some(9)), boot.clone()], &boot, None);
        assert_eq!(look(&[bystander.clone(), run(None, Some(9))], &e), Look::NotYet);
        assert_eq!(look(&[bystander.clone(), run(None, Some(9)), odd.clone()], &e), found(&odd, false));
        // A receiver without a serial can't be told from the bystander without one.
        assert_eq!(look(&[bystander.clone(), run(None, Some(9)), run(None, Some(3))], &e), Look::NotYet);
    }

    #[test]
    fn waits_for_the_written_receiver() {
        let ms = Duration::from_millis;
        let bystander = run(Some("B"), Some(6));
        let e = Expect { serial: Some("S".into()), dev_id: Some(7), bystanders: vec![Some("B".into())] };
        let mut polls = 0;
        let poll = || {
            polls += 1;
            match polls {
                1 | 2 => vec![bystander.clone()],
                3 => vec![bystander.clone(), unreadable("S")],
                _ => vec![bystander.clone(), run(Some("S"), Some(7))],
            }
        };
        let r = wait_restarted(poll, &e, ms(2000), ms(1)).unwrap();
        assert_eq!((r.serial.as_deref(), r.info.dev_id, r.certain), (Some("S"), Some(7), true));

        assert_eq!(wait_restarted(|| vec![bystander.clone()], &e, ms(20), ms(1)), Err(RestartError::NotSeen));
        assert_eq!(wait_restarted(|| vec![unreadable("S")], &e, ms(20), ms(1)), Err(RestartError::Unreadable("stalled".into())));
        let anon = Expect { serial: None, dev_id: None, bystanders: vec![] };
        assert_eq!(wait_restarted(|| vec![run(Some("M"), None), run(Some("N"), None)], &anon, ms(20), ms(1)), Err(RestartError::Several));

        // Showing up just before the deadline still leaves time to answer.
        let t0 = Instant::now();
        let poll = || match t0.elapsed() {
            t if t < ms(200) => vec![],
            t if t < ms(350) => vec![unreadable("S")],
            _ => vec![run(Some("S"), Some(7))],
        };
        assert!(wait_restarted(poll, &e, ms(300), ms(1)).is_ok());
    }

    #[test]
    fn verdicts() {
        let back = |id: Option<u64>, certain: bool| match run(Some("S"), id) {
            Detected::Running { serial, info: Ok(info) } => Ok(Restarted { serial, info, certain }),
            _ => unreachable!(),
        };
        let unknown = |v: Verdict, part: &str| match v {
            Verdict::Unknown(why) => assert!(why.contains(part), "{why}"),
            v => panic!("{v:?}"),
        };
        // A key was written.
        assert!(matches!(verdict(Some(7), back(Some(7), true)), Verdict::Verified(i) if i.dev_id == Some(7)));
        assert_eq!(verdict(Some(7), back(Some(5), true)), Verdict::NotApplied);
        assert_eq!(verdict(Some(7), back(None, true)), Verdict::NotApplied);
        unknown(verdict(Some(7), back(Some(5), false)), "doesn't have the key that was written");
        unknown(verdict(Some(7), Err(RestartError::NotSeen)), "didn't come back in time");
        unknown(verdict(Some(7), Err(RestartError::Unreadable("stalled".into()))), "can't be read (stalled)");
        unknown(verdict(Some(7), Err(RestartError::Several)), "more than one receiver started");
        // Firmware only: whatever key it has stays.
        assert!(matches!(verdict(None, back(Some(5), true)), Verdict::Verified(_)));
        assert!(matches!(verdict(None, back(None, false)), Verdict::Verified(_)));
        unknown(verdict(None, Err(RestartError::NotSeen)), "didn't come back in time");
    }

    #[test]
    fn parked_names() {
        let taken = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(parked_name("bench-1", &taken(&["bench-1"])), "bench-1 (previous key)");
        assert_eq!(parked_name("bench-1", &taken(&["bench-1", "bench-1 (previous key)"])), "bench-1 (previous key 2)");
        assert_eq!(
            parked_name("bench-1", &taken(&["bench-1 (previous key)", "bench-1 (previous key 2)"])),
            "bench-1 (previous key 3)"
        );
    }
}
