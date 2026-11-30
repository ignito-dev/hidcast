//! Receivers plugged into this computer, on the desktop: finding bootloaders,
//! writing firmware, and [`DesktopUsb`], the controller's
//! [`LocalUsb`](crate::controller::local::LocalUsb). Shared by the CLI
//! (`flash`, `bootloader`, `info`) and the window.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use hidcast_flash::detect::{self, DfuPort, Uf2Drive};
use hidcast_flash::flash::{NordicDfuFlasher, Uf2Flasher};
use hidcast_flash::mgmt::Receiver;
use hidcast_flash::{FlashImage, Flasher, Mode, Progress};
use hidcast_proto::board::{self, BoardProfile};
use hidcast_proto::usb::DeviceInfo;

use crate::controller::local::{BootloaderKind, BundledInfo, Detected, FwInfo, LocalUsb, UsbBootloaderError, WriteMode};
use crate::firmware;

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

    fn detected(&self) -> Detected {
        match self {
            Target::Uf2(d) => Detected::Bootloader {
                kind: BootloaderKind::Uf2,
                location: d.root.display().to_string(),
                board: d.profile.map(|p| p.name.to_string()),
                model: d.info.model.clone(),
            },
            Target::Dfu(p) => Detected::Bootloader {
                kind: BootloaderKind::NordicDfu,
                location: p.port_name.clone(),
                board: Some(p.profile.name.to_string()),
                model: Some(p.profile.name.to_string()),
            },
        }
    }
}

/// The one board in bootloader mode (matching `want`), if any.
pub fn pick_target(want: Option<&'static BoardProfile>) -> Result<Option<Target>> {
    let mut targets: Vec<Target> = detect::find_uf2_drives().into_iter().map(Target::Uf2).collect();
    targets.extend(detect::find_dfu_ports().into_iter().map(Target::Dfu));
    if let Some(w) = want {
        targets.retain(|t| t.profile().is_none_or(|p| p.name == w.name));
    }
    match targets.len() {
        0 => Ok(None),
        1 => Ok(targets.pop()),
        n => bail!("{n} boards in bootloader mode are connected; unplug all but one"),
    }
}

pub fn wait_for_bootloader(want: Option<&'static BoardProfile>, timeout: Duration) -> Result<Target> {
    let t0 = Instant::now();
    loop {
        if let Some(t) = pick_target(want)? {
            return Ok(t);
        }
        if t0.elapsed() > timeout {
            bail!(
                "receiver did not reappear in bootloader mode within {}s; double-tap RST to GND instead",
                timeout.as_secs()
            );
        }
        std::thread::sleep(Duration::from_millis(250));
    }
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

    /// The live bootloader for a [`Detected::Bootloader`].
    fn target(d: &Detected) -> Result<Target, String> {
        match d {
            Detected::Bootloader { kind: BootloaderKind::Uf2, location, .. } => detect::probe_uf2_drive(Path::new(location))
                .map(Target::Uf2)
                .ok_or_else(|| format!("the update drive {location} is gone")),
            Detected::Bootloader { kind: BootloaderKind::NordicDfu, location, .. } => detect::find_dfu_ports()
                .into_iter()
                .find(|p| &p.port_name == location)
                .map(Target::Dfu)
                .ok_or_else(|| format!("the update port {location} is gone")),
            Detected::Running { .. } => Err("the receiver is not in update mode".into()),
        }
    }
}

impl LocalUsb for DesktopUsb {
    fn detect(&self) -> Vec<Detected> {
        let mut v = self.running();
        v.extend(detect::find_uf2_drives().iter().map(|d| Target::Uf2(d.clone()).detected()));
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

    fn enter_bootloader_usb(&self, serial: Option<&str>) -> Result<(), UsbBootloaderError> {
        let r = Receiver::open(serial).map_err(|e| UsbBootloaderError::Failed(e.to_string()))?;
        match r.enter_bootloader() {
            Ok(()) => Ok(()),
            Err(hidcast_flash::Error::Refused(_)) => Err(UsbBootloaderError::Refused),
            Err(e) => Err(UsbBootloaderError::Failed(e.to_string())),
        }
    }

    fn wait_bootloader(&self, board: Option<&str>, timeout: Duration) -> Result<Detected, String> {
        let want = board.and_then(board::by_name);
        wait_for_bootloader(want, timeout).map(|t| t.detected()).map_err(|e| format!("{e:#}"))
    }

    fn write(&self, target: &Detected, board: &str, mode: &WriteMode, progress: &mut dyn FnMut(f32)) -> Result<(), String> {
        self.cache().clear();
        let profile = Self::profile(board)?;
        let fw: FlashImage =
            firmware::bundled(profile).ok_or_else(|| format!("no bundled firmware for {board}"))?.image;
        let mode = match mode {
            WriteMode::Update => Mode::Update,
            WriteMode::Provision(k) => Mode::Provision(k.clone()),
            WriteMode::KeyOnly(k) => Mode::KeyOnly(k.clone()),
        };
        let mut flasher = Self::target(target)?.flasher(profile, None).map_err(|e| format!("{e:#}"))?;
        let mut on = |p: Progress| match p {
            Progress::Writing { done, total } => progress(done as f32 / total.max(1) as f32),
            Progress::BootloaderReset | Progress::WaitingForDriveToVanish => progress(1.),
            _ => {}
        };
        flasher.flash(&fw, &mode, &mut on).map_err(|e| e.to_string())
    }

    fn wait_running(&self, timeout: Duration) -> Result<FwInfo, String> {
        let d = hidcast_flash::flash::wait_for_receiver(None, timeout, &mut |_| {}).map_err(|e| e.to_string())?;
        // It may take a moment before the vendor interface answers.
        let t0 = Instant::now();
        loop {
            match Receiver::open_device(&d).and_then(|r| r.get_info()) {
                Ok(i) => {
                    let i = fw_info(&i);
                    self.cache().insert(cache_key(&d), i.clone());
                    return Ok(i);
                }
                Err(e) if t0.elapsed() > Duration::from_secs(3) => return Err(format!("reading it: {e}")),
                Err(_) => std::thread::sleep(Duration::from_millis(200)),
            }
        }
    }
}

/// Not found as a running receiver or a bootloader.
pub fn no_board_error(e: impl std::fmt::Display) -> anyhow::Error {
    anyhow!(
        "no board in bootloader mode found ({e}).\n\
         Plug the receiver into this computer, or double-tap RST to GND (UF2 boards) / press the side \
         RESET button (PCA10059), then retry."
    )
}
