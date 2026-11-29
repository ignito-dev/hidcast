//! Command-line interface. `main.rs` only parses and dispatches here so the
//! same operations can later back the GUI.

use std::io::Write as _;
use std::path::{Path, PathBuf};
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
use crate::store::{dev_id_hex, effective_layout, KeyStore, ReceiverMeta};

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
    /// Connect over BLE, send text, keys, a soft key or a macro to the target, disconnect (no input capture).
    Send(SendCmd),
    /// KVM mode: forward this computer's keyboard and mouse to the target (hotkey toggles).
    Connect(crate::control::ConnectArgs),
    /// Manage known receivers in the key store.
    Receivers {
        #[command(subcommand)]
        cmd: ReceiversCmd,
    },
    /// List, inspect and check macros (macros.toml) and soft keys.
    Macros {
        /// Macros file (default: macros.toml in the config dir).
        #[arg(long, value_name = "PATH")]
        file: Option<PathBuf>,
        #[command(subcommand)]
        cmd: MacrosCmd,
    },
}

/// `send`: the plain send options plus `--macro` / `--soft`. `--layout`
/// defaults to the receiver's layout (`receivers set-layout`).
#[derive(clap::Args, Debug)]
#[command(mut_group("what", |g| g.args(["macro_sel", "soft"])))]
#[command(mut_arg("layout", |a| a
    .default_value(LAYOUT_FROM_RECEIVER)
    .help("Target keyboard layout for --text/--macro (default: the receiver's layout, see `receivers set-layout`)")))]
pub struct SendCmd {
    #[command(flatten)]
    pub base: crate::control::SendArgs,
    /// Run a macro by name or slot number (see `hidcast macros list`).
    #[arg(long = "macro", value_name = "NAME|SLOT")]
    pub macro_sel: Option<String>,
    /// Send one soft key / chord, e.g. "Ctrl+Alt+Del" or "Sleep" (see `hidcast macros soft-keys`).
    #[arg(long, value_name = "CHORD")]
    pub soft: Option<String>,
    /// Macros file for --macro (default: macros.toml in the config dir).
    #[arg(long, value_name = "PATH")]
    pub macros_file: Option<PathBuf>,
    /// Don't ask before running a macro marked `confirm = true`.
    #[arg(long, short = 'y')]
    pub yes: bool,
}

/// So code written against the plain `SendArgs` (`a.chord`, …) keeps working.
impl std::ops::Deref for SendCmd {
    type Target = crate::control::SendArgs;
    fn deref(&self) -> &Self::Target {
        &self.base
    }
}

const LAYOUT_FROM_RECEIVER: &str = "receiver";

#[derive(Subcommand, Debug)]
pub enum MacrosCmd {
    /// List macros (only those offered for --receiver, if given).
    List {
        #[arg(long, short)]
        receiver: Option<String>,
    },
    /// Show exactly what a macro sends.
    Show {
        /// Macro name or slot number.
        name: String,
        /// Check its text against this receiver's layout.
        #[arg(long, short)]
        receiver: Option<String>,
    },
    /// Validate every macro against the layouts of the receivers it targets.
    Check,
    /// Write a commented example macros.toml.
    Init {
        /// Overwrite an existing file.
        #[arg(long)]
        force: bool,
    },
    /// List the built-in soft keys (for `send --soft`).
    SoftKeys,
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
    /// Set the target PC's keyboard layout, used to type text and macros
    /// (en-US, en-GB, en-GB-mac).
    SetLayout { receiver: String, layout: String },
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
    let macros_path = |file: Option<&Path>| -> Result<PathBuf> {
        Ok(match (file, &cli.config_dir) {
            (Some(f), _) => f.to_path_buf(),
            (None, Some(d)) => d.join("macros.toml"),
            (None, None) => hidcast_macros::default_path()?,
        })
    };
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
        Cmd::Send(a) => {
            let path = macros_path(a.macros_file.as_deref())?;
            send_cmd(a, &open_store()?, &path)
        }
        Cmd::Macros { ref file, ref cmd } => macros_cmd(cmd, &macros_path(file.as_deref())?, &open_store()?),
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
    println!(
        "reset:    {} (RESETREAS 0x{:08x}{})",
        i.last_reset.describe(),
        i.last_reset.resetreas,
        if i.last_reset.panic { ", panic marker" } else { "" }
    );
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
                println!(
                    "{}  {:<20} {:<10} layout {:<10} created {}",
                    r.dev_id,
                    r.name,
                    r.board,
                    effective_layout(&r).name(),
                    r.created
                );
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
        ReceiversCmd::SetLayout { receiver, layout } => {
            let l: hidcast_link::Layout = layout.parse()?;
            let r = store.set_layout(receiver, l)?;
            println!("{:?} now types with layout {}", r.name, l);
        }
    }
    Ok(())
}

// ------------------------------------------------------- send / macros ---

/// `--receiver NAME`, or the only known receiver.
fn select_receiver(store: &KeyStore, sel: Option<&str>) -> Result<ReceiverMeta> {
    match sel {
        Some(s) => store.find(s),
        None => {
            let mut all = store.list()?;
            match all.len() {
                0 => bail!("no receivers in the key store; provision one with `hidcast flash`"),
                1 => Ok(all.pop().expect("one")),
                n => {
                    let names: Vec<_> = all.iter().map(|r| r.name.as_str()).collect();
                    bail!("{n} receivers known ({}); choose one with --receiver", names.join(", "))
                }
            }
        }
    }
}

fn load_macros(path: &Path) -> Result<(hidcast_macros::MacroSet, bool)> {
    if path.exists() {
        Ok((hidcast_macros::MacroSet::load(path)?, true))
    } else {
        Ok((hidcast_macros::MacroSet::builtin(), false))
    }
}

/// `--layout` if given, else the selected receiver's layout (en-US if the
/// receiver can't be determined; selecting it then fails with a clear error).
fn send_layout(a: &SendCmd, store: &KeyStore) -> Result<hidcast_link::Layout> {
    if a.base.layout != LAYOUT_FROM_RECEIVER {
        return Ok(a.base.layout.parse()?);
    }
    Ok(select_receiver(store, a.base.sel.receiver.as_deref()).map(|r| effective_layout(&r)).unwrap_or_default())
}

fn send_cmd(mut a: SendCmd, store: &KeyStore, macros_path: &Path) -> Result<()> {
    let layout = send_layout(&a, store)?;
    a.base.layout = layout.name().to_string();
    if a.macro_sel.is_none() && a.soft.is_none() {
        return crate::control::send(&a.base, store);
    }
    let meta = select_receiver(store, a.base.sel.receiver.as_deref())?;
    let dev_id = meta.dev_id()?;
    let psk = store.psk(dev_id)?.ok_or_else(|| anyhow!("no key for receiver {:?} in {}", meta.name, store.describe()))?;

    // Resolve and check everything before touching the radio.
    enum What {
        Soft(String, Vec<hidcast_capture::HidKey>),
        Macro(hidcast_macros::Macro),
    }
    let what = if let Some(s) = &a.soft {
        let keys = hidcast_macros::chord_keys(s).map_err(|e| anyhow!(e))?;
        What::Soft(hidcast_macros::chord_name(&keys), keys)
    } else {
        let sel = a.macro_sel.as_deref().expect("group");
        let (set, from_file) = load_macros(macros_path)?;
        let m = set.find(sel, Some(&meta.name)).map_err(|e| {
            let src = if from_file { macros_path.display().to_string() } else { "built-in examples".into() };
            anyhow!("{e} for receiver {:?} in {src} (see `hidcast macros list --receiver {}`)", meta.name, meta.name)
        })?;
        hidcast_macros::validate(m, layout)?;
        println!("Macro {:?} on {:?} (layout {layout}) sends:", m.name, meta.name);
        for line in hidcast_macros::describe(m) {
            println!("  {line}");
        }
        if m.confirm && !a.yes && !confirm("Run it?")? {
            bail!("cancelled");
        }
        What::Macro(m.clone())
    };

    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let mut cfg = hidcast_link::LinkConfig::new(dev_id, psk);
    cfg.key_delay = Duration::from_millis(a.base.key_delay);
    eprintln!("Connecting to {:?} ({})...", meta.name, meta.dev_id);
    rt.block_on(async {
        let connector = hidcast_link::ble::BleConnector::new(dev_id, psk).await.map_err(|e| anyhow!("{e}"))?;
        let (link, mut events) = hidcast_link::Link::spawn(connector, cfg, None);
        tokio::spawn(async move { while events.recv().await.is_some() {} });
        let r = async {
            link.wait_active(Duration::from_secs(a.base.connect_timeout))
                .await
                .map_err(|e| anyhow!("could not connect: {e}"))?;
            eprintln!("Connected; session active.");
            for left in (1..=a.base.delay).rev() {
                eprint!("\rsending in {left}s... focus the target ");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            if a.base.delay > 0 {
                eprintln!();
            }
            match &what {
                What::Soft(name, keys) => {
                    link.send_chord(keys).await?;
                    println!("Sent {name}.");
                }
                What::Macro(m) => {
                    let cancel = hidcast_macros::CancellationToken::new();
                    let c2 = cancel.clone();
                    tokio::spawn(async move {
                        if tokio::signal::ctrl_c().await.is_ok() {
                            c2.cancel();
                        }
                    });
                    eprintln!("(Ctrl+C cancels and releases all keys)");
                    hidcast_macros::run(&link, m, layout, Duration::ZERO, &cancel, |done, total| {
                        eprint!("\r  step {done}/{total}");
                    })
                    .await?;
                    eprintln!();
                    println!("Macro {:?} done.", m.name);
                }
            }
            anyhow::Ok(())
        }
        .await;
        link.shutdown().await;
        r
    })
}

fn confirm(q: &str) -> Result<bool> {
    eprint!("{q} [y/N] ");
    std::io::stderr().flush().ok();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(matches!(line.trim(), "y" | "Y" | "yes" | "Yes"))
}

fn macros_cmd(cmd: &MacrosCmd, path: &Path, store: &KeyStore) -> Result<()> {
    use hidcast_macros::{describe, soft_key_groups, soft_keys, validate, write_template};
    let source = |from_file: bool| {
        if from_file {
            format!("{}", path.display())
        } else {
            format!("built-in examples (no {}; create it with `hidcast macros init`)", path.display())
        }
    };
    match cmd {
        MacrosCmd::Init { force } => {
            write_template(path, *force)?;
            println!("Wrote example macros to {}. Edit it, then run `hidcast macros check`.", path.display());
        }
        MacrosCmd::SoftKeys => {
            for g in soft_key_groups() {
                println!("{g}:");
                for k in soft_keys().iter().filter(|k| k.group == *g) {
                    println!("  {:<18} --soft {:?}", k.label, k.chord);
                }
            }
        }
        MacrosCmd::List { receiver } => {
            let (set, from_file) = load_macros(path)?;
            println!("Macros from {}:", source(from_file));
            let list: Vec<_> = match receiver {
                Some(r) => set.for_target(&store.find(r)?.name),
                None => set.macros.iter().collect(),
            };
            if list.is_empty() {
                println!("  (none)");
            }
            for m in list {
                let slot = m.slot.map(|s| format!("[{s}]")).unwrap_or_else(|| "   ".into());
                let targets = m.targets.as_ref().map(|t| t.join(", ")).unwrap_or_else(|| "all receivers".into());
                println!(
                    "  {slot} {:<24} {} step(s), {targets}{}",
                    m.name,
                    m.steps.len(),
                    if m.confirm { ", asks first" } else { "" }
                );
            }
        }
        MacrosCmd::Show { name, receiver } => {
            let (set, from_file) = load_macros(path)?;
            let rx = receiver.as_deref().map(|r| store.find(r)).transpose()?;
            let m = set.find(name, rx.as_ref().map(|r| r.name.as_str()))?;
            println!("{} (from {})", m.name, source(from_file));
            if let Some(s) = m.slot {
                println!("  command layer: hotkey prefix, then {s}");
            }
            println!("  receivers: {}", m.targets.as_ref().map(|t| t.join(", ")).unwrap_or_else(|| "all".into()));
            println!("  confirm: {}", if m.confirm { "always asks before running" } else { "no" });
            println!("  sends:");
            for (i, line) in describe(m).iter().enumerate() {
                println!("    {:>2}. {line}", i + 1);
            }
            if let Some(r) = &rx {
                let l = effective_layout(r);
                match validate(m, l) {
                    Ok(()) => println!("  OK for {:?} (layout {l})", r.name),
                    Err(e) => bail!("not runnable on {:?}: {e}", r.name),
                }
            }
        }
        MacrosCmd::Check => {
            let (set, from_file) = load_macros(path)?;
            let receivers = store.list()?;
            println!("Checking {} macro(s) from {}", set.macros.len(), source(from_file));
            let mut problems = 0;
            for m in &set.macros {
                if let Some(t) = &m.targets {
                    for n in t.iter().filter(|n| !receivers.iter().any(|r| &r.name == *n)) {
                        println!("  warning: {:?} targets unknown receiver {n:?}", m.name);
                    }
                }
                let mut layouts: Vec<(String, hidcast_link::Layout)> = receivers
                    .iter()
                    .filter(|r| m.applies_to(&r.name))
                    .map(|r| (r.name.clone(), effective_layout(r)))
                    .collect();
                if layouts.is_empty() {
                    layouts.push(("(default)".into(), hidcast_link::Layout::default()));
                }
                for (rname, l) in layouts {
                    if let Err(e) = validate(m, l) {
                        problems += 1;
                        println!("  ERROR on {rname} ({l}): {e}");
                    }
                }
            }
            if problems > 0 {
                bail!("{problems} problem(s) found");
            }
            println!("All macros OK.");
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

    fn parse(args: &[&str]) -> Cli {
        Cli::try_parse_from(std::iter::once("hidcast").chain(args.iter().copied())).unwrap()
    }

    #[test]
    fn send_args_macro_soft_and_layout_default() {
        let Cmd::Send(a) = parse(&["send", "--macro", "Login"]).cmd else { panic!() };
        assert_eq!(a.macro_sel.as_deref(), Some("Login"));
        assert_eq!(a.base.layout, LAYOUT_FROM_RECEIVER);
        let Cmd::Send(a) = parse(&["send", "--soft", "Ctrl+Alt+Del", "--layout", "en-GB"]).cmd else { panic!() };
        assert_eq!(a.soft.as_deref(), Some("Ctrl+Alt+Del"));
        assert_eq!(a.base.layout, "en-GB");
        let Cmd::Send(a) = parse(&["send", "--text", "hi"]).cmd else { panic!() };
        assert_eq!(a.base.text.as_deref(), Some("hi"));
        for bad in [&["send"][..], &["send", "--macro", "1", "--text", "x"], &["send", "--soft", "Win", "--chord", "Win"]] {
            assert!(Cli::try_parse_from(std::iter::once("hidcast").chain(bad.iter().copied())).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn set_layout_and_send_layout_resolution() {
        let d = tmp("layout");
        let store = KeyStore::open(Some(d.clone()), Some(d.join("k.json"))).unwrap();
        store.add(0x42, &[9; 32], "bench-1", "nicenano").unwrap();
        let k = d.join("k.json");
        let base = |extra: &[&str]| {
            let mut v = vec!["--config-dir", d.to_str().unwrap(), "--keystore-file", k.to_str().unwrap()];
            v.extend_from_slice(extra);
            parse(&v)
        };
        let send = |extra: &[&str]| match base(extra).cmd {
            Cmd::Send(a) => send_layout(&a, &store).unwrap(),
            _ => panic!(),
        };
        assert_eq!(send(&["send", "--text", "x"]), hidcast_link::Layout::EnUs);
        run(base(&["receivers", "set-layout", "bench-1", "en-GB"])).unwrap();
        assert_eq!(send(&["send", "--text", "x"]), hidcast_link::Layout::EnGb);
        assert_eq!(send(&["send", "--text", "x", "--layout", "en-US"]), hidcast_link::Layout::EnUs);
        assert!(run(base(&["receivers", "set-layout", "bench-1", "de-DE"])).is_err());
        assert!(run(base(&["receivers", "list"])).is_ok());
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn macros_subcommands() {
        let d = tmp("macros");
        let k = d.join("k.json");
        let run_args = |extra: &[&str]| {
            let mut v = vec!["--config-dir", d.to_str().unwrap(), "--keystore-file", k.to_str().unwrap()];
            v.extend_from_slice(extra);
            run(parse(&v))
        };
        // No file: built-in examples.
        run_args(&["macros", "list"]).unwrap();
        run_args(&["macros", "show", "1"]).unwrap();
        run_args(&["macros", "init"]).unwrap();
        assert!(run_args(&["macros", "init"]).is_err(), "no overwrite without --force");
        run_args(&["macros", "init", "--force"]).unwrap();
        run_args(&["macros", "check"]).unwrap();
        run_args(&["macros", "soft-keys"]).unwrap();
        // A macro with £ is fine for an en-GB receiver, not for en-US.
        let store = KeyStore::open(Some(d.clone()), Some(k.clone())).unwrap();
        store.add(0x42, &[9; 32], "bench-1", "nicenano").unwrap();
        std::fs::write(d.join("macros.toml"), "[[macro]]\nname = \"pound\"\nsteps = [{ type = \"£5\" }]\n").unwrap();
        assert!(run_args(&["macros", "check"]).is_err());
        assert!(run_args(&["macros", "show", "pound", "--receiver", "bench-1"]).is_err());
        run_args(&["receivers", "set-layout", "bench-1", "uk"]).unwrap();
        run_args(&["macros", "check"]).unwrap();
        run_args(&["macros", "show", "pound", "--receiver", "bench-1"]).unwrap();
        assert!(run_args(&["macros", "show", "nope"]).is_err());
        // Syntax errors carry file:line:col.
        std::fs::write(d.join("macros.toml"), "[[macro]]\nname = \"x\"\nsteps = [{ chord = \"Ctrl+Nope\" }]\n").unwrap();
        let e = format!("{:#}", run_args(&["macros", "list"]).unwrap_err());
        assert!(e.contains("macros.toml:3:"), "{e}");
        std::fs::remove_dir_all(&d).ok();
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
