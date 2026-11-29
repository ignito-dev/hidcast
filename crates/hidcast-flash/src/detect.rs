//! Find boards attached to the host: UF2 bootloader drives, Nordic Open DFU
//! serial ports, and receivers already running HIDCast.
//!
//! All functions here are read-only.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use hidcast_proto::board::{self, BoardProfile, Bootloader};
use hidcast_proto::usb;
use nusb::MaybeFuture;

/// Parsed `INFO_UF2.TXT`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Uf2Info {
    /// e.g. "0.6.0" from "UF2 Bootloader 0.6.0 lib/nrfx ...".
    pub bootloader_version: Option<String>,
    /// First line verbatim.
    pub bootloader_line: Option<String>,
    pub model: Option<String>,
    pub board_id: Option<String>,
    /// e.g. "S140 version 6.1.1".
    pub softdevice: Option<String>,
    pub date: Option<String>,
}

impl Uf2Info {
    pub fn parse(text: &str) -> Self {
        let mut info = Uf2Info::default();
        for (i, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if (i == 0 || line.starts_with("UF2 Bootloader"))
                && let Some(rest) = line.strip_prefix("UF2 Bootloader") {
                    info.bootloader_version = rest.split_whitespace().next().map(str::to_owned);
                    info.bootloader_line = Some(line.to_owned());
                    continue;
                }
            let Some((k, v)) = line.split_once(':') else { continue };
            let v = v.trim().to_owned();
            match k.trim().to_ascii_lowercase().as_str() {
                "model" => info.model = Some(v),
                "board-id" => info.board_id = Some(v),
                "softdevice" => info.softdevice = Some(v),
                "date" => info.date = Some(v),
                _ => {}
            }
        }
        info
    }

    /// Board profile matching `Board-ID`.
    pub fn profile(&self) -> Option<&'static BoardProfile> {
        self.board_id.as_deref().and_then(board::by_board_id)
    }
}

/// A mounted UF2 bootloader drive.
#[derive(Clone, Debug)]
pub struct Uf2Drive {
    /// Mount point / drive root.
    pub root: PathBuf,
    pub info: Uf2Info,
    pub profile: Option<&'static BoardProfile>,
}

/// Candidate mount points for removable drives on this OS.
fn candidate_roots() -> Vec<PathBuf> {
    let mut out: BTreeSet<PathBuf> = BTreeSet::new();
    #[cfg(windows)]
    {
        for letter in b'A'..=b'Z' {
            out.insert(PathBuf::from(format!("{}:\\", letter as char)));
        }
    }
    #[cfg(not(windows))]
    {
        let mut parents: Vec<PathBuf> = vec!["/Volumes".into(), "/mnt".into(), "/media".into()];
        if let Ok(user) = std::env::var("USER") {
            parents.push(PathBuf::from("/media").join(&user));
            parents.push(PathBuf::from("/run/media").join(&user));
        }
        for p in parents {
            if let Ok(rd) = std::fs::read_dir(&p) {
                for e in rd.flatten() {
                    out.insert(e.path());
                }
            }
        }
        #[cfg(target_os = "linux")]
        if let Ok(text) = std::fs::read_to_string("/proc/self/mountinfo") {
            for mp in parse_mountinfo(&text) {
                out.insert(mp);
            }
        }
    }
    out.into_iter().collect()
}

/// Mount points from `/proc/self/mountinfo` (field 5), with octal escapes
/// (`\040` = space) decoded. Pseudo filesystems are skipped.
pub fn parse_mountinfo(text: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split(' ').collect();
        if fields.len() < 5 {
            continue;
        }
        // Filesystem type follows the " - " separator.
        let fstype = fields.iter().position(|f| *f == "-").and_then(|i| fields.get(i + 1)).copied().unwrap_or("");
        if !matches!(fstype, "vfat" | "msdos" | "fat" | "exfat" | "fuseblk" | "") {
            continue;
        }
        out.push(PathBuf::from(unescape_mount(fields[4])));
    }
    out
}

fn unescape_mount(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 3 < b.len() && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c)) {
            let v = (b[i + 1] - b'0') as u32 * 64 + (b[i + 2] - b'0') as u32 * 8 + (b[i + 3] - b'0') as u32;
            out.push(v as u8);
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Look at one directory: is it a UF2 drive?
pub fn probe_uf2_drive(root: &Path) -> Option<Uf2Drive> {
    let text = std::fs::read(root.join("INFO_UF2.TXT")).ok()?;
    let info = Uf2Info::parse(&String::from_utf8_lossy(&text));
    let profile = info.profile();
    Some(Uf2Drive { root: root.to_path_buf(), info, profile })
}

/// All mounted drives that contain `INFO_UF2.TXT`.
pub fn find_uf2_drives() -> Vec<Uf2Drive> {
    candidate_roots().iter().filter_map(|r| probe_uf2_drive(r)).collect()
}

/// A Nordic Open USB bootloader (Secure DFU over CDC ACM) serial port.
#[derive(Clone, Debug)]
pub struct DfuPort {
    pub port_name: String,
    pub serial_number: Option<String>,
    pub profile: &'static BoardProfile,
}

/// Serial ports whose USB VID:PID matches a profile with a Nordic Open DFU
/// bootloader (PCA10059: 1915:521F).
pub fn find_dfu_ports() -> Vec<DfuPort> {
    let Ok(ports) = serialport::available_ports() else { return Vec::new() };
    let mut out = Vec::new();
    for p in ports {
        let serialport::SerialPortType::UsbPort(u) = &p.port_type else { continue };
        // macOS lists both /dev/tty.* and /dev/cu.*; use the cu one.
        if cfg!(target_os = "macos") && p.port_name.starts_with("/dev/tty.") {
            continue;
        }
        let profile = board::ALL.iter().find(|b| {
            matches!(b.bootloader, Bootloader::NordicOpenDfu { vid, pid, .. } if vid == u.vid && pid == u.pid)
        });
        if let Some(profile) = profile {
            out.push(DfuPort { port_name: p.port_name.clone(), serial_number: u.serial_number.clone(), profile });
        }
    }
    out
}

/// A USB device with the HIDCast VID:PID (running our firmware).
#[derive(Clone, Debug)]
pub struct HidcastUsb {
    pub info: nusb::DeviceInfo,
}

impl HidcastUsb {
    pub fn serial_number(&self) -> Option<&str> {
        self.info.serial_number()
    }
    pub fn product(&self) -> Option<&str> {
        self.info.product_string()
    }
}

/// All attached devices with VID:PID from [`hidcast_proto::usb`].
pub fn find_hidcast_devices() -> Vec<HidcastUsb> {
    match nusb::list_devices().wait() {
        Ok(it) => it
            .filter(|d| d.vendor_id() == usb::VID && d.product_id() == usb::PID)
            .map(|info| HidcastUsb { info })
            .collect(),
        Err(e) => {
            log::warn!("USB enumeration failed: {e}");
            Vec::new()
        }
    }
}

/// A USB device that looks like a UF2-capable board (by VID:PID) but is not
/// in its bootloader and not running HIDCast — e.g. a nice!nano running ZMK.
#[derive(Clone, Debug)]
pub struct OtherBoard {
    pub vid: u16,
    pub pid: u16,
    pub product: Option<String>,
}

/// Adafruit / nice!nano VID 0x239A boards that are not HIDCast. Used for the
/// "double-tap RST" hint. Best effort.
pub fn find_other_boards() -> Vec<OtherBoard> {
    let Ok(it) = nusb::list_devices().wait() else { return Vec::new() };
    it.filter(|d| d.vendor_id() == 0x239A)
        .map(|d| OtherBoard { vid: d.vendor_id(), pid: d.product_id(), product: d.product_string().map(str::to_owned) })
        .collect()
}

/// Everything at once.
#[derive(Debug, Default)]
pub struct Inventory {
    pub uf2_drives: Vec<Uf2Drive>,
    pub dfu_ports: Vec<DfuPort>,
    pub hidcast: Vec<HidcastUsb>,
    pub other_usb: Vec<OtherBoard>,
}

pub fn scan() -> Inventory {
    Inventory {
        uf2_drives: find_uf2_drives(),
        dfu_ports: find_dfu_ports(),
        hidcast: find_hidcast_devices(),
        other_usb: find_other_boards(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NICENANO_INFO: &str = "UF2 Bootloader 0.6.0 lib/nrfx (v2.0.0) lib/tinyusb (0.10.1-41-gdf0cda2d) lib/uf2 (remotes/origin/configupdate-9-gadbb8c7)\r\nModel: nice!nano\r\nBoard-ID: nRF52840-nicenano\r\nSoftDevice: S140 version 6.1.1\r\nDate: Jun 19 2021\r\n";

    #[test]
    fn parse_info_uf2() {
        let i = Uf2Info::parse(NICENANO_INFO);
        assert_eq!(i.bootloader_version.as_deref(), Some("0.6.0"));
        assert_eq!(i.model.as_deref(), Some("nice!nano"));
        assert_eq!(i.board_id.as_deref(), Some("nRF52840-nicenano"));
        assert_eq!(i.softdevice.as_deref(), Some("S140 version 6.1.1"));
        assert_eq!(i.date.as_deref(), Some("Jun 19 2021"));
        assert_eq!(i.profile().unwrap().name, "nicenano");
    }

    #[test]
    fn parse_info_garbage() {
        let i = Uf2Info::parse("\u{0}\u{1}::\nBoard-ID:\n");
        assert_eq!(i.board_id.as_deref(), Some(""));
        assert!(i.profile().is_none());
        assert_eq!(Uf2Info::parse(""), Uf2Info::default());
    }

    #[test]
    fn mountinfo() {
        let t = "36 35 98:0 /mnt1 /mnt/parent rw,noatime master:1 - ext3 /dev/root rw\n\
                 40 25 8:17 / /run/media/me/NICE\\040NANO rw,nosuid shared:1 - vfat /dev/sdb rw\n\
                 garbage\n";
        assert_eq!(parse_mountinfo(t), vec![PathBuf::from("/run/media/me/NICE NANO")]);
    }

    /// Read-only probe of whatever is attached. Never fails; prints findings.
    #[test]
    fn scan_does_not_panic() {
        let inv = scan();
        eprintln!("{inv:#?}");
    }
}
