//! Command-line interface. `main.rs` only parses and dispatches here so the
//! same operations can later back the GUI.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use clap::{Parser, Subcommand};
use hidcast_flash::detect::{self, DfuPort, Uf2Drive};
use hidcast_flash::flash::{self, NordicDfuFlasher, Uf2Flasher};
use hidcast_flash::mgmt::Receiver;
use hidcast_flash::{Flasher, Mode, Progress};
use hidcast_proto::board::{self, BoardProfile, Bootloader};
use hidcast_proto::keypage::KeyPage;

use crate::firmware;
use crate::store::{dev_id_hex, KeyStore};

#[derive(Parser, Debug)]
#[command(name = "hidcast", version, about = "HIDCast: flash, provision and manage HIDCast receivers")]
pub struct Cli {
    /// Store receiver keys in this plain-text JSON file instead of the OS
    /// keychain. INSECURE; meant for testing and CI.
    #[arg(long, global = true, value_name = "PATH")]
    pub keystore_file: Option<PathBuf>,

    /// Directory for receivers.toml (default: the platform config dir).
    #[arg(long, global = true, value_name = "DIR")]
    pub config_dir: Option<PathBuf>,

    /// More logging (-v debug, -vv trace).
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    pub verbose: u8,

    #[command(subcommand)]
    pub cmd: Cmd,
}

#[derive(Subcommand, Debug)]
pub enum Cmd {
    /// List UF2 bootloader drives, Nordic DFU ports and HIDCast receivers.
    Devices,
    /// Flash HIDCast firmware. Without --update, also provisions a new key.
    Flash(FlashArgs),
    /// Show a connected receiver's DeviceInfo.
    Info(SelectArgs),
    /// Reboot a connected receiver into its bootloader.
    Bootloader(SelectArgs),
    /// Blink a connected receiver's LED.
    Identify(SelectArgs),
    /// Bring-up test: make the receiver type a test string (or move the mouse).
    TestType {
        /// Move the mouse instead of typing.
        #[arg(long)]
        mouse: bool,
        /// Wait this many seconds first, so you can focus a text field.
        #[arg(long, default_value_t = 0)]
        delay: u64,
        #[command(flatten)]
        sel: SelectArgs,
    },
    /// Scan over Bluetooth LE for HIDCast receivers.
    Scan(crate::control::ScanArgs),
    /// Connect over BLE, send text or keys to the target, disconnect (no input capture).
    Send(crate::control::SendArgs),
    /// KVM mode: forward this computer's keyboard and mouse to the target (hotkey toggles).
    Connect(crate::control::ConnectArgs),
    /// Manage known receivers in the key store.
    Receivers {
        #[command(subcommand)]
        cmd: ReceiversCmd,
    },
}

#[derive(clap::Args, Debug)]
pub struct SelectArgs {
    /// USB serial number of the receiver (when several are connected).
    #[arg(long)]
    pub serial: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct FlashArgs {
    /// Firmware image (ELF or raw .bin). Default: firmware/dist/hidcast-<board>.bin.
    #[arg(long, value_name = "PATH")]
    pub firmware: Option<PathBuf>,
    /// Load address for a raw .bin (default: the board's application start).
    #[arg(long, value_parser = parse_u32, value_name = "ADDR")]
    pub base: Option<u32>,
    /// Board profile (e.g. nicenano, pca10059). Default: detect.
    #[arg(long, value_name = "NAME")]
    pub board: Option<String>,
    /// Friendly name for the new receiver.
    #[arg(long, value_name = "FRIENDLY")]
    pub name: Option<String>,
    /// Firmware update only: keep the existing key page.
    #[arg(long)]
    pub update: bool,
    /// Override the UF2 familyID (e.g. 0xADA52840, or 0x239A00B3 for nice!nano).
    #[arg(long, value_parser = parse_u32, value_name = "ID")]
    pub family: Option<u32>,
    /// Don't touch the board: write the .uf2 (or DFU .bin) to this path instead.
    #[arg(long, value_name = "OUT")]
    pub dry_run: Option<PathBuf>,
    /// With --dry-run: still save the generated key to the key store.
    #[arg(long, requires = "dry_run")]
    pub save_key: bool,
    /// Don't wait for the receiver to enumerate after flashing.
    #[arg(long)]
    pub no_wait: bool,
    /// Seconds to wait for the receiver after flashing.
    #[arg(long, default_value_t = 20)]
    pub wait_secs: u64,
    /// USB serial number of a running receiver to update/re-key.
    #[arg(long)]
    pub serial: Option<String>,
}

#[derive(Subcommand, Debug)]
pub enum ReceiversCmd {
    /// List known receivers.
    List,
    /// Rename a receiver (select by name or dev_id prefix).
    Rename { receiver: String, new_name: String },
    /// Delete a receiver's key and metadata.
    Forget { receiver: String },
}

pub fn parse_u32(s: &str) -> Result<u32, String> {
    let t = s.trim().replace('_', "");
    let r = match t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        Some(h) => u32::from_str_radix(h, 16),
        None => t.parse(),
    };
    r.map_err(|e| format!("{s:?} is not a u32 (decimal or 0x-hex): {e}"))
}

pub fn run(cli: Cli) -> Result<()> {
    let open_store = || KeyStore::open(cli.config_dir.clone(), cli.keystore_file.clone());
    match cli.cmd {
        Cmd::Devices => devices(),
        Cmd::Flash(ref a) => flash_cmd(a, &open_store()?),
        Cmd::Info(ref s) => info(s, &open_store()?),
        Cmd::Bootloader(ref s) => {
            let r = Receiver::open(s.serial.as_deref())?;
            r.enter_bootloader()?;
            println!("Bootloader requested. The board should now appear as a UF2 drive / DFU port.");
            println!("(The firmware only honours this within 30 s of being plugged in; otherwise double-tap RST.)");
            Ok(())
        }
        Cmd::Identify(ref s) => {
            Receiver::open(s.serial.as_deref())?.identify()?;
            println!("Identify sent: the receiver's LED should blink.");
            Ok(())
        }
        Cmd::TestType { mouse, delay, ref sel } => {
            let rx = Receiver::open(sel.serial.as_deref())?;
            for left in (1..=delay).rev() {
                eprint!("\rsending in {left}s... focus a text field ");
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
            if delay > 0 {
                eprintln!();
            }
            rx.test_type(mouse)?;
            println!("Test {} started on the target.", if mouse { "mouse movement" } else { "typing" });
            Ok(())
        }
        Cmd::Receivers { ref cmd } => receivers(cmd, &open_store()?),
        Cmd::Scan(ref a) => crate::control::scan(a, &open_store()?),
        Cmd::Send(ref a) => crate::control::send(a, &open_store()?),
        Cmd::Connect(ref a) => crate::control::connect(a, &open_store()?),
    }
}

fn hex(v: u32) -> String {
    format!("0x{v:08x}")
}

fn bootloader_desc(p: &BoardProfile) -> String {
    match p.bootloader {
        Bootloader::AdafruitUf2 { family_id, .. } => format!("UF2, family {}", hex(family_id)),
        Bootloader::NordicOpenDfu { vid, pid, .. } => format!("Nordic Open DFU {vid:04x}:{pid:04x}"),
    }
}

fn devices() -> Result<()> {
    let inv = detect::scan();
    println!("UF2 bootloader drives:");
    if inv.uf2_drives.is_empty() {
        println!("  (none)");
    }
    for d in &inv.uf2_drives {
        let i = &d.info;
        println!("  {}", d.root.display());
        println!("    model:      {}", i.model.as_deref().unwrap_or("?"));
        println!("    board-id:   {}", i.board_id.as_deref().unwrap_or("?"));
        println!("    bootloader: UF2 {}", i.bootloader_version.as_deref().unwrap_or("?"));
        if let Some(sd) = &i.softdevice {
            println!("    softdevice: {sd}");
        }
        match d.profile {
            Some(p) => println!(
                "    profile:    {} (app {}..{}, key page {}, {})",
                p.name,
                hex(p.app_start),
                hex(p.app_end),
                hex(p.key_page),
                bootloader_desc(p)
            ),
            None => println!("    profile:    UNKNOWN board; not supported yet"),
        }
    }
    println!("Nordic DFU serial ports:");
    if inv.dfu_ports.is_empty() {
        println!("  (none)");
    }
    for p in &inv.dfu_ports {
        println!("  {} (board {}, serial {})", p.port_name, p.profile.name, p.serial_number.as_deref().unwrap_or("?"));
    }
    println!("HIDCast receivers:");
    if inv.hidcast.is_empty() {
        println!("  (none)");
    }
    for d in &inv.hidcast {
        print!("  {} serial {}", d.product().unwrap_or("HIDCast"), d.serial_number().unwrap_or("?"));
        match Receiver::open_device(d).and_then(|r| r.get_info()) {
            Ok(i) => println!(
                ": fw {}.{}.{}, board {}, {}",
                i.fw_version.0,
                i.fw_version.1,
                i.fw_version.2,
                i.board,
                i.dev_id.map(|id| format!("dev_id {}", dev_id_hex(id))).unwrap_or_else(|| "unprovisioned".into())
            ),
            Err(e) => println!(": (GET_INFO failed: {e})"),
        }
    }
    if inv.uf2_drives.is_empty() && !inv.other_usb.is_empty() {
        println!("Other boards (not in bootloader mode):");
        for o in &inv.other_usb {
            println!("  {:04x}:{:04x} {}", o.vid, o.pid, o.product.as_deref().unwrap_or(""));
        }
        println!("  To flash one, double-tap its RST pad to GND so it mounts as a UF2 drive.");
    }
    Ok(())
}

enum Target {
    Uf2(Uf2Drive),
    Dfu(DfuPort),
}

impl Target {
    fn profile(&self) -> Option<&'static BoardProfile> {
        match self {
            Target::Uf2(d) => d.profile,
            Target::Dfu(p) => Some(p.profile),
        }
    }
}

fn pick_target(want: Option<&'static BoardProfile>) -> Result<Option<Target>> {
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

fn flash_cmd(a: &FlashArgs, store: &KeyStore) -> Result<()> {
    let want = match &a.board {
        Some(n) => Some(board::by_name(n).ok_or_else(|| {
            let names: Vec<_> = board::ALL.iter().map(|b| b.name).collect();
            anyhow!("unknown board {n:?}; known boards: {}", names.join(", "))
        })?),
        None => None,
    };

    // A running receiver we came from (for update over DFU and for messages).
    let mut came_from_dev_id: Option<u64> = None;

    // Find what we're flashing. A dry run with --board needs no hardware.
    let target = if a.dry_run.is_some() && want.is_some() {
        None
    } else {
        match pick_target(want)? {
            Some(t) => Some(t),
            None if a.dry_run.is_some() => bail!("no board detected; pass --board NAME for a dry run"),
            None => {
                // A running HIDCast receiver: ask it to enter its bootloader.
                let r = Receiver::open(a.serial.as_deref()).map_err(|e| {
                    anyhow!(
                        "no board in bootloader mode found ({e}).\n\
                         Double-tap RST to GND (UF2 boards) or press the side RESET button (PCA10059), then retry."
                    )
                })?;
                if let Ok(i) = r.get_info() {
                    came_from_dev_id = i.dev_id;
                    eprintln!("Found running receiver (board {}); asking it to enter the bootloader...", i.board);
                }
                r.enter_bootloader()?;
                drop(r);
                let t = wait_for_bootloader(want, Duration::from_secs(15))?;
                Some(t)
            }
        }
    };

    let profile: &'static BoardProfile = match (want, target.as_ref().and_then(Target::profile)) {
        (Some(w), Some(d)) if w.name != d.name => {
            bail!("--board {} given, but the connected board is a {}", w.name, d.name)
        }
        (Some(w), _) => w,
        (None, Some(d)) => d,
        (None, None) => bail!("connected bootloader's board is not recognised; pass --board NAME if you are sure"),
    };

    let (fw, source) = firmware::load(a.firmware.as_deref(), profile, a.base)?;
    let (lo, hi) = fw.range().ok_or_else(|| anyhow!("firmware image is empty"))?;
    eprintln!("Firmware {source}: {} bytes at {}..{} for board {}", fw.data_len(), hex(lo), hex(hi), profile.name);
    fw.validate(profile)?;

    // Key handling.
    let is_dfu = matches!(profile.bootloader, Bootloader::NordicOpenDfu { .. });
    let (mode, new_key) = if a.update {
        if is_dfu {
            // Nordic DFU rewrites the whole app bank; re-send the known key.
            let id = came_from_dev_id.ok_or_else(|| {
                anyhow!("firmware-only update over Nordic DFU needs the receiver running so its dev_id can be read")
            })?;
            let psk = store
                .psk(id)?
                .ok_or_else(|| anyhow!("receiver {} is not in the key store; re-provision instead", dev_id_hex(id)))?;
            (Mode::Provision(KeyPage { dev_id: id, psk }), false)
        } else {
            (Mode::Update, false)
        }
    } else {
        let mut psk = [0u8; 32];
        getrandom::fill(&mut psk).map_err(|e| anyhow!("OS random number generator failed: {e}"))?;
        let dev_id = getrandom::u64().map_err(|e| anyhow!("OS random number generator failed: {e}"))?;
        (Mode::Provision(KeyPage { dev_id, psk }), true)
    };
    let family = a.family.unwrap_or_else(|| flash::default_family(profile));

    let friendly = |k: &KeyPage| a.name.clone().unwrap_or_else(|| format!("{}-{}", profile.name, &dev_id_hex(k.dev_id)[..6]));

    if let Some(out) = &a.dry_run {
        let (bytes, what) = if is_dfu {
            (NordicDfuFlasher::dfu_payload(&fw, profile, &mode)?, "Nordic DFU application binary")
        } else {
            (flash::build_uf2(&fw, profile, &mode, Some(family))?, "UF2")
        };
        std::fs::write(out, &bytes).with_context(|| format!("writing {}", out.display()))?;
        println!("Dry run: wrote {what} ({} bytes) to {}", bytes.len(), out.display());
        if !is_dfu {
            println!("  blocks: {}, familyID: {}", bytes.len() / hidcast_flash::uf2::BLOCK_SIZE, hex(family));
        }
        match &mode {
            Mode::Update => println!("  mode: update (key page not included)"),
            Mode::Provision(k) => {
                println!("  mode: provision, dev_id {}, key page at {}", dev_id_hex(k.dev_id), hex(profile.key_page));
                if new_key && a.save_key {
                    let m = store.add(k.dev_id, &k.psk, &friendly(k), profile.name)?;
                    println!("  key saved as {:?} ({})", m.name, store.describe());
                } else if new_key {
                    println!("  key NOT saved (pass --save-key to keep it); this .uf2 would be useless to copy by hand");
                }
            }
        }
        return Ok(());
    }

    let target = target.ok_or_else(|| anyhow!("internal: no target"))?;

    // Save the key before writing, so a flashed board is never orphaned; roll
    // back if the flash fails.
    let saved = match (&mode, new_key) {
        (Mode::Provision(k), true) => Some(store.add(k.dev_id, &k.psk, &friendly(k), profile.name)?),
        _ => None,
    };

    let mut progress = |p: Progress| match p {
        Progress::Writing { done, total } => eprint!("\r  writing {:>3}%", done * 100 / total.max(1)),
        Progress::BootloaderReset => eprintln!("\n  bootloader reset (expected)"),
        Progress::WaitingForDriveToVanish => eprintln!("\n  waiting for the bootloader to restart..."),
        Progress::WaitingForReceiver => eprintln!("  waiting for HIDCast receiver to enumerate..."),
        Progress::ReceiverFound { serial } => eprintln!("  receiver found (serial {})", serial.as_deref().unwrap_or("?")),
        Progress::Dfu(d) => eprint!("\r  DFU: {d:?}            "),
    };

    let result = (|| -> Result<()> {
        let mut flasher: Box<dyn Flasher> = match target {
            Target::Uf2(drive) => {
                eprintln!("Flashing via UF2 drive {} (familyID {})", drive.root.display(), hex(family));
                let mut f = Uf2Flasher::new(drive, profile)?;
                f.family = Some(family);
                Box::new(f)
            }
            Target::Dfu(port) => {
                eprintln!("Flashing via Nordic DFU on {} (untested on hardware)", port.port_name);
                Box::new(NordicDfuFlasher::new(port.port_name, profile)?)
            }
        };
        flasher.flash(&fw, &mode, &mut progress)?;
        Ok(())
    })();
    if let Err(e) = result {
        if let Some(m) = &saved
            && let Err(e2) = store.forget(&m.dev_id) {
                eprintln!("warning: could not remove unused key {}: {e2:#}", m.dev_id);
            }
        return Err(e.context("flashing failed"));
    }
    eprintln!("Flash written.");
    if let Some(m) = &saved {
        println!("Provisioned receiver {:?}, dev_id {} (key in {})", m.name, m.dev_id, store.describe());
    }

    if a.no_wait {
        return Ok(());
    }
    let dev = flash::wait_for_receiver(None, Duration::from_secs(a.wait_secs), &mut progress).context(
        "the board was flashed but no HIDCast receiver showed up; if the firmware has no USB yet this is expected",
    )?;
    let info = Receiver::open_device(&dev).and_then(|r| r.get_info()).context("reading DeviceInfo")?;
    println!(
        "Receiver running: fw {}.{}.{}, board {}, dev_id {}",
        info.fw_version.0,
        info.fw_version.1,
        info.fw_version.2,
        info.board,
        info.dev_id.map(dev_id_hex).unwrap_or_else(|| "none (unprovisioned)".into())
    );
    if let Mode::Provision(k) = &mode
        && info.dev_id != Some(k.dev_id) {
            bail!("receiver reports dev_id {:?}, expected {}: key page not applied", info.dev_id.map(dev_id_hex), dev_id_hex(k.dev_id));
        }
    Ok(())
}

fn wait_for_bootloader(want: Option<&'static BoardProfile>, timeout: Duration) -> Result<Target> {
    let t0 = std::time::Instant::now();
    loop {
        if let Some(t) = pick_target(want)? {
            return Ok(t);
        }
        if t0.elapsed() > timeout {
            bail!(
                "receiver did not reappear in bootloader mode within {}s (it only accepts the request \
                 within 30 s of plug-in); double-tap RST to GND instead",
                timeout.as_secs()
            );
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn info(s: &SelectArgs, store: &KeyStore) -> Result<()> {
    let r = Receiver::open(s.serial.as_deref())?;
    let i = r.get_info()?;
    println!("serial:   {}", r.serial_number.as_deref().unwrap_or("?"));
    println!("proto:    {}", i.proto);
    println!("firmware: {}.{}.{}", i.fw_version.0, i.fw_version.1, i.fw_version.2);
    println!("board:    {}", i.board);
    match i.dev_id {
        Some(id) => {
            let name = store.find_by_dev_id(id).ok().flatten().map(|m| m.name);
            println!("dev_id:   {} ({})", dev_id_hex(id), name.as_deref().unwrap_or("not in key store"));
        }
        None => println!("dev_id:   none (unprovisioned)"),
    }
    Ok(())
}

fn receivers(cmd: &ReceiversCmd, store: &KeyStore) -> Result<()> {
    match cmd {
        ReceiversCmd::List => {
            let l = store.list()?;
            if l.is_empty() {
                println!("No receivers. Provision one with `hidcast flash`.");
            }
            for r in l {
                println!("{}  {:<20} {:<10} created {}", r.dev_id, r.name, r.board, r.created);
            }
        }
        ReceiversCmd::Rename { receiver, new_name } => {
            let r = store.rename(receiver, new_name)?;
            println!("Renamed {} to {:?}", r.dev_id, r.name);
        }
        ReceiversCmd::Forget { receiver } => {
            let r = store.forget(receiver)?;
            println!("Forgot {} ({:?}). Re-flash that receiver to use it again.", r.dev_id, r.name);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn parse_numbers() {
        assert_eq!(parse_u32("0xADA52840"), Ok(0xADA5_2840));
        assert_eq!(parse_u32("0x239a_00b3"), Ok(0x239A_00B3));
        assert_eq!(parse_u32("4096"), Ok(4096));
        assert!(parse_u32("0xZZ").is_err());
        assert!(parse_u32("").is_err());
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hidcast-cli-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Dry-run end to end with --board (no hardware) and a file key store.
    #[test]
    fn dry_run_provision_writes_parsable_uf2() {
        let d = tmp("dry");
        let fw = d.join("fw.bin");
        std::fs::write(&fw, vec![0x5Au8; 3000]).unwrap();
        let out = d.join("out.uf2");
        let cli = Cli::try_parse_from([
            "hidcast",
            "--config-dir",
            d.to_str().unwrap(),
            "--keystore-file",
            d.join("keys.json").to_str().unwrap(),
            "flash",
            "--board",
            "nicenano",
            "--firmware",
            fw.to_str().unwrap(),
            "--name",
            "test-rx",
            "--dry-run",
            out.to_str().unwrap(),
            "--save-key",
        ])
        .unwrap();
        run(cli).unwrap();
        let f = hidcast_flash::uf2::read(&std::fs::read(&out).unwrap()).unwrap();
        assert_eq!(f.family_ids, vec![board::UF2_FAMILY_NRF52840]);
        let kp: Vec<u8> = (0..64).map(|i| f.image.byte_at(board::NICENANO.key_page + i).unwrap()).collect();
        let k = KeyPage::decode(&kp).unwrap();
        let store = KeyStore::open(Some(d.clone()), Some(d.join("keys.json"))).unwrap();
        assert_eq!(store.find("test-rx").unwrap().dev_id, dev_id_hex(k.dev_id));
        assert_eq!(store.psk(k.dev_id).unwrap(), Some(k.psk));
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn dry_run_rejects_out_of_range_firmware() {
        let d = tmp("range");
        let fw = d.join("fw.bin");
        std::fs::write(&fw, vec![0u8; 16]).unwrap();
        let cli = Cli::try_parse_from([
            "hidcast",
            "--config-dir",
            d.to_str().unwrap(),
            "--keystore-file",
            d.join("k.json").to_str().unwrap(),
            "flash",
            "--board",
            "nicenano",
            "--firmware",
            fw.to_str().unwrap(),
            "--base",
            "0x1000",
            "--update",
            "--dry-run",
            d.join("o.uf2").to_str().unwrap(),
        ])
        .unwrap();
        let e = run(cli).unwrap_err();
        assert!(format!("{e:#}").contains("outside the application area"), "{e:#}");
        std::fs::remove_dir_all(&d).ok();
    }
}
