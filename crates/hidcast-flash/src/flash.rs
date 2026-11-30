//! Putting firmware on a board: the [`Flasher`] trait and its UF2 and Nordic
//! DFU implementations.
//!
//! Waiting for the written board to come back is left to the caller: with
//! more than one receiver on the same computer, only the caller knows which
//! one it wrote (see `hidcast-app`'s `controller::local`).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use hidcast_proto::board::{BoardProfile, Bootloader, UF2_FAMILY_NRF52840};
use hidcast_proto::keypage::KeyPage;

use crate::detect::Uf2Drive;
use crate::dfu::{DfuConnection, DfuProgress};
use crate::error::{Error, Result};
use crate::image::FlashImage;
use crate::uf2;

/// What to write.
#[derive(Clone, Debug)]
pub enum Mode {
    /// Firmware only; the key page on the board is left untouched.
    Update,
    /// Firmware plus a fresh key page.
    Provision(KeyPage),
    /// The key page alone, for a board that already runs current firmware.
    /// The UF2 bootloader writes only the blocks it receives, so the
    /// firmware stays as it is. Not possible over Nordic DFU, which replaces
    /// the whole application.
    KeyOnly(KeyPage),
}

impl Mode {
    /// The key page this mode writes, if any.
    pub fn key(&self) -> Option<&KeyPage> {
        match self {
            Mode::Update => None,
            Mode::Provision(k) | Mode::KeyOnly(k) => Some(k),
        }
    }
}

/// Progress events for UIs.
#[derive(Clone, Debug)]
pub enum Progress {
    /// Bytes handed to the OS / bootloader so far. Sent once with `done: 0`
    /// before the first byte goes out.
    Writing { done: usize, total: usize },
    /// The bootloader reset before we finished closing the file (normal).
    BootloaderReset,
    WaitingForDriveToVanish,
    Dfu(DfuProgress),
}

/// How a finished flash ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activation {
    /// The bootloader took the image: it acknowledged the last step (DFU),
    /// or restarted once it had the last block (UF2).
    Confirmed,
    /// Everything was sent and checked, but the bootloader's answer to the
    /// last step never came. It normally resets right then, so this is
    /// usually a success; it is known only once the application shows up.
    Unconfirmed,
}

pub trait Flasher {
    fn profile(&self) -> &'static BoardProfile;
    /// Write `firmware` (already validated against the profile) in `mode`.
    ///
    /// Every [`Progress`] event means data is going to the board. An error
    /// returned before the first one therefore left the board as it was;
    /// after it, the board may hold any part of the image, the key included.
    fn flash(&mut self, firmware: &FlashImage, mode: &Mode, progress: &mut dyn FnMut(Progress)) -> Result<Activation>;
}

/// Assemble the image for `mode`, validating the firmware first. For
/// [`Mode::KeyOnly`] that is the key page alone.
pub fn build_image(firmware: &FlashImage, profile: &'static BoardProfile, mode: &Mode) -> Result<FlashImage> {
    firmware.validate(profile)?;
    match mode {
        Mode::Update => Ok(firmware.clone()),
        Mode::Provision(k) => firmware.with_key_page(profile, k),
        Mode::KeyOnly(k) => FlashImage::from_bin(&k.encode_page(), profile.key_page),
    }
}

/// Default UF2 family for a profile (overridable per invocation).
pub fn default_family(profile: &BoardProfile) -> u32 {
    match profile.bootloader {
        Bootloader::AdafruitUf2 { family_id, .. } => family_id,
        Bootloader::NordicOpenDfu { .. } => UF2_FAMILY_NRF52840,
    }
}

/// Build UF2 bytes for `mode`. `family = None` uses the profile's family.
pub fn build_uf2(
    firmware: &FlashImage,
    profile: &'static BoardProfile,
    mode: &Mode,
    family: Option<u32>,
) -> Result<Vec<u8>> {
    let img = build_image(firmware, profile, mode)?;
    uf2::write(&img, family.unwrap_or_else(|| default_family(profile)))
}

/// File name written to the UF2 drive.
pub const UF2_FILE_NAME: &str = "HIDCAST.UF2";

/// Flashes by copying a `.uf2` onto the bootloader's mass-storage drive.
pub struct Uf2Flasher {
    pub drive: Uf2Drive,
    pub profile: &'static BoardProfile,
    pub family: Option<u32>,
    /// How long to wait for the drive to disappear after writing.
    pub vanish_timeout: Duration,
}

impl Uf2Flasher {
    pub fn new(drive: Uf2Drive, profile: &'static BoardProfile) -> Result<Self> {
        if !matches!(profile.bootloader, Bootloader::AdafruitUf2 { .. }) {
            return Err(Error::WrongBootloader(profile.name));
        }
        Ok(Self { drive, profile, family: None, vanish_timeout: Duration::from_secs(30) })
    }
}

fn drive_present(root: &Path) -> bool {
    root.join("INFO_UF2.TXT").exists()
}

/// Write `data` to `path` on a UF2 drive. An I/O error is tolerated if the
/// drive disappears right afterwards: the bootloader resets as soon as it has
/// received the last block, often before the OS finishes closing the file.
/// Returns `true` if such a reset was observed.
///
/// That holds only for an error at the very end. The bootloader cannot have
/// the last block before the OS was handed it, so a drive that goes away
/// earlier (or was gone before the file could be created) was unplugged, and
/// that is an error.
pub fn write_uf2_to_drive(root: &Path, data: &[u8], progress: &mut dyn FnMut(Progress)) -> Result<bool> {
    let path: PathBuf = root.join(UF2_FILE_NAME);
    let total = data.len();
    let mut f = std::fs::File::create(&path).map_err(|e| Error::io(&path, e))?;
    // From here the board may have part of the image, also when the very
    // first write fails half-way.
    progress(Progress::Writing { done: 0, total });
    let mut done = 0;
    // Set once the OS has been offered every byte.
    let mut all_offered = false;
    let res: std::io::Result<()> = (|| {
        // 64 blocks (32 KiB) per write so progress moves.
        for chunk in data.chunks(64 * uf2::BLOCK_SIZE) {
            all_offered = done + chunk.len() == total;
            f.write_all(chunk)?;
            done += chunk.len();
            progress(Progress::Writing { done, total });
        }
        f.flush()?;
        f.sync_all()?;
        Ok(())
    })();
    match res {
        Ok(()) => Ok(false),
        Err(e) if !all_offered => Err(Error::io(path, e)),
        Err(e) => {
            // Give the OS a moment to notice the unmount.
            let t0 = Instant::now();
            while t0.elapsed() < Duration::from_secs(3) {
                if !drive_present(root) {
                    log::debug!("write error {e} after drive vanished: treating as bootloader reset");
                    progress(Progress::BootloaderReset);
                    return Ok(true);
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(Error::io(path, e))
        }
    }
}

/// Poll until `root` no longer holds a UF2 drive.
pub fn wait_drive_gone(root: &Path, timeout: Duration) -> Result<()> {
    let t0 = Instant::now();
    while drive_present(root) {
        if t0.elapsed() > timeout {
            return Err(Error::Timeout { what: "the UF2 drive to disappear (bootloader reset)", secs: timeout.as_secs() });
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Ok(())
}

impl Flasher for Uf2Flasher {
    fn profile(&self) -> &'static BoardProfile {
        self.profile
    }

    fn flash(&mut self, firmware: &FlashImage, mode: &Mode, progress: &mut dyn FnMut(Progress)) -> Result<Activation> {
        let data = build_uf2(firmware, self.profile, mode, self.family)?;
        let reset_seen = write_uf2_to_drive(&self.drive.root, &data, progress)?;
        if !reset_seen {
            progress(Progress::WaitingForDriveToVanish);
            wait_drive_gone(&self.drive.root, self.vanish_timeout)?;
        }
        // The bootloader restarts only once it has every block.
        Ok(Activation::Confirmed)
    }
}

/// Flashes a PCA10059 (or similar) through the Nordic Open USB bootloader.
/// **Hardware-untested.**
pub struct NordicDfuFlasher {
    pub port_name: String,
    pub profile: &'static BoardProfile,
}

impl NordicDfuFlasher {
    pub fn new(port_name: String, profile: &'static BoardProfile) -> Result<Self> {
        if !matches!(profile.bootloader, Bootloader::NordicOpenDfu { .. }) {
            return Err(Error::WrongBootloader(profile.name));
        }
        Ok(Self { port_name, profile })
    }

    /// The contiguous application binary sent over DFU (starts at
    /// `app_start`; with a key page it is padded with 0xFF up to and
    /// including the key page).
    pub fn dfu_payload(firmware: &FlashImage, profile: &'static BoardProfile, mode: &Mode) -> Result<Vec<u8>> {
        let img = build_image(firmware, profile, mode)?;
        img.flatten(profile.app_start).ok_or(Error::EmptyImage)
    }
}

impl Flasher for NordicDfuFlasher {
    fn profile(&self) -> &'static BoardProfile {
        self.profile
    }

    fn flash(&mut self, firmware: &FlashImage, mode: &Mode, progress: &mut dyn FnMut(Progress)) -> Result<Activation> {
        match mode {
            // The DFU bootloader replaces the whole application bank, so we
            // can't preserve a key page we don't know. Updates over DFU must
            // re-send the key page; the caller has to supply it.
            Mode::Update => {
                return Err(Error::Dfu(
                    "firmware-only update is not possible over Nordic DFU (it erases the key page); re-provision instead"
                        .into(),
                ));
            }
            Mode::KeyOnly(_) => {
                return Err(Error::Dfu(
                    "a key-only write is not possible over Nordic DFU (it needs the whole application image)".into(),
                ));
            }
            Mode::Provision(_) => {}
        }
        let payload = Self::dfu_payload(firmware, self.profile, mode)?;
        let mut conn = DfuConnection::open_serial(&self.port_name)?;
        conn.flash(&payload, &mut |p| progress(Progress::Dfu(p)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hidcast_proto::board::{NICENANO, PCA10059};

    fn fw() -> FlashImage {
        FlashImage::from_bin(&[0xAB; 600], NICENANO.app_start).unwrap()
    }

    #[test]
    fn update_vs_provision_uf2() {
        let k = KeyPage { dev_id: 5, psk: [9; 32] };
        let upd = uf2::read(&build_uf2(&fw(), &NICENANO, &Mode::Update, None).unwrap()).unwrap();
        assert_eq!(upd.image.range(), Some((NICENANO.app_start, NICENANO.app_start + 768)));
        let prov = uf2::read(&build_uf2(&fw(), &NICENANO, &Mode::Provision(k.clone()), Some(0x239A_00B3)).unwrap()).unwrap();
        assert_eq!(prov.family_ids, vec![0x239A_00B3]);
        assert_eq!(prov.image.range().unwrap().1, NICENANO.key_page + 4096);
    }

    #[test]
    fn key_only_is_the_key_page_blocks() {
        let k = KeyPage { dev_id: 7, psk: [3; 32] };
        let data = build_uf2(&fw(), &NICENANO, &Mode::KeyOnly(k.clone()), None).unwrap();
        // 4 KiB page, 256 bytes per block.
        assert_eq!(data.len() / uf2::BLOCK_SIZE, 16);
        let r = uf2::read(&data).unwrap();
        assert_eq!(r.image.range(), Some((NICENANO.key_page, NICENANO.key_page + 4096)));
        let page = r.image.flatten(NICENANO.key_page).unwrap();
        assert_eq!(KeyPage::decode(&page).unwrap(), k);
        assert_eq!(Mode::KeyOnly(k.clone()).key(), Some(&k));
        assert_eq!(Mode::Update.key(), None);
    }

    #[test]
    fn key_only_refused_over_dfu() {
        let k = KeyPage { dev_id: 7, psk: [3; 32] };
        let mut f = NordicDfuFlasher::new("not-a-port".into(), &PCA10059).unwrap();
        let fw = FlashImage::from_bin(&[1, 2, 3, 4], PCA10059.app_start).unwrap();
        assert!(matches!(f.flash(&fw, &Mode::KeyOnly(k), &mut |_| {}), Err(Error::Dfu(_))));
    }

    #[test]
    fn refuses_out_of_range_firmware() {
        let bad = FlashImage::from_bin(&[0; 16], 0x1000).unwrap(); // would overwrite the SoftDevice
        assert!(matches!(build_uf2(&bad, &NICENANO, &Mode::Update, None), Err(Error::OutOfBounds { .. })));
    }

    #[test]
    fn write_to_fake_drive() {
        let dir = std::env::temp_dir().join(format!("hidcast-fake-drive-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("INFO_UF2.TXT"), "UF2 Bootloader 0.6.0\nBoard-ID: nRF52840-nicenano\n").unwrap();
        let data = build_uf2(&fw(), &NICENANO, &Mode::Update, None).unwrap();
        let mut events = vec![];
        assert!(!write_uf2_to_drive(&dir, &data, &mut |p| events.push(p)).unwrap());
        assert!(matches!(events.first(), Some(Progress::Writing { done: 0, .. })), "announced before the first byte");
        assert!(matches!(events.last(), Some(Progress::Writing { done, total }) if done == total));
        assert_eq!(std::fs::read(dir.join(UF2_FILE_NAME)).unwrap(), data);
        let drive = crate::detect::probe_uf2_drive(&dir).unwrap();
        assert_eq!(drive.profile.unwrap().name, "nicenano");
        std::fs::remove_file(dir.join("INFO_UF2.TXT")).unwrap();
        wait_drive_gone(&dir, Duration::from_secs(1)).unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }

    /// An error with no progress event before it means nothing was sent:
    /// callers undo their bookkeeping (a saved key) on exactly that.
    #[test]
    fn errors_before_any_write_report_no_progress() {
        let root = std::env::temp_dir().join(format!("hidcast-no-such-drive-{}", std::process::id()));
        let drive = Uf2Drive { root, info: Default::default(), profile: Some(&NICENANO) };
        let mut f = Uf2Flasher::new(drive, &NICENANO).unwrap();
        let mut events = 0;
        // The drive is gone: the file can't even be created.
        assert!(f.flash(&fw(), &Mode::Update, &mut |_| events += 1).is_err());
        // The firmware does not fit the board: refused before any I/O.
        let bad = FlashImage::from_bin(&[0; 16], 0x1000).unwrap();
        assert!(f.flash(&bad, &Mode::Update, &mut |_| events += 1).is_err());
        assert_eq!(events, 0);
    }

    #[test]
    fn dfu_payload_layout() {
        let f = FlashImage::from_bin(&[1, 2, 3], PCA10059.app_start).unwrap();
        let p = NordicDfuFlasher::dfu_payload(&f, &PCA10059, &Mode::Update).unwrap();
        assert_eq!(p, vec![1, 2, 3, 0xFF]);
        let k = KeyPage { dev_id: 1, psk: [2; 32] };
        let p = NordicDfuFlasher::dfu_payload(&f, &PCA10059, &Mode::Provision(k.clone())).unwrap();
        assert_eq!(p.len() as u32, PCA10059.key_page + 4096 - PCA10059.app_start);
        let off = (PCA10059.key_page - PCA10059.app_start) as usize;
        assert_eq!(KeyPage::decode(&p[off..]).unwrap(), k);
        assert!(NordicDfuFlasher::new("x".into(), &NICENANO).is_err());
    }
}
