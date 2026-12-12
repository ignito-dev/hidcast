//! Receivers plugged into this computer, on the desktop: finding bootloaders,
//! writing firmware, and [`DesktopUsb`], the controller's
//! [`LocalUsb`](crate::controller::local::LocalUsb). Shared by the CLI
//! (`flash`, `bootloader`, `info`) and the window.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use hidcast_flash::detect::{self, DfuPort, Uf2Drive};
use hidcast_flash::flash::{NordicDfuFlasher, Uf2Flasher};
use hidcast_flash::mgmt::Receiver;
use hidcast_flash::{FlashImage, Flasher, Mode, Progress};
use hidcast_proto::board::{self, BoardProfile};
use hidcast_proto::keypage::KeyPage;
use hidcast_proto::usb::DeviceInfo;

use crate::controller::local::{
    self, BootKey, BootloaderKind, BundledInfo, Detected, Expect, FwInfo, LocalUsb, NoBootloader, RestartError, Restarted, UsbBootloaderError, WriteError,
    WriteMode,
};
use crate::firmware;

/// How often the waits here look again.
const POLL: Duration = Duration::from_millis(250);

/// A board in its bootloader.
pub enum Target {
    Uf2(Uf2Drive),
    Dfu(DfuPort),
}

impl Target {
    pub fn profile(&self) -> Option<&'static BoardProfile> {
        match self {
            Target::Uf2(d) => d.profile,
            Target::Dfu(p) => Some(p.profile),
        }
    }

    /// The flasher for this bootloader. `family`: UF2 familyID override.
    pub fn flasher(self, profile: &'static BoardProfile, family: Option<u32>) -> Result<Box<dyn Flasher>> {
        Ok(match self {
            Target::Uf2(drive) => {
                let mut f = Uf2Flasher::new(drive, profile)?;
                f.family = family;
                Box::new(f)
            }
            Target::Dfu(port) => Box::new(NordicDfuFlasher::new(port.port_name, profile)?),
        })
    }

    /// For the window. A board HIDCast knows but doesn't support
    /// ([`board::SUPPORTED`]) is reported without a board name, like any
    /// other board it has no firmware for: the window says it isn't
    /// supported and offers nothing to write.
    pub fn detected(&self) -> Detected {
        let supported = |p: &BoardProfile| board::is_supported(p.name).then(|| p.name.to_string());
        match self {
            Target::Uf2(d) => Detected::Bootloader {
                kind: BootloaderKind::Uf2,
                location: d.root.display().to_string(),
                board: d.profile.and_then(supported),
                model: d.info.model.clone(),
                // Read by whoever needs it ([`boot_key`]): it costs a look
                // at the drive.
                key: BootKey::Unknown,
            },
            Target::Dfu(p) => Detected::Bootloader {
                kind: BootloaderKind::NordicDfu,
                location: p.port_name.clone(),
                board: supported(p.profile),
                // This bootloader gives no model name (a PCA10059 and its
                // clones look alike). The window starts a sentence with it.
                model: Some("An nRF52840 dongle".into()),
                key: BootKey::Unknown,
            },
        }
    }
}

/// What the board behind a UF2 drive has on its key page. Only the key's ID
/// leaves this function.
pub fn boot_key(drive: &Uf2Drive) -> BootKey {
    let Some(profile) = drive.profile else { return BootKey::Unknown };
    match hidcast_flash::flash::read_key_page(&drive.root, profile) {
        Ok(Some(k)) => BootKey::Id(k.dev_id),
        Ok(None) => BootKey::Blank,
        Err(e) => {
            log::debug!("key page of the board at {}: {e}", drive.root.display());
            BootKey::Unknown
        }
    }
}

/// Every board in bootloader mode.
pub fn bootloaders() -> Vec<Target> {
    let mut targets: Vec<Target> = detect::find_uf2_drives().into_iter().map(Target::Uf2).collect();
    targets.extend(detect::find_dfu_ports().into_iter().map(Target::Dfu));
    targets
}

/// The one board in bootloader mode (matching `want`), if any: what
/// `hidcast flash` writes when it is not pointed at a running receiver.
/// A UF2 drive that doesn't identify itself counts when the user named the
/// board. After a receiver was asked to restart, use [`wait_for_bootloader`]
/// instead, which takes only its own bootloader.
pub fn pick_target(want: Option<&'static BoardProfile>) -> Result<Option<Target>> {
    let mut targets = bootloaders();
    if let Some(w) = want {
        targets.retain(|t| t.profile().is_none_or(|p| p.name == w.name));
    }
    match targets.len() {
        0 => Ok(None),
        1 => Ok(targets.pop()),
        n => bail!("{n} boards in bootloader mode are connected; unplug all but one"),
    }
}

/// Wait for the bootloader of `start`, a running receiver that was just
/// asked to restart. `before`: what [`attached`] returned before it was
/// asked (see [`local::new_bootloader`] for how its bootloader is told from
/// any other).
pub fn wait_for_bootloader(start: &Detected, board: Option<&str>, before: &[Detected], timeout: Duration) -> Result<Target, NoBootloader> {
    let mut targets = Vec::new();
    let poll = || {
        targets = bootloaders();
        let mut v = running_unread();
        v.extend(targets.iter().map(Target::detected));
        v
    };
    let d = local::wait_new_bootloader(poll, start, board, before, timeout, POLL)?;
    targets.into_iter().find(|t| local::same_device(&t.detected(), &d)).ok_or(NoBootloader::NotYet)
}

/// The running receivers by serial only: their `info` is not read.
fn running_unread() -> Vec<Detected> {
    running_serials().into_iter().map(|serial| Detected::Running { serial, info: Err("not read".into()) }).collect()
}

/// Everything plugged in, to tell one device from the others
/// ([`local::conflict`], [`wait_for_bootloader`]). Running receivers are
/// listed by serial only.
pub fn attached() -> Vec<Detected> {
    let mut v = running_unread();
    v.extend(bootloaders().iter().map(Target::detected));
    v
}

/// The USB serial of every running receiver.
pub fn running_serials() -> Vec<Option<String>> {
    detect::find_hidcast_devices().iter().map(|d| d.serial_number().map(str::to_owned)).collect()
}

/// The running receivers, each read now (never from a cache: this is for
/// after a write). Those with a serial in `skip` are left alone.
fn running_fresh(skip: &[Option<String>]) -> Vec<Detected> {
    detect::find_hidcast_devices()
        .iter()
        .map(|d| {
            let serial = d.serial_number().map(str::to_owned);
            let info = if serial.is_some() && skip.contains(&serial) {
                Err("not read".into())
            } else {
                Receiver::open_device(d).and_then(|r| r.get_info()).map(|i| fw_info(&i)).map_err(|e| e.to_string())
            };
            Detected::Running { serial, info }
        })
        .collect()
}

/// Wait for the receiver that was written to run again, and read it (see
/// [`local::look`] for how it is told from other receivers).
pub fn wait_running(expect: &Expect, timeout: Duration) -> Result<Restarted, RestartError> {
    local::wait_restarted(|| running_fresh(&expect.bystanders), expect, timeout, POLL)
}

/// The live bootloader for a [`Detected::Bootloader`]. It must still be a
/// `board`: a drive can be swapped for another at the same mount point
/// between a poll and the write.
fn live_target(d: &Detected, board: &str) -> Result<Target, String> {
    let t = match d {
        Detected::Bootloader { kind: BootloaderKind::Uf2, location, .. } => detect::probe_uf2_drive(Path::new(location))
            .map(Target::Uf2)
            .ok_or_else(|| format!("the update drive {location} is gone"))?,
        Detected::Bootloader { kind: BootloaderKind::NordicDfu, location, .. } => detect::find_dfu_ports()
            .into_iter()
            .find(|p| &p.port_name == location)
            .map(Target::Dfu)
            .ok_or_else(|| format!("the update port {location} is gone"))?,
        Detected::Running { .. } => return Err("the receiver is not in update mode".into()),
    };
    if t.profile().is_none_or(|p| p.name != board) {
        return Err(format!("the board in update mode is not the {board} it was a moment ago"));
    }
    Ok(t)
}

pub fn fw_info(i: &DeviceInfo) -> FwInfo {
    FwInfo { dev_id: i.dev_id, version: i.fw_version, flavor: i.flavor, board: i.board.to_string(), last_reset: i.last_reset }
}

/// The desktop's USB for the controller. `GET_INFO` results are cached per
/// attached device, so a poll is one USB enumeration plus a look at the
/// mounted drives and serial ports. A write empties the cache: Windows can
/// give a rewritten receiver the same device id when it comes back on the
/// same port, and polls pause during a job, so the old entry would survive.
#[derive(Default)]
pub struct DesktopUsb {
    info_cache: Mutex<HashMap<String, FwInfo>>,
    /// What each UF2 drive's board has on its key page, read once when the
    /// drive shows up (a failed read is tried again at the next poll).
    boot_keys: Mutex<HashMap<PathBuf, BootKey>>,
}

fn cache_key(d: &detect::HidcastUsb) -> String {
    format!("{:?}", d.info.id())
}

impl DesktopUsb {
    fn cache(&self) -> std::sync::MutexGuard<'_, HashMap<String, FwInfo>> {
        self.info_cache.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn running(&self) -> Vec<Detected> {
        let devs = detect::find_hidcast_devices();
        let mut cache = self.cache();
        let keys: Vec<String> = devs.iter().map(cache_key).collect();
        cache.retain(|k, _| keys.contains(k));
        devs.iter()
            .zip(keys)
            .map(|(d, key)| {
                let info = match cache.get(&key) {
                    Some(i) => Ok(i.clone()),
                    None => match Receiver::open_device(d).and_then(|r| r.get_info()) {
                        Ok(i) => {
                            let i = fw_info(&i);
                            cache.insert(key, i.clone());
                            Ok(i)
                        }
                        Err(e) => Err(e.to_string()),
                    },
                };
                Detected::Running { serial: d.serial_number().map(str::to_owned), info }
            })
            .collect()
    }

    fn profile(board: &str) -> Result<&'static BoardProfile, String> {
        board::by_name(board).ok_or_else(|| format!("unknown board {board:?}"))
    }

    /// What a receiver reported before a write says nothing about it after.
    /// The same goes for the key of a board in update mode.
    fn forget_infos(&self) {
        self.cache().clear();
        self.boot_keys().clear();
    }

    fn boot_keys(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, BootKey>> {
        self.boot_keys.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The UF2 drives, each with what its board has on its key page.
    fn uf2_drives(&self) -> Vec<Detected> {
        let drives = detect::find_uf2_drives();
        let mut keys = self.boot_keys();
        keys.retain(|root, _| drives.iter().any(|d| d.root == *root));
        drives
            .into_iter()
            .map(|d| {
                let mut found = Target::Uf2(d.clone()).detected();
                // Only for a board HIDCast would write.
                if let Detected::Bootloader { board: Some(_), key, .. } = &mut found {
                    *key = match keys.get(&d.root) {
                        Some(k) => *k,
                        None => {
                            let k = boot_key(&d);
                            if k != BootKey::Unknown {
                                keys.insert(d.root.clone(), k);
                            }
                            k
                        }
                    };
                }
                found
            })
            .collect()
    }
}

impl LocalUsb for DesktopUsb {
    fn detect(&self) -> Vec<Detected> {
        let mut v = self.running();
        v.extend(self.uf2_drives());
        v.extend(detect::find_dfu_ports().into_iter().map(|p| Target::Dfu(p).detected()));
        v
    }

    fn bundled(&self, board: &str) -> Option<BundledInfo> {
        let b = firmware::bundled(board::by_name(board)?)?;
        Some(BundledInfo { version: b.version, flavor: b.flavor })
    }

    fn identify(&self, serial: Option<&str>) -> Result<(), String> {
        Receiver::open(serial).and_then(|r| r.identify()).map_err(|e| e.to_string())
    }

    fn link_state(&self, serial: Option<&str>) -> Option<hidcast_proto::usb::LinkState> {
        Receiver::open(serial).and_then(|r| r.get_link()).inspect_err(|e| log::debug!("GET_LINK: {e}")).ok()
    }

    fn enter_bootloader_usb(&self, serial: Option<&str>) -> Result<(), UsbBootloaderError> {
        let r = Receiver::open(serial).map_err(|e| UsbBootloaderError::Failed(e.to_string()))?;
        match r.enter_bootloader() {
            Ok(()) => Ok(()),
            Err(hidcast_flash::Error::Refused(_)) => Err(UsbBootloaderError::Refused),
            Err(e) => Err(UsbBootloaderError::Failed(e.to_string())),
        }
    }

    fn wait_bootloader(&self, start: &Detected, board: &str, before: &[Detected], timeout: Duration) -> Result<Detected, NoBootloader> {
        wait_for_bootloader(start, Some(board), before, timeout).map(|t| t.detected())
    }

    fn write(&self, target: &Detected, board: &str, mode: &WriteMode, progress: &mut dyn FnMut(f32)) -> Result<(), WriteError> {
        let unsent = WriteError::NotStarted;
        let profile = Self::profile(board).map_err(unsent)?;
        let fw: FlashImage =
            firmware::bundled(profile).ok_or_else(|| unsent(format!("no bundled firmware for {board}")))?.image;
        let mode = match mode {
            WriteMode::Update => Mode::Update,
            WriteMode::Provision(k) => Mode::Provision(k.clone()),
            WriteMode::KeyOnly(k) => Mode::KeyOnly(k.clone()),
        };
        let mut flasher = live_target(target, board).map_err(unsent)?.flasher(profile, None).map_err(|e| unsent(format!("{e:#}")))?;
        self.forget_infos();
        // A flasher reports progress only once data goes to the board.
        let mut sent = false;
        let mut on = |p: Progress| {
            sent = true;
            match p {
                Progress::Writing { done, total } => progress(done as f32 / total.max(1) as f32),
                Progress::BootloaderReset | Progress::WaitingForDriveToVanish => progress(1.),
                _ => {}
            }
        };
        match flasher.flash(&fw, &mode, &mut on) {
            // Confirmed or not: the job goes by what the receiver reports
            // once it is back.
            Ok(_) => Ok(()),
            Err(e) if sent => Err(WriteError::Interrupted(e.to_string())),
            Err(e) => Err(unsent(e.to_string())),
        }
    }

    fn read_key(&self, target: &Detected, board: &str) -> Result<Option<KeyPage>, String> {
        let profile = Self::profile(board)?;
        match live_target(target, board)? {
            Target::Uf2(drive) => hidcast_flash::flash::read_key_page(&drive.root, profile).map_err(|e| e.to_string()),
            Target::Dfu(_) => Err("this board's update mode doesn't show its key".into()),
        }
    }

    fn wait_running(&self, expect: &Expect, timeout: Duration) -> Result<Restarted, RestartError> {
        self.forget_infos();
        wait_running(expect, timeout)
    }
}

/// Not found as a running receiver or a bootloader.
pub fn no_board_error(e: impl std::fmt::Display) -> anyhow::Error {
    anyhow!(
        "no board in bootloader mode found ({e}).\n\
         Plug the receiver into this computer, or press its button twice quickly (a board without a \
         button: short RST to GND twice), then retry."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A board HIDCast knows but doesn't support reaches the window without
    /// a board name, so it gets "not supported" and nothing to write.
    #[test]
    fn only_supported_boards_are_named_to_the_window() {
        let drive = |board_id: &str| {
            let info = detect::Uf2Info::parse(&format!("UF2 Bootloader 0.7.1\nModel: Some board\nBoard-ID: {board_id}\n"));
            let profile = info.profile();
            Target::Uf2(detect::Uf2Drive { root: "/x".into(), info, profile })
        };
        let board = |t: Target| match t.detected() {
            Detected::Bootloader { board, .. } => board,
            other => panic!("not a bootloader: {other:?}"),
        };
        assert_eq!(board(drive("nRF52840-MDK-USB-DONGLE")).as_deref(), Some("mdkdongle"));
        // Known to the flasher, but not supported.
        assert!(drive("nRF52840-nicenano").profile().is_some());
        assert_eq!(board(drive("nRF52840-nicenano")), None);
        assert_eq!(board(drive("something-else")), None);
        // A Nordic DFU port is its profile's board.
        let port = DfuPort { port_name: "/dev/cu.usbmodem1".into(), serial_number: None, profile: &board::PCA10059 };
        match Target::Dfu(port).detected() {
            Detected::Bootloader { kind: BootloaderKind::NordicDfu, board, model, .. } => {
                assert_eq!(board.as_deref(), Some("pca10059"));
                assert_eq!(model.as_deref(), Some("An nRF52840 dongle"));
            }
            other => panic!("not a DFU bootloader: {other:?}"),
        }
    }

    /// The drive a write goes to is looked at again right before the write:
    /// it must still be there, and still be the board the job is for.
    #[test]
    fn target_must_still_be_the_same_board() {
        let dir = std::env::temp_dir().join(format!("hidcast-dongle-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let info = dir.join("INFO_UF2.TXT");
        let d = Detected::Bootloader {
            kind: BootloaderKind::Uf2,
            location: dir.display().to_string(),
            board: Some("nicenano".into()),
            model: None,
            key: BootKey::Unknown,
        };
        let err = |r: Result<Target, String>| r.err().expect("refused");

        std::fs::write(&info, "UF2 Bootloader 0.6.0\nBoard-ID: nRF52840-nicenano\n").unwrap();
        let Ok(t) = live_target(&d, "nicenano") else { panic!("the nicenano drive was refused") };
        assert!(local::same_device(&t.detected(), &d));

        // Another board's drive, or an unidentified one, at the same place.
        assert_eq!(err(live_target(&d, "mdkdongle")), "the board in update mode is not the mdkdongle it was a moment ago");
        std::fs::write(&info, "UF2 Bootloader 0.6.0\nBoard-ID: something-else\n").unwrap();
        assert_eq!(err(live_target(&d, "nicenano")), "the board in update mode is not the nicenano it was a moment ago");

        std::fs::remove_dir_all(&dir).unwrap();
        assert!(err(live_target(&d, "nicenano")).contains("is gone"));
        let running = Detected::Running { serial: Some("S".into()), info: Err("not read".into()) };
        assert_eq!(err(live_target(&running, "nicenano")), "the receiver is not in update mode");
    }
}
