//! Running as a desktop app: preferences and the usage history on disk,
//! "Open HIDCast at login", the log folder and file logger, a single
//! instance, and whether this is an installed app.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::controller::usage::Usage;
use crate::controller::{AppStore, Prefs};
use crate::store::Settings;

const USAGE_FILE: &str = "usage.toml";

// ------------------------------------------------------------ preferences ---

/// `settings.toml` (hotkey, sounds, both Shift keys), `usage.toml`, and the login item.
pub struct DesktopApp {
    pub config_dir: PathBuf,
}

impl AppStore for DesktopApp {
    fn load_prefs(&self) -> Prefs {
        match Settings::load(&self.config_dir) {
            Ok(s) => Prefs { hotkey: s.hotkey, sounds: s.sounds, both_shifts: s.both_shifts_release },
            Err(e) => {
                log::warn!("{e:#}");
                Prefs::default()
            }
        }
    }
    fn save_prefs(&self, p: &Prefs) -> Result<(), String> {
        // Read-modify-write: keep the other settings (where keys are kept).
        let mut s = Settings::load(&self.config_dir).map_err(|e| format!("{e:#}"))?;
        s.hotkey = p.hotkey.clone();
        s.sounds = p.sounds;
        s.both_shifts_release = p.both_shifts;
        s.save(&self.config_dir).map_err(|e| format!("{e:#}"))
    }
    fn load_usage(&self) -> Usage {
        let p = self.config_dir.join(USAGE_FILE);
        match std::fs::read_to_string(&p) {
            Ok(t) => toml::from_str(&t).unwrap_or_else(|e| {
                log::warn!("{}: {e}; starting a new key history", p.display());
                Usage::default()
            }),
            Err(_) => Usage::default(),
        }
    }
    fn save_usage(&self, u: &Usage) -> Result<(), String> {
        let text = toml::to_string(u).map_err(|e| e.to_string())?;
        write_atomic(&self.config_dir.join(USAGE_FILE), text.as_bytes()).map_err(|e| e.to_string())
    }
    fn launch_at_login(&self) -> Option<bool> {
        login::enabled()
    }
    fn set_launch_at_login(&self, on: bool) -> Result<(), String> {
        login::set(on)
    }
}

fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("tmp");
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    std::fs::rename(tmp, path)
}

/// Running from an installed app bundle (macOS `HIDCast.app`), or, on
/// other systems, not from a terminal session's `cargo run`.
pub fn packaged() -> bool {
    let exe = std::env::current_exe().unwrap_or_default();
    if cfg!(target_os = "macos") {
        bundle_path(&exe).is_some()
    } else {
        !exe.components().any(|c| c.as_os_str() == "target")
    }
}

/// `…/HIDCast.app` for an executable inside an app bundle.
pub fn bundle_path(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let app = contents.parent()?;
    (macos.file_name()? == "MacOS" && contents.file_name()? == "Contents" && app.extension()? == "app").then(|| app.to_path_buf())
}

// ------------------------------------------------------------- login item ---

mod login {
    #[cfg(target_os = "macos")]
    pub use mac::{enabled, set};
    #[cfg(windows)]
    pub use win::{enabled, set};
    #[cfg(all(unix, not(target_os = "macos")))]
    pub use xdg::{enabled, set};

    fn exe() -> Result<std::path::PathBuf, String> {
        std::env::current_exe().map_err(|e| format!("can't find HIDCast's own program file: {e}"))
    }

    /// macOS: `SMAppService.mainApp` (macOS 13+, from the app bundle);
    /// otherwise a LaunchAgent in `~/Library/LaunchAgents`.
    #[cfg(target_os = "macos")]
    mod mac {
        use objc2_service_management::{SMAppService, SMAppServiceStatus};

        const LABEL: &str = "dev.ignito.hidcast.login";

        fn service() -> Option<objc2::rc::Retained<SMAppService>> {
            // Only from the bundle, and only where the class exists (13+).
            let exe = std::env::current_exe().ok()?;
            super::super::bundle_path(&exe)?;
            objc2::runtime::AnyClass::get(c"SMAppService")?;
            Some(unsafe { SMAppService::mainAppService() })
        }

        fn agent_path() -> Option<std::path::PathBuf> {
            directories::BaseDirs::new().map(|b| b.home_dir().join("Library/LaunchAgents").join(format!("{LABEL}.plist")))
        }

        pub fn enabled() -> Option<bool> {
            let agent = agent_path().is_some_and(|p| p.exists());
            match service() {
                Some(s) => Some(agent || unsafe { s.status() } == SMAppServiceStatus::Enabled),
                None => agent_path().map(|_| agent),
            }
        }

        pub fn set(on: bool) -> Result<(), String> {
            if let Some(s) = service() {
                let r = unsafe { if on { s.registerAndReturnError() } else { s.unregisterAndReturnError() } };
                match r {
                    Ok(()) => {
                        if !on {
                            remove_agent()?;
                        }
                        return Ok(());
                    }
                    // Not signed for it, or an older system: a LaunchAgent works too.
                    Err(e) if on => log::warn!("SMAppService: {}; using a LaunchAgent", e.localizedDescription()),
                    Err(_) => {}
                }
            }
            if on { write_agent() } else { remove_agent() }
        }

        fn write_agent() -> Result<(), String> {
            let p = agent_path().ok_or("no home folder")?;
            let exe = super::exe()?;
            let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
            let plist = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n  <key>Label</key><string>{LABEL}</string>\n  <key>ProgramArguments</key><array><string>{}</string></array>\n  <key>RunAtLoad</key><true/>\n  <key>ProcessType</key><string>Interactive</string>\n</dict>\n</plist>\n",
                esc(&exe.display().to_string())
            );
            super::super::write_atomic(&p, plist.as_bytes()).map_err(|e| format!("{}: {e}", p.display()))
        }

        fn remove_agent() -> Result<(), String> {
            match agent_path() {
                Some(p) if p.exists() => std::fs::remove_file(&p).map_err(|e| format!("{}: {e}", p.display())),
                _ => Ok(()),
            }
        }
    }

    /// Windows: `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
    #[cfg(windows)]
    mod win {
        use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW};
        use windows::core::w;

        const RUN: windows::core::PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
        const NAME: windows::core::PCWSTR = w!("HIDCast");

        pub fn enabled() -> Option<bool> {
            let mut len = 0u32;
            let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN, NAME, RRF_RT_REG_SZ, None, None, Some(&mut len)) };
            Some(r.is_ok())
        }

        pub fn set(on: bool) -> Result<(), String> {
            if on {
                let cmd = format!("\"{}\"", super::exe()?.display());
                let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
                let r = unsafe {
                    RegSetKeyValueW(HKEY_CURRENT_USER, RUN, NAME, REG_SZ.0, Some(wide.as_ptr().cast()), (wide.len() * 2) as u32)
                };
                r.ok().map_err(|e| e.to_string())
            } else {
                let r = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, NAME) };
                if r.is_ok() || r == windows::Win32::Foundation::ERROR_FILE_NOT_FOUND {
                    Ok(())
                } else {
                    Err(r.to_hresult().message().to_string())
                }
            }
        }
    }

    /// Linux and other Unix desktops: `~/.config/autostart/hidcast.desktop`.
    #[cfg(all(unix, not(target_os = "macos")))]
    mod xdg {
        fn path() -> Option<std::path::PathBuf> {
            directories::BaseDirs::new().map(|b| b.config_dir().join("autostart/hidcast.desktop"))
        }
        pub fn enabled() -> Option<bool> {
            path().map(|p| p.exists())
        }
        pub fn set(on: bool) -> Result<(), String> {
            let p = path().ok_or("no home folder")?;
            if on {
                let exe = super::exe()?;
                let text = format!(
                    "[Desktop Entry]\nType=Application\nName=HIDCast\nExec=\"{}\"\nIcon=hidcast\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
                    exe.display()
                );
                super::super::write_atomic(&p, text.as_bytes()).map_err(|e| format!("{}: {e}", p.display()))
            } else if p.exists() {
                std::fs::remove_file(&p).map_err(|e| format!("{}: {e}", p.display()))
            } else {
                Ok(())
            }
        }
    }
}

// ---------------------------------------------------------------- logging ---

/// Where the app writes its log: `~/Library/Logs/HIDCast` (macOS),
/// `%LOCALAPPDATA%\HIDCast\logs` (Windows), `$XDG_STATE_HOME/hidcast`
/// (Linux, default `~/.local/state/hidcast`).
pub fn log_dir() -> Option<PathBuf> {
    let b = directories::BaseDirs::new()?;
    Some(if cfg!(target_os = "macos") {
        b.home_dir().join("Library/Logs/HIDCast")
    } else if cfg!(windows) {
        b.data_local_dir().join("HIDCast").join("logs")
    } else {
        b.state_dir().map(Path::to_path_buf).unwrap_or_else(|| b.home_dir().join(".local/state")).join("hidcast")
    })
}

const LOG_NAME: &str = "hidcast.log";
/// Rotate when the log reaches this size; keep [`LOG_KEEP`] old ones.
const LOG_MAX: u64 = 2 * 1024 * 1024;
const LOG_KEEP: usize = 3;

/// A size-rotated log file: `hidcast.log`, `hidcast.1.log` … `hidcast.3.log`.
struct FileLog {
    dir: PathBuf,
    level: log::LevelFilter,
    file: Mutex<Option<(std::fs::File, u64)>>,
}

fn rotate(dir: &Path) {
    let n = |i: usize| if i == 0 { dir.join(LOG_NAME) } else { dir.join(format!("hidcast.{i}.log")) };
    let _ = std::fs::remove_file(n(LOG_KEEP));
    for i in (0..LOG_KEEP).rev() {
        let _ = std::fs::rename(n(i), n(i + 1));
    }
}

fn open_log(dir: &Path) -> Option<(std::fs::File, u64)> {
    let f = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(LOG_NAME)).ok()?;
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    Some((f, len))
}

impl log::Log for FileLog {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= self.level && (m.level() <= log::Level::Info || m.target().starts_with("hidcast"))
    }
    fn log(&self, r: &log::Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let secs = crate::controller::usage::now_secs();
        let line = format!("{secs} {:<5} {}: {}\n", r.level(), r.target(), r.args());
        let mut g = self.file.lock().unwrap_or_else(|e| e.into_inner());
        if g.as_ref().is_some_and(|(_, len)| *len > LOG_MAX) {
            *g = None;
            rotate(&self.dir);
        }
        if g.is_none() {
            *g = open_log(&self.dir);
        }
        if let Some((f, len)) = g.as_mut() {
            let _ = f.write_all(line.as_bytes());
            *len += line.len() as u64;
        }
    }
    fn flush(&self) {
        if let Some((f, _)) = self.file.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            let _ = f.flush();
        }
    }
}

/// Log to the rotating file in [`log_dir`]. Returns `false` (and logs
/// nowhere) if it can't be created.
pub fn init_file_logging(verbose: u8) -> bool {
    let Some(dir) = log_dir() else { return false };
    if std::fs::create_dir_all(&dir).is_err() {
        return false;
    }
    if std::fs::metadata(dir.join(LOG_NAME)).is_ok_and(|m| m.len() > LOG_MAX) {
        rotate(&dir);
    }
    let level = match verbose {
        0 => log::LevelFilter::Info,
        1 => log::LevelFilter::Debug,
        _ => log::LevelFilter::Trace,
    };
    let file = open_log(&dir);
    if file.is_none() {
        return false;
    }
    let logger = FileLog { dir, level, file: Mutex::new(file) };
    if log::set_boxed_logger(Box::new(logger)).is_err() {
        return false;
    }
    log::set_max_level(level);
    log::info!("HIDCast {} starting", env!("CARGO_PKG_VERSION"));
    true
}

// -------------------------------------------------------- single instance ---

/// The first HIDCast window: holds the lock and listens for later launches.
pub struct Instance {
    _lock: std::fs::File,
}

/// What [`single_instance`] found.
pub enum Launch {
    /// We are the only one; `on_show` is called (on a background thread)
    /// whenever a later launch asks us to show the window.
    First(Instance),
    /// Another HIDCast is running and was asked to show its window.
    Second,
}

fn socket_name(dir: &Path) -> std::io::Result<interprocess::local_socket::Name<'static>> {
    use interprocess::local_socket::{GenericFilePath, GenericNamespaced, NameType as _, ToFsName as _, ToNsName as _};
    if GenericNamespaced::is_supported() {
        // Per user and config folder (Windows named pipes are machine-wide).
        let user = std::env::var("USERNAME").or_else(|_| std::env::var("USER")).unwrap_or_default();
        let key = format!("{user}\0{}", dir.display());
        let h = key.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3));
        format!("hidcast-{h:016x}.sock").to_ns_name::<GenericNamespaced>()
    } else {
        dir.join("hidcast.sock").to_fs_name::<GenericFilePath>()
    }
}

/// Make sure only one HIDCast window runs per user: a lock file in the
/// config folder, plus a local socket (a named pipe on Windows) that a
/// second launch uses to bring the first window to the front.
pub fn single_instance(config_dir: &Path, on_show: impl Fn() + Send + 'static) -> Launch {
    use interprocess::local_socket::{ListenerOptions, Stream, prelude::*};
    let _ = std::fs::create_dir_all(config_dir);
    let lock_path = config_dir.join("hidcast.lock");
    let lock = match std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lock_path) {
        Ok(f) => f,
        Err(e) => {
            log::warn!("{}: {e}; not checking for another HIDCast", lock_path.display());
            return Launch::First(Instance { _lock: tempfile_fallback() });
        }
    };
    let name = match socket_name(config_dir) {
        Ok(n) => n,
        Err(e) => {
            log::warn!("single instance: {e}");
            return Launch::First(Instance { _lock: lock });
        }
    };
    if lock.try_lock().is_err() {
        // Another instance holds the lock: ask it to show itself.
        for _ in 0..20 {
            if let Ok(mut s) = Stream::connect(name.clone()) {
                let _ = s.write_all(b"show\n");
                return Launch::Second;
            }
            // It may still be starting up.
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        log::warn!("another HIDCast holds {} but doesn't answer", lock_path.display());
        return Launch::Second;
    }
    match ListenerOptions::new().name(name).try_overwrite(true).create_sync() {
        Ok(listener) => {
            let _ = std::thread::Builder::new().name("hidcast-instance".into()).spawn(move || {
                use std::io::Read;
                for mut c in listener.incoming().flatten() {
                    let mut buf = [0u8; 16];
                    let _ = c.read(&mut buf);
                    on_show();
                }
            });
        }
        Err(e) => log::warn!("single instance socket: {e}"),
    }
    Launch::First(Instance { _lock: lock })
}

fn tempfile_fallback() -> std::fs::File {
    let p = std::env::temp_dir().join(format!("hidcast-{}.lock", std::process::id()));
    std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(p).expect("temp file")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_detection() {
        assert_eq!(
            bundle_path(Path::new("/Applications/HIDCast.app/Contents/MacOS/hidcast")),
            Some(PathBuf::from("/Applications/HIDCast.app"))
        );
        assert_eq!(bundle_path(Path::new("/Users/x/HIDCast/target/debug/hidcast")), None);
    }

    #[test]
    fn prefs_and_usage_round_trip() {
        let dir = std::env::temp_dir().join(format!("hidcast-desktop-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let app = DesktopApp { config_dir: dir.clone() };
        assert_eq!(app.load_prefs(), Prefs::default());
        // Keep the key store setting.
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("settings.toml"), "key_store = \"keychain\"\n").unwrap();
        app.save_prefs(&Prefs { hotkey: Some("Ctrl+Alt+Space".into()), sounds: false, both_shifts: false }).unwrap();
        let s = Settings::load(&dir).unwrap();
        assert_eq!(s.key_store, crate::store::KeyStoreKind::Keychain);
        assert_eq!(app.load_prefs(), Prefs { hotkey: Some("Ctrl+Alt+Space".into()), sounds: false, both_shifts: false });
        let mut u = Usage::default();
        u.record(hidcast_macros::TargetOs::Windows, &hidcast_capture::parse_chord("Win+L").unwrap(), 5);
        app.save_usage(&u).unwrap();
        assert_eq!(app.load_usage(), u);
        std::fs::write(dir.join(USAGE_FILE), "garbage = [").unwrap();
        assert_eq!(app.load_usage(), Usage::default());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn log_rotation() {
        let dir = std::env::temp_dir().join(format!("hidcast-log-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..5 {
            std::fs::write(dir.join(LOG_NAME), format!("{i}")).unwrap();
            rotate(&dir);
        }
        assert!(!dir.join(LOG_NAME).exists());
        assert_eq!(std::fs::read_to_string(dir.join("hidcast.1.log")).unwrap(), "4");
        assert_eq!(std::fs::read_to_string(dir.join("hidcast.3.log")).unwrap(), "2");
        assert!(!dir.join("hidcast.4.log").exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn second_launch_asks_the_first() {
        let dir = std::env::temp_dir().join(format!("hidcast-instance-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (tx, rx) = std::sync::mpsc::channel();
        let first = single_instance(&dir, move || {
            let _ = tx.send(());
        });
        assert!(matches!(first, Launch::First(_)));
        assert!(matches!(single_instance(&dir, || {}), Launch::Second));
        rx.recv_timeout(std::time::Duration::from_secs(3)).expect("the first instance was asked to show");
        drop(first);
        std::fs::remove_dir_all(&dir).ok();
    }
}
