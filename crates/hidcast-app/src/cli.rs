//! Command-line interface. `main.rs` only parses and dispatches here so the
//! same operations can later back the GUI.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use clap::{Parser, Subcommand};
use hidcast_flash::detect;
use hidcast_flash::flash::{self, NordicDfuFlasher};
use hidcast_flash::mgmt::Receiver;
use hidcast_flash::{Activation, Flasher, Mode, Progress};
use hidcast_proto::board::{self, BoardProfile, Bootloader};
use hidcast_proto::keypage::KeyPage;
use hidcast_proto::usb::{Flavor, LfClock};

use crate::controller::local::{
    self, BootKey, BootloaderKind, BundledInfo, Conflict, Detected, Expect, FwInfo, NoBootloader, RestartError, default_receiver_name,
};
use crate::dongle::{self, Target, pick_target, wait_for_bootloader};
use crate::firmware;
use crate::store::{dev_id_hex, effective_layout, KeyStore, ReceiverMeta};

#[derive(Parser, Debug)]
#[command(name = "hidcast", version, about = "HIDCast: flash, provision and manage HIDCast receivers")]
pub struct Cli {
    /// Use this key file instead of the default one in the config directory
    /// (testing, CI, headless setups). Created owner-only (0600).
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
    /// Development: print the USB enumeration fingerprint the receiver
    /// plugged into this computer recorded (dev firmware only), to tune the
    /// target OS classifier.
    OsFingerprint(SelectArgs),
    /// Development: measure both clocks of the receiver plugged into this
    /// computer against this computer's clock (dev firmware only): the
    /// 32 MHz crystal the radio's frequency comes from (too far off and some
    /// computers can't hear the receiver at all), and the 32.768 kHz clock
    /// Bluetooth takes its timing from.
    ClockCheck {
        /// How long to measure for; longer is more precise.
        #[arg(long, default_value_t = 30)]
        seconds: u64,
        #[command(flatten)]
        sel: SelectArgs,
    },
    /// Reboot the receiver plugged into this computer into its bootloader
    /// (over USB on dev firmware, else over an authenticated Bluetooth session).
    Bootloader {
        #[command(flatten)]
        sel: SelectArgs,
        /// Skip the USB request and use the Bluetooth path directly.
        #[arg(long)]
        ble: bool,
    },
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
    /// Connect over BLE, print the receiver's live signal strength reports, disconnect (sends no input).
    LinkTest(crate::control::LinkTestArgs),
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
    /// Friendly name for the new receiver (default: "HIDCast", or
    /// "HIDCast 2", "HIDCast 3"… if that name is taken).
    #[arg(long, value_name = "FRIENDLY")]
    pub name: Option<String>,
    /// Firmware update only: keep the existing key page.
    #[arg(long)]
    pub update: bool,
    /// With a new key: write the whole image even when the receiver already
    /// runs this firmware (normally only its key page is rewritten then).
    #[arg(long, conflicts_with = "update")]
    pub full: bool,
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
    /// Set the target computer's OS (soft keys, macros):
    /// auto (what the receiver detects), windows, mac or linux.
    SetOs { receiver: String, os: String },
    /// Use a receiver that was set up on another computer from this one
    /// too, keeping its key: with that receiver in update mode on this
    /// computer's USB (press its button twice quickly), read its key and
    /// save it here. Afterwards run `hidcast flash --update`, or unplug it
    /// and plug it in again.
    Adopt {
        /// The name to save it under (default: HIDCast, HIDCast 2, …).
        #[arg(long)]
        name: Option<String>,
    },
    /// Add a receiver to HIDCast on a phone: shows a QR code for the phone
    /// to scan, then, once that is off the screen, the code to type there.
    /// Both together are as good as the receiver's key, for as long as it
    /// keeps that key.
    Share {
        /// The receiver, by name or dev_id prefix.
        receiver: String,
    },
    /// Save every known receiver, key and settings, to one
    /// password-protected backup file. Asks for the password.
    Export {
        /// The backup file to write (e.g. keys.hidcastkeys).
        file: PathBuf,
        /// Read the password from the first line of this file instead of
        /// asking for it.
        #[arg(long)]
        password_file: Option<PathBuf>,
    },
    /// Add the receivers of a backup file that this computer doesn't have
    /// yet. Receivers already known here are left as they are.
    Import {
        /// A backup file written by `receivers export` or the window.
        file: PathBuf,
        /// Read the password from the first line of this file instead of
        /// asking for it.
        #[arg(long)]
        password_file: Option<PathBuf>,
    },
}

/// A backup's password: the first line of `file`, or typed at the prompt
/// (twice when `confirm`, for a new backup).
fn backup_password(file: Option<&Path>, confirm: bool) -> Result<String> {
    if let Some(f) = file {
        let text = std::fs::read_to_string(f).with_context(|| format!("reading {}", f.display()))?;
        return Ok(text.lines().next().unwrap_or_default().to_owned());
    }
    let password = rpassword::prompt_password("Backup password: ")?;
    if confirm && rpassword::prompt_password("Again: ")? != password {
        bail!("the two passwords are different");
    }
    Ok(password)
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
        Cmd::OsFingerprint(ref s) => os_fingerprint(s),
        Cmd::ClockCheck { seconds, ref sel } => clock_check(sel, seconds),
        Cmd::Bootloader { ref sel, ble } => {
            let (_, t) = enter_bootloader(sel.serial.as_deref(), &open_store()?, None, ble)?;
            match t {
                Target::Uf2(d) => println!("Bootloader running: UF2 drive at {}.", d.root.display()),
                Target::Dfu(p) => println!("Bootloader running: Nordic DFU on {}.", p.port_name),
            }
            println!(
                "Note: while in the bootloader, the board's flash (including its key) is readable over USB.\n\
                 Flash it (`hidcast flash --update`) or unplug it before moving it back to the target PC."
            );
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
        Cmd::LinkTest(ref a) => crate::control::link_test(a, &open_store()?),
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
        // Update mode shows the board's flash, its key included. Only the
        // key's ID is printed.
        match dongle::boot_key(d) {
            BootKey::Id(id) => println!("    key:        {} (`hidcast receivers adopt` saves it on this computer)", dev_id_hex(id)),
            BootKey::Blank => println!("    key:        none"),
            BootKey::Unknown => {}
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
        println!("  To flash one, press its button twice quickly (no button: short RST to GND twice) so it mounts as a UF2 drive.");
    }
    Ok(())
}

fn flash_cmd(a: &FlashArgs, store: &KeyStore) -> Result<()> {
    let want = match &a.board {
        Some(n) => Some(board::by_name(n).ok_or_else(|| {
            let names: Vec<_> = board::ALL.iter().map(|b| b.name).collect();
            anyhow!("unknown board {n:?}; known boards: {}", names.join(", "))
        })?),
        None => None,
    };

    // The running receiver we came from (for update over DFU, a key-only
    // write, finding it again afterwards, and messages).
    let mut came: Option<CameFrom> = None;

    // Find what we're flashing. A dry run with --board needs no hardware.
    let target = if a.dry_run.is_some() && want.is_some() {
        None
    } else if a.dry_run.is_some() {
        // Nothing is written to a board, so any bootloader will do to tell
        // which board this is.
        Some(pick_target(want)?.ok_or_else(|| anyhow!("no board detected; pass --board NAME for a dry run"))?)
    } else if a.serial.is_some() {
        // --serial names a running receiver. A board that happens to sit in
        // its bootloader is not it.
        let (c, t) = enter_bootloader(a.serial.as_deref(), store, want, false)?;
        came = Some(c);
        Some(t)
    } else {
        match pick_target(want)? {
            Some(t) => {
                let running = dongle::running_serials().len();
                if running > 0 {
                    eprintln!(
                        "Note: flashing the board in bootloader mode. The {running} running receiver(s) also connected are \
                         left alone; pass --serial to flash one of those instead."
                    );
                }
                Some(t)
            }
            None => {
                // A running HIDCast receiver: ask it to enter its bootloader.
                let (c, t) = enter_bootloader(None, store, want, false)?;
                came = Some(c);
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
    let fw_flavor = firmware::flavor(&fw, &source, profile.name);
    match fw_flavor {
        Some(Flavor::Release) => eprintln!("Firmware flavor: release"),
        Some(Flavor::Dev) => eprintln!(
            "\n\
             ********************************************************************************\n\
             *  WARNING: this is a DEV firmware image.                                      *\n\
             *  Whatever it is plugged into can reboot it into the bootloader over USB and  *\n\
             *  read its key from there, and it has test helpers enabled.                   *\n\
             *  Never leave a dev build on a target PC. For deployment build a release one: *\n\
             *      FLAVOR=release ./firmware/build.sh {:<37}*\n\
             *  and flash it with --firmware firmware/dist/release/hidcast-<board>.bin      *\n\
             ********************************************************************************\n",
            profile.name
        ),
        None => eprintln!(
            "WARNING: can't tell whether this firmware is a dev or release build (no flavor marker or \
             .flavor file); treat it as dev and don't deploy it unless you built it with FLAVOR=release."
        ),
    }

    // Key handling.
    let is_dfu = matches!(profile.bootloader, Bootloader::NordicOpenDfu { .. });
    let (mode, new_key) = if a.update {
        if is_dfu {
            // Nordic DFU rewrites the whole app bank; re-send the known key.
            let id = came.as_ref().and_then(|c| c.dev_id).ok_or_else(|| {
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
        let k = KeyPage { dev_id, psk };
        // Already running this firmware: the key page alone (UF2 writes
        // only the blocks it gets). Nordic DFU needs the whole application.
        let image = BundledInfo { version: firmware::version(&source, profile.name), flavor: fw_flavor };
        let kind = if is_dfu { BootloaderKind::NordicDfu } else { BootloaderKind::Uf2 };
        if !a.full && local::key_only(came.as_ref().and_then(|c| c.fw.as_ref()), Some(&image), kind) {
            eprintln!(
                "The receiver already runs this firmware ({}): writing only the new key. Pass --full to rewrite the firmware too.",
                local::fw_text(image.version, image.flavor)
            );
            (Mode::KeyOnly(k), true)
        } else {
            (Mode::Provision(k), true)
        }
    };
    let family = a.family.unwrap_or_else(|| flash::default_family(profile));

    let friendly = |_: &KeyPage| -> Result<String> {
        match &a.name {
            Some(n) => Ok(n.clone()),
            None => Ok(default_receiver_name(store.list()?.iter().map(|r| r.name.as_str()))),
        }
    };

    if let Some(out) = &a.dry_run {
        let (bytes, what) = if is_dfu {
            (NordicDfuFlasher::dfu_payload(&fw, profile, &mode)?, "Nordic DFU application binary")
        } else {
            (flash::build_uf2(&fw, profile, &mode, Some(family))?, "UF2")
        };
        if mode.key().is_some() {
            write_secret_file(out, &bytes).with_context(|| format!("writing {}", out.display()))?;
        } else {
            std::fs::write(out, &bytes).with_context(|| format!("writing {}", out.display()))?;
        }
        println!("Dry run: wrote {what} ({} bytes) to {}", bytes.len(), out.display());
        if mode.key().is_some() {
            eprintln!(
                "WARNING: {} contains the receiver's key in plain text. Anyone who can read it can control \
                 the target PC. It was created readable by you only{}; delete it once flashed.",
                out.display(),
                if cfg!(unix) { " (mode 0600)" } else { "" }
            );
        }
        if !is_dfu {
            println!("  blocks: {}, familyID: {}", bytes.len() / hidcast_flash::uf2::BLOCK_SIZE, hex(family));
        }
        match &mode {
            Mode::Update => println!("  mode: update (key page not included)"),
            Mode::Provision(k) | Mode::KeyOnly(k) => {
                let what = if matches!(mode, Mode::KeyOnly(_)) { "key only" } else { "provision" };
                println!("  mode: {what}, dev_id {}, key page at {}", dev_id_hex(k.dev_id), hex(profile.key_page));
                if new_key && a.save_key {
                    let m = store.add(k.dev_id, &k.psk, &friendly(k)?, profile.name)?;
                    println!("  key saved as {:?} ({})", m.name, store.describe());
                } else if new_key {
                    println!("  key NOT saved (pass --save-key to keep it); this .uf2 would be useless to copy by hand");
                }
            }
        }
        return Ok(());
    }

    let target = target.ok_or_else(|| anyhow!("internal: no target"))?;

    // How to find this board again once it runs. The receivers running now
    // are not it (it is in its bootloader), so none of them will be taken
    // for it afterwards.
    let serial = came.as_ref().and_then(|c| c.serial.clone());
    let expect = Expect {
        dev_id: mode.key().map(|k| k.dev_id).or(came.as_ref().and_then(|c| c.dev_id)),
        bystanders: dongle::running_serials().into_iter().filter(|s| s.is_none() || *s != serial).collect(),
        serial,
    };

    // Save the key before writing, so a flashed board is never orphaned; roll
    // back if the flash fails before anything was sent.
    let saved = match (&mode, new_key) {
        (Mode::Provision(k) | Mode::KeyOnly(k), true) => Some(store.add(k.dev_id, &k.psk, &friendly(k)?, profile.name)?),
        _ => None,
    };
    let kept = |m: &ReceiverMeta| format!("The new key stays in the key store as {:?} (`hidcast receivers forget {}` removes it).", m.name, m.dev_id);

    // A flasher reports progress only once data goes to the board.
    let sent = std::cell::Cell::new(false);
    let mut progress = |p: Progress| {
        sent.set(true);
        match p {
            Progress::Writing { done, total } => eprint!("\r  writing {:>3}%", done * 100 / total.max(1)),
            Progress::BootloaderReset => eprintln!("\n  bootloader reset (expected)"),
            Progress::WaitingForDriveToVanish => eprintln!("\n  waiting for the bootloader to restart..."),
            Progress::Dfu(d) => eprint!("\r  DFU: {d:?}            "),
        }
    };

    let result = (|| -> Result<Activation> {
        match &target {
            Target::Uf2(drive) => eprintln!("Flashing via UF2 drive {} (familyID {})", drive.root.display(), hex(family)),
            Target::Dfu(port) => eprintln!("Flashing via Nordic DFU on {} (untested on hardware)", port.port_name),
        }
        let mut flasher: Box<dyn Flasher> = target.flasher(profile, Some(family))?;
        Ok(flasher.flash(&fw, &mode, &mut progress)?)
    })();
    let activation = match result {
        Ok(a) => a,
        Err(e) => {
            match &saved {
                // Part of the image may be on the board, the key included.
                Some(m) if sent.get() => eprintln!("\nThe write failed part-way, so the board may hold the new key. {}", kept(m)),
                Some(m) => {
                    if let Err(e2) = store.forget(&m.dev_id) {
                        eprintln!("warning: could not remove unused key {}: {e2:#}", m.dev_id);
                    }
                }
                None => {}
            }
            return Err(e.context("flashing failed"));
        }
    };
    match activation {
        Activation::Confirmed => eprintln!("Flash written."),
        Activation::Unconfirmed => eprintln!(
            "\nFlash written, but not confirmed: the bootloader's answer to the last step was lost (it restarts at that point)."
        ),
    }
    if let Some(m) = &saved {
        let what = if activation == Activation::Confirmed { "Provisioned receiver" } else { "Saved the key for receiver" };
        println!("{what} {:?}, dev_id {} (key in {})", m.name, m.dev_id, store.describe());
    }

    if a.no_wait {
        if activation == Activation::Unconfirmed {
            eprintln!("Not waiting for the receiver (--no-wait): check with `hidcast info` that it came up.");
        }
        return Ok(());
    }
    eprintln!("  waiting for the receiver to start...");
    let back = dongle::wait_running(&expect, Duration::from_secs(a.wait_secs)).map_err(|e| {
        let what = match e {
            RestartError::NotSeen => {
                let others = match expect.bystanders.len() {
                    0 => String::new(),
                    n => format!(" (the {n} other receiver(s) connected are not it)"),
                };
                format!(
                    "the board was flashed but did not show up as a HIDCast receiver within {}s{others}; \
                     if the firmware has no USB yet this is expected.",
                    a.wait_secs
                )
            }
            RestartError::Unreadable(e) => format!("the board was flashed and came back, but its DeviceInfo can't be read: {e}."),
            RestartError::Several => "the board was flashed, but more than one new receiver appeared, so it is unclear which one it is; \
                                      unplug the others and check with `hidcast info`."
                .to_string(),
        };
        match &saved {
            Some(m) => anyhow!("{what} {}", kept(m)),
            None => anyhow!(what),
        }
    })?;
    let info = &back.info;
    eprintln!("  receiver found (serial {})", back.serial.as_deref().unwrap_or("?"));
    println!(
        "Receiver running: fw {}.{}.{}, board {}, dev_id {}",
        info.version.0,
        info.version.1,
        info.version.2,
        info.board,
        info.dev_id.map(dev_id_hex).unwrap_or_else(|| "none (unprovisioned)".into())
    );
    if let Some(k) = mode.key()
        && info.dev_id != Some(k.dev_id)
    {
        let got = info.dev_id.map(dev_id_hex).unwrap_or_else(|| "none".into());
        let wrote = dev_id_hex(k.dev_id);
        if !back.certain {
            // Only "a receiver that was not there before": too little to
            // call the write failed, or to throw the key away on.
            let kept = saved.as_ref().map(|m| format!(" {}", kept(m))).unwrap_or_default();
            bail!(
                "a receiver appeared with dev_id {got}, not the {wrote} that was written. It may not be the board that was \
                 flashed; check with `hidcast info`.{kept}"
            );
        }
        // The very board that was written reports another ID, so the key
        // did not take and nothing needs it.
        let mut removed = String::new();
        if let Some(m) = &saved {
            match store.forget(&m.dev_id) {
                Ok(_) => removed = format!("; the unused key {:?} was removed from the key store again", m.name),
                Err(e) => eprintln!("warning: could not remove unused key {}: {e:#}", m.dev_id),
            }
        }
        bail!("the receiver came back with dev_id {got}, not {wrote}: the key page was not applied{removed}");
    }
    Ok(())
}

/// Write `bytes` to `path` readable by the owner only (Unix: mode 0600,
/// also when the file already existed). For files that hold a key.
fn write_secret_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        f.write_all(bytes)?;
        f.sync_all()
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, bytes)
    }
}

fn flavor_name(f: Option<Flavor>) -> &'static str {
    f.map(|f| f.name()).unwrap_or("unknown-flavor")
}

/// The running receiver a bootloader was reached from: how to find it again
/// (its USB serial), its key's ID and what it ran, each when readable.
struct CameFrom {
    serial: Option<String>,
    dev_id: Option<u64>,
    fw: Option<FwInfo>,
}

/// Put the receiver plugged into *this* computer's USB into its bootloader
/// and wait for it there. Returns what it was, and the bootloader.
///
/// Dev firmware accepts the USB vendor request. Release firmware refuses it
/// (otherwise the target PC could use it to read the key page), so then we
/// open an authenticated BLE session to the same receiver (its dev_id read
/// over USB, its key from the key store) and send the sealed
/// `EnterBootloader`. The receiver being on our USB is what makes that safe:
/// the bootloader mounts here, not on a target PC.
///
/// The bootloader returned is the receiver's own: one that appeared after
/// the request and says it is the receiver's board. Another board that could
/// be taken for it must not be connected.
fn enter_bootloader(
    serial: Option<&str>,
    store: &KeyStore,
    want: Option<&'static BoardProfile>,
    ble_only: bool,
) -> Result<(CameFrom, Target)> {
    // What is here before the receiver is asked to restart.
    let found = dongle::attached();
    let r = Receiver::open(serial).map_err(|e| match serial {
        Some(s) if found.iter().any(|d| matches!(d, Detected::Bootloader { .. })) => anyhow!(
            "can't open the running receiver with serial {s}: {e}. A board in bootloader mode is connected; \
             to flash that one, leave out --serial."
        ),
        Some(s) => anyhow!("can't open the running receiver with serial {s}: {e}"),
        None => crate::dongle::no_board_error(e),
    })?;
    let info = r.get_info().ok();
    let dev_id = info.as_ref().and_then(|i| i.dev_id);
    let came = CameFrom { serial: r.serial_number.clone(), dev_id, fw: info.as_ref().map(crate::dongle::fw_info) };
    // The board its bootloader must say it is.
    let board = match (want, info.as_ref().and_then(|i| board::by_name(&i.board))) {
        (Some(w), Some(b)) if w.name != b.name => bail!("--board {} given, but the receiver says it is a {}", w.name, b.name),
        (Some(w), _) => Some(w.name),
        (None, b) => b.map(|b| b.name),
    };
    let me = Detected::Running { serial: came.serial.clone(), info: Err("not read".into()) };
    match local::conflict(&found, &me, board) {
        Some(Conflict::OtherBootloader { location }) => bail!(
            "a board in bootloader mode is already connected ({location}); unplug it first, so the receiver's own \
             bootloader can't be mistaken for it"
        ),
        Some(Conflict::SameSerial) => bail!("more than one running receiver is connected and they can't be told apart; unplug the others"),
        None => {}
    }
    let wait = || {
        wait_for_bootloader(&me, board, &found, Duration::from_secs(15)).map_err(|e| match e {
            NoBootloader::NotYet => anyhow!("the receiver did not reappear in bootloader mode within 15s; press its button twice quickly instead"),
            NoBootloader::Other { location } => anyhow!(
                "a board in bootloader mode appeared at {location}, but it does not identify itself as {}, so it was left \
                 alone. If you are sure it is the receiver, flash it as it is now: `hidcast flash --board NAME`.",
                board.map(|b| format!("a {b}")).unwrap_or_else(|| "a known board".into())
            ),
            NoBootloader::Several => anyhow!("more than one board entered bootloader mode at once; unplug all but the receiver"),
            NoBootloader::Unsure => anyhow!(
                "another receiver disconnected at the same moment, so it is not certain which board is in bootloader mode; \
                 nothing was written. Unplug the others and run this again."
            ),
        })
    };
    match &info {
        Some(i) => eprintln!(
            "Found running receiver (board {}, {} firmware); asking it to enter the bootloader...",
            i.board,
            flavor_name(i.flavor)
        ),
        None => eprintln!("Found running receiver; asking it to enter the bootloader..."),
    }
    let usb = if ble_only { Err(hidcast_flash::Error::Refused("ENTER_BOOTLOADER")) } else { r.enter_bootloader() };
    match usb {
        Ok(()) => {
            eprintln!("  accepted over USB (dev firmware).");
            drop(r);
            return Ok((came, wait()?));
        }
        Err(hidcast_flash::Error::Refused(_)) if ble_only => eprintln!("  --ble: skipping the USB request."),
        Err(hidcast_flash::Error::Refused(_)) => {
            eprintln!("  refused over USB, as release firmware should (the target PC must not reach the bootloader).")
        }
        Err(e) => eprintln!("  USB request failed: {e}"),
    }
    drop(r);
    let id = dev_id.ok_or_else(|| {
        anyhow!("the receiver has no key (or its dev_id couldn't be read), so it can't be asked over Bluetooth; press its button twice quickly instead")
    })?;
    let psk = store.psk(id)?.ok_or_else(|| {
        anyhow!(
            "receiver {} is not in the key store ({}), so it can't be asked over Bluetooth; press its button twice quickly instead",
            dev_id_hex(id),
            store.describe()
        )
    })?;
    eprintln!(
        "  asking over Bluetooth instead: authenticated session to receiver {} (plugged into this computer)...",
        dev_id_hex(id)
    );
    match ble_enter_bootloader(id, psk) {
        Ok(()) => eprintln!("  receiver acknowledged; waiting for its bootloader..."),
        // The ack may be lost if the receiver reset first: look anyway.
        Err(e) => eprintln!("  {e:#}; checking whether it reached the bootloader anyway..."),
    }
    let t = wait()?;
    Ok((came, t))
}

/// Connect over BLE, send the sealed EnterBootloader, wait for the ack
/// (the same path the window uses).
fn ble_enter_bootloader(dev_id: u64, psk: hidcast_proto::crypto::Psk) -> Result<()> {
    use hidcast_link::{LinkConfig, ble::BleConnector};
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().context("starting tokio")?;
    rt.block_on(async {
        let connector = BleConnector::new(dev_id, psk).await.map_err(|e| anyhow!("Bluetooth: {e}"))?;
        crate::controller::local::enter_bootloader_over_link(Box::new(connector), LinkConfig::new(dev_id, psk), |m| {
            eprintln!("  {m}")
        })
        .await
        .map_err(|e| anyhow!(e))
    })
}

/// "Windows (detected)", "Linux (set; detected Windows)".
fn target_os_line(detected: Option<hidcast_proto::os_detect::TargetOs>, set: Option<hidcast_proto::os_detect::TargetOs>) -> String {
    use crate::controller::target::os_name;
    let det = match detected {
        None => "not reported (firmware too old)".to_string(),
        Some(hidcast_proto::os_detect::TargetOs::Unknown) => "unknown (no pattern matched yet)".to_string(),
        Some(o) => format!("{} (detected)", os_name(o)),
    };
    match set {
        Some(o) => format!("{} (set with `receivers set-os`; detected: {det})", os_name(o)),
        None => det,
    }
}

fn os_fingerprint(s: &SelectArgs) -> Result<()> {
    use hidcast_proto::os_detect::classify;
    let r = Receiver::open(s.serial.as_deref())?;
    let fp = match r.get_os_fingerprint() {
        Err(hidcast_flash::Error::Refused(_)) => {
            bail!("the receiver refused: only dev firmware serves the fingerprint (`./firmware/build.sh` without --release)")
        }
        other => other.context("reading the OS fingerprint")?,
    };
    println!("verdict:      {:?} (QMK running guess: {:?})", classify(&fp), fp.qmk_guess());
    println!("enumeration:  {} SETUPs, {} merged bus resets, configured: {}", fp.setups, fp.resets, fp.configured);
    println!("strings:      {} requests (wLength 0x02 x{}, 0x04 x{}, 0xFF x{}), last wLength {}", fp.str_reqs, fp.str_02, fp.str_04, fp.str_ff, fp.str_last_len);
    println!("MS OS:        2.0 set x{}, 1.0 string x{}, BOS x{}", fp.msos2, fp.msos1, fp.bos_reqs);
    let len = |v: Option<u16>| v.map(|l| l.to_string()).unwrap_or_else(|| "-".into());
    println!("device desc:  x{} (first wLength {})", fp.dev_desc_reqs, len(fp.first_dev_desc_len));
    println!("config desc:  x{} (first wLength {}), qualifier x{}", fp.config_reqs, len(fp.first_config_len), fp.qualifier_reqs);
    println!("HID report:   x{} (first wLength {})", fp.report_desc_reqs, len(fp.first_report_desc_len));
    println!("other:        GET_STATUS x{}, SET_ADDRESS x{}, SET_IDLE x{}", fp.get_status, fp.set_address, fp.set_idle);
    println!("protocol:     boot {}, report {}", fp.boot_protocol, fp.report_protocol);
    println!("first {} SETUPs (bmRequestType bRequest wValue wLength):", fp.first.len());
    for (i, rec) in fp.first.iter().enumerate() {
        if rec.is_reset() {
            println!("  {i:>2}  -- bus reset --");
        } else {
            println!("  {i:>2}  {:02x} {:02x} {:04x} {:>4}", rec.request_type, rec.request, rec.value, rec.length);
        }
    }
    Ok(())
}

/// Read the receiver's two clock counters for `seconds` and compare their
/// rates with this computer's clocks and with each other.
fn clock_check(s: &SelectArgs, seconds: u64) -> Result<()> {
    use hidcast_flash::mgmt::{counter_seconds, rate_error_ppm};
    use hidcast_proto::usb::{ClockSample, BLE_MAX_CARRIER_OFFSET_KHZ, BLE_MID_CARRIER_MHZ, LF_COUNTER_BITS, LF_HZ};
    use std::time::{Instant, SystemTime};

    let r = Receiver::open(s.serial.as_deref())?;
    let span = Duration::from_secs(seconds.max(5));
    eprintln!("Measuring the receiver's clocks for {} s...", span.as_secs());
    // (monotonic seconds, wall-clock seconds, request round trip, sample).
    let mut raw: Vec<(f64, f64, f64, ClockSample)> = Vec::new();
    let (start, wall_start) = (Instant::now(), SystemTime::now());
    while start.elapsed() < span {
        let (before, wall_before) = (Instant::now(), SystemTime::now());
        let c = match r.get_clock_sample() {
            Err(hidcast_flash::Error::Refused(_)) => bail!(
                "the receiver refused: its firmware has no clock check (dev firmware built from this version does: \
                 `./firmware/build.sh`, then `hidcast flash --update`)"
            ),
            other => other.context("reading the receiver's counters")?,
        };
        let rtt = before.elapsed().as_secs_f64();
        // The receiver samples somewhere inside the request: use its middle.
        let mono = before.duration_since(start).as_secs_f64() + rtt / 2.0;
        let wall = wall_before.duration_since(wall_start).map(|d| d.as_secs_f64()).unwrap_or(f64::NAN) + rtt / 2.0;
        raw.push((mono, wall, rtt, c));
        std::thread::sleep(Duration::from_millis(100));
    }
    // Requests that took unusually long have the least certain timing.
    let mut rtts: Vec<f64> = raw.iter().map(|x| x.2).collect();
    rtts.sort_by(f64::total_cmp);
    let limit = rtts[rtts.len() / 2] * 2.0;
    raw.retain(|x| x.2 <= limit);
    println!("readings:        {} over {:.0} s", raw.len(), span.as_secs_f64());
    println!("note:            a computer's own clock is typically within about ±20 ppm");

    // Each clock's seconds since the first reading, against the host's.
    let hf = counter_seconds(raw.iter().map(|x| x.3.micros), 1e6, 32);
    let against = |dev: &[f64], wall: bool| {
        let pts: Vec<(f64, f64)> =
            raw.iter().zip(dev).map(|(x, d)| (if wall { x.1 } else { x.0 }, *d)).filter(|p| p.0.is_finite()).collect();
        rate_error_ppm(&pts)
    };

    // The 32 MHz crystal: the radio's frequency.
    let on_crystal = raw.iter().all(|x| x.3.crystal);
    let ppm = against(&hf, false).ok_or_else(|| anyhow!("not enough readings"))?;
    let khz = ppm * BLE_MID_CARRIER_MHZ / 1000.0;
    println!();
    println!("Radio frequency clock (sets the frequency the radio transmits on)");
    println!("  source:        {}", if on_crystal { "32 MHz crystal" } else { "NOT the crystal (internal RC oscillator)" });
    println!("  error:         {ppm:+.0} ppm against this computer's clock");
    if let Some(w) = against(&hf, true) {
        println!("                 {w:+.0} ppm against its network-synchronised time");
    }
    println!("  radio offset:  about {khz:+.0} kHz at 2.44 GHz (Bluetooth LE allows ±{BLE_MAX_CARRIER_OFFSET_KHZ:.0} kHz)");
    let verdict = if !on_crystal {
        "the radio is not running from the crystal: firmware fault"
    } else if khz.abs() > BLE_MAX_CARRIER_OFFSET_KHZ {
        "OUT OF TOLERANCE: this board's crystal puts the radio outside the Bluetooth LE limit"
    } else if khz.abs() > BLE_MAX_CARRIER_OFFSET_KHZ - 50.0 {
        "marginal: close to the Bluetooth LE limit; repeat on another computer to be sure"
    } else {
        "within tolerance: the crystal is not the problem"
    };
    println!("  verdict:       {verdict}");

    // The low-frequency clock: when Bluetooth's radio events happen.
    println!();
    println!("Timing clock (sets when Bluetooth transmits and listens)");
    if raw.iter().any(|x| x.3.lf.is_none()) {
        println!("  not reported: this firmware is too old (update it to measure this clock)");
        return Ok(());
    }
    let lf_samples: Vec<_> = raw.iter().filter_map(|x| x.3.lf).collect();
    let lf_crystal = lf_samples.iter().all(|l| l.crystal);
    // What the firmware tells the other side to expect (see firmware `ble::lfclk_cfg`).
    let declared = if lf_crystal { 50.0 } else { 500.0 };
    let lf = counter_seconds(lf_samples.iter().map(|l| l.ticks), LF_HZ, LF_COUNTER_BITS);
    let lf_ppm = against(&lf, false).ok_or_else(|| anyhow!("not enough readings"))?;
    println!("  source:        {}", if lf_crystal { "32.768 kHz crystal" } else { "internal RC oscillator (no crystal in use)" });
    println!("  error:         {lf_ppm:+.0} ppm against this computer's clock (the firmware promises ±{declared:.0} ppm)");
    if let Some(w) = against(&lf, true) {
        println!("                 {w:+.0} ppm against its network-synchronised time");
    }
    let verdict = if lf_ppm.abs() > declared + 20.0 {
        "OUT OF TOLERANCE: worse than the firmware promises"
    } else if lf_ppm.abs() > declared - 20.0 {
        "marginal: close to what the firmware promises; repeat on another computer to be sure"
    } else {
        "within tolerance"
    };
    println!("  verdict:       {verdict}");

    // The two clocks against each other, measured on the board: this
    // computer's clock and USB timing play no part.
    let pts: Vec<(f64, f64)> = lf.iter().copied().zip(hf.iter().copied()).collect();
    if let Some(rel) = rate_error_ppm(&pts) {
        println!();
        println!("Cross-check:     the radio frequency clock runs {rel:+.0} ppm against the timing clock");
        println!("                 (compared on the receiver itself, so this computer's clock plays no part)");
    }
    Ok(())
}

fn info(s: &SelectArgs, store: &KeyStore) -> Result<()> {
    let r = Receiver::open(s.serial.as_deref())?;
    let i = r.get_info()?;
    println!("serial:   {}", r.serial_number.as_deref().unwrap_or("?"));
    println!("proto:    {}", i.proto);
    println!("firmware: {}.{}.{}", i.fw_version.0, i.fw_version.1, i.fw_version.2);
    println!("board:    {}", i.board);
    match i.flavor {
        Some(Flavor::Release) => println!("flavor:   release"),
        Some(Flavor::Dev) => println!(
            "flavor:   dev  (WARNING: the bootloader and key are reachable over USB; don't deploy this build)"
        ),
        None => println!("flavor:   unknown (firmware too old to report it)"),
    }
    match (i.lf_clock, i.lf_crystal_ppm) {
        (Some(LfClock::Crystal), Some(ppm)) => println!(
            "clock:    {} (checked at boot: {ppm:+} ppm against the 32 MHz crystal)",
            LfClock::Crystal.name()
        ),
        (Some(LfClock::Rc), Some(ppm)) => println!(
            "clock:    {} (the 32.768 kHz crystal ran {ppm:+} ppm off the 32 MHz crystal at boot, beyond ±{} ppm)",
            LfClock::Rc.name(),
            hidcast_proto::usb::LF_CRYSTAL_MAX_PPM
        ),
        (Some(LfClock::Rc), None) => println!("clock:    {} (no 32.768 kHz crystal found)", LfClock::Rc.name()),
        (Some(c), None) => println!("clock:    {}", c.name()),
        (None, _) => println!("clock:    unknown (firmware too old to report it; it uses the internal RC oscillator)"),
    }
    println!(
        "reset:    {} (RESETREAS 0x{:08x}{})",
        i.last_reset.describe(),
        i.last_reset.resetreas,
        if i.last_reset.panic { ", panic marker" } else { "" }
    );
    let meta = i.dev_id.and_then(|id| store.find_by_dev_id(id).ok().flatten());
    match i.dev_id {
        Some(id) => {
            println!("dev_id:   {} ({})", dev_id_hex(id), meta.as_ref().map(|m| m.name.as_str()).unwrap_or("not in key store"));
        }
        None => println!("dev_id:   none (unprovisioned)"),
    }
    // The OS of whatever this receiver is plugged into: here, this computer.
    println!("Target OS: {}", target_os_line(i.target_os, meta.as_ref().and_then(crate::store::os_override)));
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
                let os = crate::store::os_override(&r).map(crate::controller::target::os_name).unwrap_or("auto");
                println!(
                    "{}  {:<20} {:<10} layout {:<10} os {:<8} created {}",
                    r.dev_id,
                    r.name,
                    r.board,
                    effective_layout(&r).name(),
                    os,
                    r.created
                );
            }
        }
        ReceiversCmd::Rename { receiver, new_name } => {
            let r = store.rename(receiver, new_name)?;
            println!("Renamed {} to {:?}", r.dev_id, r.name);
        }
        ReceiversCmd::Export { file, password_file } => {
            let password = backup_password(password_file.as_deref(), true)?;
            let n = crate::backup::export_to(store, file, &password)?;
            println!("Saved {n} receiver(s) to {}.", file.display());
            println!("Anyone with this file and its password can control those computers, until each receiver is given a new key.");
        }
        ReceiversCmd::Adopt { name } => {
            let Some(Target::Uf2(drive)) = pick_target(None)? else {
                bail!("no receiver in update mode found. Plug it into this computer and press its button twice quickly, then retry.");
            };
            let profile = drive.profile.ok_or_else(|| anyhow!("the board in update mode is not one HIDCast knows"))?;
            let k = flash::read_key_page(&drive.root, profile)?
                .ok_or_else(|| anyhow!("the board in update mode has no HIDCast key. Set it up with `hidcast flash`."))?;
            match store.psk(k.dev_id)? {
                Some(have) if have == k.psk => println!("The key of receiver {} is already saved on this computer.", dev_id_hex(k.dev_id)),
                Some(_) => bail!(
                    "this computer has another key saved for receiver {0}. Remove it first (`hidcast receivers forget {0}`), then retry.",
                    dev_id_hex(k.dev_id)
                ),
                None => {
                    let name = match name {
                        Some(n) => n.clone(),
                        None => default_receiver_name(store.list()?.iter().map(|r| r.name.as_str())),
                    };
                    let m = store.add(k.dev_id, &k.psk, &name, profile.name)?;
                    println!("Saved the key of receiver {} as {:?} (key in {}).", m.dev_id, m.name, store.describe());
                    println!("The computers that already use this receiver keep working.");
                }
            }
            println!("It is still in update mode: run `hidcast flash --update`, or unplug it and plug it in again.");
        }
        ReceiversCmd::Share { receiver } => share(store, receiver)?,
        ReceiversCmd::Import { file, password_file } => {
            let password = backup_password(password_file.as_deref(), false)?;
            println!("{}", crate::backup::import_from(store, file, &password)?.sentence());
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
        ReceiversCmd::SetOs { receiver, os } => {
            use crate::controller::target::{OVERRIDE_CHOICES, os_name, parse_override};
            let o = parse_override(os)
                .filter(|o| OVERRIDE_CHOICES.contains(o))
                .ok_or_else(|| anyhow!("unknown OS {os:?}: use auto, windows, mac or linux"))?;
            let r = store.set_target_os(receiver, o)?;
            match o {
                Some(o) => println!("{:?}: the target computer runs {} (not detected)", r.name, os_name(o)),
                None => println!("{:?}: the target computer's OS is detected automatically", r.name),
            }
        }
    }
    Ok(())
}

/// `receivers share`: the QR code, then the code, never both on screen.
fn share(store: &KeyStore, receiver: &str) -> Result<()> {
    use std::io::IsTerminal as _;
    /// Clear the screen and what scrolled off it.
    const CLEAR: &str = "\x1b[H\x1b[2J\x1b[3J";
    let meta = store.find(receiver)?;
    let dev_id = meta.dev_id()?;
    let psk = store.psk(dev_id)?.ok_or_else(|| anyhow!("no key for receiver {:?} in {}", meta.name, store.describe()))?;
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        bail!("`receivers share` shows a QR code and then a code on the screen: run it in a terminal");
    }
    let invite = hidcast_core::pairing::create_invite(dev_id, &psk, &meta.name)?;
    let qr = crate::qr::Qr::new(&invite.qr_text).map_err(|e| anyhow!("could not make the QR code: {e}"))?;
    let enter = || -> Result<()> {
        std::io::stdin().read_line(&mut String::new())?;
        Ok(())
    };
    let mut out = anstream::stdout();
    writeln!(out, "Pair a phone with {:?}\n", meta.name)?;
    writeln!(out, "{}\n", crate::controller::copy::pair_warning(&meta.name))?;
    writeln!(out, "{}", qr.terminal())?;
    writeln!(out, "{}", crate::controller::copy::PAIR_SCAN)?;
    write!(out, "Press Enter when the phone has scanned it: the QR code goes and the code shows. ")?;
    out.flush()?;
    enter()?;
    write!(out, "{CLEAR}")?;
    writeln!(out, "Code for {:?}:  {}\n", meta.name, invite.code)?;
    write!(out, "Type it on the phone. Press Enter when it is in: the code goes too. ")?;
    out.flush()?;
    enter()?;
    write!(out, "{CLEAR}")?;
    out.flush()?;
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
        let (link, events) = hidcast_link::Link::spawn(connector, cfg, None);
        let seen = crate::control::spawn_event_logger(&rt, events);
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
        r.map_err(|e| crate::control::send_error(e, &seen))
    })
}

fn confirm(q: &str) -> Result<bool> {
    eprint!("{q} [y/N] ");
    std::io::stderr().flush().ok();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(matches!(line.trim(), "y" | "Y" | "yes" | "Yes"))
}

/// A macro's `os = [...]` as "Windows, Linux", if limited.
fn os_list(m: &hidcast_macros::Macro) -> Option<String> {
    m.os.as_ref().map(|l| l.iter().map(|o| crate::controller::target::os_name(*o)).collect::<Vec<_>>().join(", "))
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
            use hidcast_macros::TargetOs;
            for (title, os) in [
                ("Windows (and unknown targets)", TargetOs::Windows),
                ("Mac", TargetOs::MacOs),
                ("Linux", TargetOs::Linux),
                ("BIOS / UEFI", TargetOs::Bios),
            ] {
                println!("== {title} ==");
                let keys = soft_keys(os);
                for g in soft_key_groups(os) {
                    println!("{g}:");
                    for k in keys.iter().filter(|k| k.group == *g) {
                        let hint = if k.hint.is_empty() { String::new() } else { format!("  ({})", k.hint) };
                        println!("  {:<18} --soft {:?}{hint}", k.label, k.chord);
                    }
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
                    "  {slot} {:<24} {} step(s), {targets}{}{}",
                    m.name,
                    m.steps.len(),
                    os_list(m).map(|o| format!(", {o} only")).unwrap_or_default(),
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
            println!("  target OS: {}", os_list(m).unwrap_or_else(|| "any".into()));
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

        // Target OS.
        let meta = || store.find("bench-1").unwrap();
        run(base(&["receivers", "set-os", "bench-1", "mac"])).unwrap();
        assert_eq!(crate::store::os_override(&meta()), Some(hidcast_proto::os_detect::TargetOs::MacOs));
        run(base(&["receivers", "set-os", "bench-1", "auto"])).unwrap();
        assert_eq!(meta().target_os_override, None);
        assert!(run(base(&["receivers", "set-os", "bench-1", "bios"])).is_err(), "detected only, not settable");
        assert!(run(base(&["receivers", "set-os", "bench-1", "beos"])).is_err());
        assert_eq!(meta().layout.as_deref(), Some("en-GB"), "other settings kept");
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
