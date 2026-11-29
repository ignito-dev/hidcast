//! Receiver key store.
//!
//! - **Secrets** (the 256-bit PSK), by default, live in `keys.json` in the
//!   config directory: owner-only permissions (0600, directory 0700), like SSH
//!   keys. No OS prompts. Any program running as the same user can read it.
//! - Opt-in: the OS keychain via `keyring` (service `"hidcast"`, user = dev_id
//!   as 16 hex digits) — `key_store = "keychain"` in `settings.toml`. On macOS
//!   unsigned/dev builds trigger a password prompt on every rebuild.
//! - Keys left in the OS keychain by older versions are moved into the key
//!   file the first time they are needed (one last prompt on macOS).
//! - **Metadata** (dev_id, friendly name, board, creation time, target
//!   keyboard layout) lives in `receivers.toml` under the platform config
//!   directory.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use hidcast_link::Layout;
use hidcast_proto::crypto::Psk;
use hidcast_proto::os_detect::TargetOs;
use serde::{Deserialize, Serialize};

pub const KEYRING_SERVICE: &str = "hidcast";
const META_FILE: &str = "receivers.toml";
const KEYS_FILE: &str = "keys.json";
const SETTINGS_FILE: &str = "settings.toml";

/// Which backend holds receiver keys.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeyStoreKind {
    /// Owner-only key file in the config directory (default).
    #[default]
    File,
    /// OS keychain / credential manager.
    Keychain,
}

impl KeyStoreKind {
    pub fn name(self) -> &'static str {
        match self {
            KeyStoreKind::File => "key file",
            KeyStoreKind::Keychain => "system keychain",
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub key_store: KeyStoreKind,
    /// The grab toggle ("double-tap RAlt", "Ctrl+Alt+Space"); unset = the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hotkey: Option<String>,
    /// Capture / release sounds.
    #[serde(default = "yes")]
    pub sounds: bool,
}

fn yes() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Settings { key_store: KeyStoreKind::default(), hotkey: None, sounds: true }
    }
}

impl Settings {
    pub fn load(config_dir: &Path) -> Result<Self> {
        let p = config_dir.join(SETTINGS_FILE);
        match std::fs::read_to_string(&p) {
            Ok(s) => toml::from_str(&s).with_context(|| format!("parsing {}", p.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", p.display())),
        }
    }
    pub fn save(&self, config_dir: &Path) -> Result<()> {
        write_atomic(&config_dir.join(SETTINGS_FILE), toml::to_string_pretty(self)?.as_bytes(), false)
    }
}

pub fn dev_id_hex(dev_id: u64) -> String {
    format!("{dev_id:016x}")
}

pub fn to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn from_hex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if !s.len().is_multiple_of(2) || !s.is_ascii() {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

/// Where PSKs are kept.
pub trait SecretStore {
    fn set(&self, dev_id: u64, psk: &Psk) -> Result<()>;
    fn get(&self, dev_id: u64) -> Result<Option<Psk>>;
    fn delete(&self, dev_id: u64) -> Result<()>;
    fn describe(&self) -> String;
}

/// OS keychain (macOS Keychain, Windows Credential Manager, Secret Service).
pub struct KeyringSecrets;

impl KeyringSecrets {
    fn entry(dev_id: u64) -> Result<keyring::Entry> {
        keyring::Entry::new(KEYRING_SERVICE, &dev_id_hex(dev_id)).context("opening OS keychain entry")
    }
}

impl SecretStore for KeyringSecrets {
    fn set(&self, dev_id: u64, psk: &Psk) -> Result<()> {
        Self::entry(dev_id)?.set_secret(psk).context("storing key in the OS keychain")
    }
    fn get(&self, dev_id: u64) -> Result<Option<Psk>> {
        match Self::entry(dev_id)?.get_secret() {
            Ok(v) => Ok(Some(v.try_into().map_err(|_| anyhow!("keychain entry for {} has the wrong length", dev_id_hex(dev_id)))?)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e).context("reading key from the OS keychain"),
        }
    }
    fn delete(&self, dev_id: u64) -> Result<()> {
        match Self::entry(dev_id)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e).context("deleting key from the OS keychain"),
        }
    }
    fn describe(&self) -> String {
        format!("OS keychain (service \"{KEYRING_SERVICE}\")")
    }
}

/// PSKs in a JSON file `{ "<dev_id hex>": "<psk hex>" }`, owner-only
/// (0600; parent directory 0700 on Unix). Keys are not encrypted at rest.
pub struct FileSecrets {
    pub path: PathBuf,
}

impl FileSecrets {
    fn load(&self) -> Result<BTreeMap<String, String>> {
        tighten_permissions(&self.path);
        match std::fs::read_to_string(&self.path) {
            Ok(s) if s.trim().is_empty() => Ok(BTreeMap::new()),
            Ok(s) => serde_json::from_str(&s).with_context(|| format!("parsing {}", self.path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(e).with_context(|| format!("reading {}", self.path.display())),
        }
    }
    fn save(&self, m: &BTreeMap<String, String>) -> Result<()> {
        write_atomic(&self.path, serde_json::to_string_pretty(m)?.as_bytes(), true)
    }
}

impl SecretStore for FileSecrets {
    fn set(&self, dev_id: u64, psk: &Psk) -> Result<()> {
        let mut m = self.load()?;
        m.insert(dev_id_hex(dev_id), to_hex(psk));
        self.save(&m)
    }
    fn get(&self, dev_id: u64) -> Result<Option<Psk>> {
        let m = self.load()?;
        let Some(h) = m.get(&dev_id_hex(dev_id)) else { return Ok(None) };
        let v = from_hex(h).ok_or_else(|| anyhow!("bad hex for {} in {}", dev_id_hex(dev_id), self.path.display()))?;
        Ok(Some(v.try_into().map_err(|_| anyhow!("key for {} has the wrong length", dev_id_hex(dev_id)))?))
    }
    fn delete(&self, dev_id: u64) -> Result<()> {
        let mut m = self.load()?;
        if m.remove(&dev_id_hex(dev_id)).is_some() {
            self.save(&m)?;
        }
        Ok(())
    }
    fn describe(&self) -> String {
        format!("key file {} (readable only by you)", self.path.display())
    }
}

/// Unix: make sure the key file is 0600 and its directory 0700, even if
/// something loosened them. No-op elsewhere (per-user profile ACLs apply).
fn tighten_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let fix = |p: &Path, mode: u32| {
            if let Ok(md) = std::fs::metadata(p)
                && md.permissions().mode() & 0o077 != 0
            {
                log::warn!("tightening permissions on {}", p.display());
                let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode));
            }
        };
        fix(path, 0o600);
        if let Some(dir) = path.parent() {
            fix(dir, 0o700);
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Key file first; keys still in the OS keychain from older versions are
/// moved into the file on first use.
pub struct MigratingSecrets {
    pub file: FileSecrets,
    pub legacy: Box<dyn SecretStore>,
}

impl SecretStore for MigratingSecrets {
    fn set(&self, dev_id: u64, psk: &Psk) -> Result<()> {
        self.file.set(dev_id, psk)
    }
    fn get(&self, dev_id: u64) -> Result<Option<Psk>> {
        if let Some(k) = self.file.get(dev_id)? {
            return Ok(Some(k));
        }
        match self.legacy.get(dev_id) {
            Ok(Some(k)) => {
                self.file.set(dev_id, &k)?;
                if let Err(e) = self.legacy.delete(dev_id) {
                    log::warn!("moved key {} to the key file but could not remove it from {}: {e:#}", dev_id_hex(dev_id), self.legacy.describe());
                } else {
                    log::info!("moved key {} from {} to the key file", dev_id_hex(dev_id), self.legacy.describe());
                }
                Ok(Some(k))
            }
            Ok(None) => Ok(None),
            Err(e) => {
                log::warn!("could not check {} for key {}: {e:#}", self.legacy.describe(), dev_id_hex(dev_id));
                Ok(None)
            }
        }
    }
    fn delete(&self, dev_id: u64) -> Result<()> {
        self.file.delete(dev_id)?;
        let _ = self.legacy.delete(dev_id);
        Ok(())
    }
    fn describe(&self) -> String {
        self.file.describe()
    }
}

fn write_atomic(path: &Path, data: &[u8], private: bool) -> Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
    }
    let tmp = path.with_extension("tmp");
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        #[cfg(not(unix))]
        let _ = private;
        use std::io::Write;
        let mut f = opts.open(&tmp).with_context(|| format!("writing {}", tmp.display()))?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))
}

/// Copy every key in `ids` from `from` to `to`; if any copy fails, remove
/// the ones already copied and fail. Returns how many keys were copied (ids
/// with no key in `from` are skipped).
pub fn copy_keys(from: &dyn SecretStore, to: &dyn SecretStore, ids: &[u64]) -> Result<usize> {
    let mut done = Vec::new();
    let r = (|| -> Result<()> {
        for &id in ids {
            if let Some(k) = from.get(id)? {
                to.set(id, &k)?;
                if to.get(id)? != Some(k) {
                    bail!("{} did not keep key {}", to.describe(), dev_id_hex(id));
                }
                done.push(id);
            }
        }
        Ok(())
    })();
    match r {
        Ok(()) => Ok(done.len()),
        Err(e) => {
            for id in done {
                let _ = to.delete(id);
            }
            Err(e)
        }
    }
}

/// Move every receiver's key to the `to` backend and record that in
/// `settings.toml`. Keys are copied first (and checked), then the setting is
/// saved, then the old copies are removed (best effort). On failure nothing
/// changes. Returns the number of keys moved.
pub fn switch_key_store(config_dir: &Path, to: KeyStoreKind) -> Result<usize> {
    let file = || FileSecrets { path: config_dir.join(KEYS_FILE) };
    let (from, dest, cleanup): (Box<dyn SecretStore>, Box<dyn SecretStore>, Box<dyn SecretStore>) = match to {
        KeyStoreKind::Keychain => (
            Box::new(MigratingSecrets { file: file(), legacy: Box::new(KeyringSecrets) }),
            Box::new(KeyringSecrets),
            Box::new(file()),
        ),
        KeyStoreKind::File => (Box::new(KeyringSecrets), Box::new(file()), Box::new(KeyringSecrets)),
    };
    switch_key_store_with(config_dir, to, &*from, &*dest, &*cleanup)
}

/// [`switch_key_store`] with the backends given (tests).
pub fn switch_key_store_with(
    config_dir: &Path,
    to: KeyStoreKind,
    from: &dyn SecretStore,
    dest: &dyn SecretStore,
    cleanup: &dyn SecretStore,
) -> Result<usize> {
    let mut settings = Settings::load(config_dir)?;
    if settings.key_store == to {
        return Ok(0);
    }
    let ids: Vec<u64> = KeyStore::new(config_dir.to_path_buf(), Box::new(FileSecrets { path: PathBuf::new() }))
        .list()?
        .iter()
        .filter_map(|m| m.dev_id().ok())
        .collect();
    let n = copy_keys(from, dest, &ids).with_context(|| format!("copying keys to the {}", to.name()))?;
    settings.key_store = to;
    if let Err(e) = settings.save(config_dir) {
        for &id in &ids {
            let _ = dest.delete(id);
        }
        return Err(e);
    }
    for &id in &ids {
        if let Err(e) = cleanup.delete(id) {
            log::warn!("moved key {} but could not remove the old copy from {}: {e:#}", dev_id_hex(id), cleanup.describe());
        }
    }
    Ok(n)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiverMeta {
    /// 16 hex digits.
    pub dev_id: String,
    pub name: String,
    pub board: String,
    /// Unix seconds.
    pub created: u64,
    /// Keyboard layout of the target PC (e.g. "en-GB"), used to type text.
    /// `None` = en-US. Absent in files written before this field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<String>,
    /// The user's answer to "Target computer" ("windows", "macos", "linux";
    /// `TargetOs::id`). `None` = automatic: use what the receiver detects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_os_override: Option<String>,
    /// "Swap ⌘ and Ctrl": `None` = automatic (on for a Mac controlling a
    /// Windows or Linux PC), else on / off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swap_cmd_ctrl: Option<bool>,
    /// "Type text" options; absent = the defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typing: Option<TypingMeta>,
}

/// Stored "Type text" options.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypingMeta {
    /// "normal", "slow", "fast".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<String>,
    #[serde(default)]
    pub skip_blank_lines: bool,
    #[serde(default)]
    pub line_wait_ms: u32,
}

/// The layout to type with on `r`'s target: its `layout` setting, or en-US
/// when unset (or unparseable, with a warning).
pub fn effective_layout(r: &ReceiverMeta) -> Layout {
    match r.layout.as_deref().map(str::parse::<Layout>) {
        None => Layout::default(),
        Some(Ok(l)) => l,
        Some(Err(e)) => {
            log::warn!("receiver {:?}: {e}; using {}", r.name, Layout::default());
            Layout::default()
        }
    }
}

/// `r`'s target OS override, if set (unparseable values are ignored).
pub fn os_override(r: &ReceiverMeta) -> Option<TargetOs> {
    r.target_os_override.as_deref().and_then(TargetOs::from_id).filter(|o| *o != TargetOs::Unknown)
}

impl ReceiverMeta {
    pub fn dev_id(&self) -> Result<u64> {
        u64::from_str_radix(&self.dev_id, 16).with_context(|| format!("bad dev_id {:?} in metadata", self.dev_id))
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct MetaFile {
    #[serde(default, rename = "receiver")]
    receivers: Vec<ReceiverMeta>,
}

pub struct KeyStore {
    meta_path: PathBuf,
    secrets: Box<dyn SecretStore>,
}

/// Platform config directory (e.g. `~/Library/Application Support/hidcast`).
pub fn default_config_dir() -> Result<PathBuf> {
    directories::ProjectDirs::from("", "", "hidcast")
        .map(|p| p.config_dir().to_path_buf())
        .ok_or_else(|| anyhow!("could not determine the user's config directory; pass --config-dir"))
}

impl KeyStore {
    pub fn new(config_dir: PathBuf, secrets: Box<dyn SecretStore>) -> Self {
        Self { meta_path: config_dir.join(META_FILE), secrets }
    }

    /// Open with CLI options. `keystore_file` forces a specific key file
    /// (tests, headless setups); otherwise `settings.toml` decides: the
    /// default owner-only key file (migrating any keys left in the OS
    /// keychain), or the OS keychain.
    pub fn open(config_dir: Option<PathBuf>, keystore_file: Option<PathBuf>) -> Result<Self> {
        let dir = match config_dir {
            Some(d) => d,
            None => default_config_dir()?,
        };
        let secrets: Box<dyn SecretStore> = match keystore_file {
            Some(path) => Box::new(FileSecrets { path }),
            None => match Settings::load(&dir)?.key_store {
                KeyStoreKind::File => Box::new(MigratingSecrets {
                    file: FileSecrets { path: dir.join(KEYS_FILE) },
                    legacy: Box::new(KeyringSecrets),
                }),
                KeyStoreKind::Keychain => Box::new(KeyringSecrets),
            },
        };
        Ok(Self::new(dir, secrets))
    }

    pub fn describe(&self) -> String {
        format!("metadata {}, keys in {}", self.meta_path.display(), self.secrets.describe())
    }

    fn load(&self) -> Result<MetaFile> {
        match std::fs::read_to_string(&self.meta_path) {
            Ok(s) => toml::from_str(&s).with_context(|| format!("parsing {}", self.meta_path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(MetaFile::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", self.meta_path.display())),
        }
    }

    fn save(&self, m: &MetaFile) -> Result<()> {
        write_atomic(&self.meta_path, toml::to_string_pretty(m)?.as_bytes(), false)
    }

    pub fn list(&self) -> Result<Vec<ReceiverMeta>> {
        Ok(self.load()?.receivers)
    }

    /// Record a new receiver. Secret first, so metadata never points at a
    /// missing key.
    pub fn add(&self, dev_id: u64, psk: &Psk, name: &str, board: &str) -> Result<ReceiverMeta> {
        let mut m = self.load()?;
        let hex = dev_id_hex(dev_id);
        if m.receivers.iter().any(|r| r.dev_id == hex) {
            bail!("receiver {hex} is already in the key store");
        }
        if m.receivers.iter().any(|r| r.name == name) {
            bail!("a receiver named {name:?} already exists; choose another --name");
        }
        self.secrets.set(dev_id, psk)?;
        let created = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let meta = ReceiverMeta {
            dev_id: hex,
            name: name.to_owned(),
            board: board.to_owned(),
            created,
            layout: None,
            target_os_override: None,
            swap_cmd_ctrl: None,
            typing: None,
        };
        m.receivers.push(meta.clone());
        if let Err(e) = self.save(&m) {
            let _ = self.secrets.delete(dev_id);
            return Err(e);
        }
        Ok(meta)
    }

    /// Find by exact name, full dev_id, or unique dev_id hex prefix.
    pub fn find(&self, sel: &str) -> Result<ReceiverMeta> {
        let m = self.load()?;
        if let Some(r) = m.receivers.iter().find(|r| r.name == sel || r.dev_id.eq_ignore_ascii_case(sel)) {
            return Ok(r.clone());
        }
        let sel_l = sel.to_ascii_lowercase();
        let hits: Vec<_> = m.receivers.iter().filter(|r| !sel.is_empty() && r.dev_id.starts_with(&sel_l)).collect();
        match hits.len() {
            1 => Ok(hits[0].clone()),
            0 => bail!("no receiver matches {sel:?} (see `hidcast receivers list`)"),
            n => bail!("{n} receivers match {sel:?}; use more digits of the dev_id"),
        }
    }

    pub fn find_by_dev_id(&self, dev_id: u64) -> Result<Option<ReceiverMeta>> {
        let hex = dev_id_hex(dev_id);
        Ok(self.load()?.receivers.into_iter().find(|r| r.dev_id == hex))
    }

    pub fn psk(&self, dev_id: u64) -> Result<Option<Psk>> {
        self.secrets.get(dev_id)
    }

    pub fn rename(&self, sel: &str, new_name: &str) -> Result<ReceiverMeta> {
        if new_name.trim().is_empty() {
            bail!("name must not be empty");
        }
        let target = self.find(sel)?;
        let mut m = self.load()?;
        if m.receivers.iter().any(|r| r.name == new_name && r.dev_id != target.dev_id) {
            bail!("a receiver named {new_name:?} already exists");
        }
        let r = m.receivers.iter_mut().find(|r| r.dev_id == target.dev_id).ok_or_else(|| anyhow!("vanished"))?;
        r.name = new_name.to_owned();
        let out = r.clone();
        self.save(&m)?;
        Ok(out)
    }

    /// Set the target keyboard layout used for typing (`"en-GB"`, `"uk"`, …;
    /// stored by its canonical name).
    pub fn set_layout(&self, sel: &str, layout: Layout) -> Result<ReceiverMeta> {
        self.update(sel, |r| r.layout = Some(layout.name().to_owned()))
    }

    /// Set (or with `None` clear) the target OS override.
    pub fn set_target_os(&self, sel: &str, os: Option<TargetOs>) -> Result<ReceiverMeta> {
        self.update(sel, |r| r.target_os_override = os.filter(|o| *o != TargetOs::Unknown).map(|o| o.id().to_owned()))
    }

    /// Set the "Type text" options (`None` = the defaults).
    pub fn set_typing(&self, sel: &str, t: Option<TypingMeta>) -> Result<ReceiverMeta> {
        self.update(sel, |r| r.typing = t)
    }

    /// Set the Cmd↔Ctrl swap: `None` = automatic.
    pub fn set_swap(&self, sel: &str, swap: Option<bool>) -> Result<ReceiverMeta> {
        self.update(sel, |r| r.swap_cmd_ctrl = swap)
    }

    fn update(&self, sel: &str, f: impl FnOnce(&mut ReceiverMeta)) -> Result<ReceiverMeta> {
        let target = self.find(sel)?;
        let mut m = self.load()?;
        let r = m.receivers.iter_mut().find(|r| r.dev_id == target.dev_id).ok_or_else(|| anyhow!("vanished"))?;
        f(r);
        let out = r.clone();
        self.save(&m)?;
        Ok(out)
    }

    /// Remove metadata and key.
    pub fn forget(&self, sel: &str) -> Result<ReceiverMeta> {
        let target = self.find(sel)?;
        self.secrets.delete(target.dev_id()?)?;
        let mut m = self.load()?;
        m.receivers.retain(|r| r.dev_id != target.dev_id);
        self.save(&m)?;
        Ok(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_legacy_keys_into_file_once() {
        let dir = std::env::temp_dir().join(format!("hidcast-migrate-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let legacy = FileSecrets { path: dir.join("legacy.json") };
        legacy.set(7, &[9; 32]).unwrap();
        let m = MigratingSecrets {
            file: FileSecrets { path: dir.join("keys.json") },
            legacy: Box::new(FileSecrets { path: dir.join("legacy.json") }),
        };
        assert_eq!(m.get(7).unwrap(), Some([9; 32]));
        // Now only in the key file.
        assert_eq!(legacy.get(7).unwrap(), None);
        assert_eq!(FileSecrets { path: dir.join("keys.json") }.get(7).unwrap(), Some([9; 32]));
        assert_eq!(m.get(8).unwrap(), None);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("keys.json")).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_default_to_file() {
        let s: Settings = toml::from_str("").unwrap();
        assert_eq!(s.key_store, KeyStoreKind::File);
        assert!(s.sounds && s.hotkey.is_none());
        let s: Settings = toml::from_str("hotkey = \"Ctrl+Alt+Space\"\nsounds = false").unwrap();
        assert_eq!((s.hotkey.as_deref(), s.sounds), (Some("Ctrl+Alt+Space"), false));
        let text = toml::to_string_pretty(&Settings::default()).unwrap();
        assert!(!text.contains("hotkey"), "{text}");
        let s: Settings = toml::from_str("key_store = \"keychain\"").unwrap();
        assert_eq!(s.key_store, KeyStoreKind::Keychain);
    }

    /// Store in a unique temp dir with the file secret backend. Never touches
    /// the real keychain or config dir.
    fn temp_store(tag: &str) -> (KeyStore, PathBuf) {
        let dir = std::env::temp_dir().join(format!("hidcast-store-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let secrets = FileSecrets { path: dir.join("keys.json") };
        (KeyStore::new(dir.clone(), Box::new(secrets)), dir)
    }

    #[test]
    fn hex_roundtrip() {
        assert_eq!(to_hex(&[0, 0xAB, 0xFF]), "00abff");
        assert_eq!(from_hex("00abFF"), Some(vec![0, 0xAB, 0xFF]));
        assert_eq!(from_hex("abc"), None);
        assert_eq!(from_hex("zz"), None);
        assert_eq!(from_hex("éé"), None);
    }

    #[test]
    fn add_list_rename_forget() {
        let (s, dir) = temp_store("crud");
        assert!(s.list().unwrap().is_empty());
        let a = s.add(0x0123_4567_89AB_CDEF, &[1; 32], "press-1", "nicenano").unwrap();
        s.add(0x0123_0000_0000_0001, &[2; 32], "press-2", "nicenano").unwrap();
        assert!(s.add(0x0123_4567_89AB_CDEF, &[3; 32], "dup", "nicenano").is_err());
        assert!(s.add(0x99, &[3; 32], "press-1", "nicenano").is_err());
        assert_eq!(s.list().unwrap().len(), 2);
        assert_eq!(s.psk(a.dev_id().unwrap()).unwrap(), Some([1; 32]));
        assert!(s.find("0123").is_err(), "ambiguous prefix");
        assert_eq!(s.find("01234567").unwrap().name, "press-1");
        assert_eq!(s.find("press-2").unwrap().dev_id, "0123000000000001");
        assert!(s.find("nope").is_err());
        s.rename("press-1", "line-a").unwrap();
        assert!(s.rename("line-a", "press-2").is_err());
        assert_eq!(s.find("line-a").unwrap().dev_id, a.dev_id);
        s.forget("line-a").unwrap();
        assert_eq!(s.psk(0x0123_4567_89AB_CDEF).unwrap(), None);
        assert_eq!(s.list().unwrap().len(), 1);
        // Reopen from disk.
        let s2 = KeyStore::new(dir.clone(), Box::new(FileSecrets { path: dir.join("keys.json") }));
        assert_eq!(s2.list().unwrap()[0].name, "press-2");
        assert_eq!(s2.psk(0x0123_0000_0000_0001).unwrap(), Some([2; 32]));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn target_os_and_swap_settings_round_trip() {
        let (s, dir) = temp_store("os");
        std::fs::create_dir_all(&dir).unwrap();
        // A file from before these fields: automatic for both.
        std::fs::write(
            dir.join(META_FILE),
            "[[receiver]]\ndev_id = \"0123456789abcdef\"\nname = \"bench-1\"\nboard = \"nicenano\"\ncreated = 1\nlayout = \"en-GB\"\n",
        )
        .unwrap();
        let r = s.find("bench-1").unwrap();
        assert_eq!((os_override(&r), r.swap_cmd_ctrl), (None, None));
        let r = s.set_target_os("bench-1", Some(TargetOs::Linux)).unwrap();
        assert_eq!(r.target_os_override.as_deref(), Some("linux"));
        s.set_swap("bench-1", Some(false)).unwrap();
        let t = TypingMeta { speed: Some("slow".into()), skip_blank_lines: true, line_wait_ms: 200 };
        assert_eq!(s.set_typing("bench-1", Some(t.clone())).unwrap().typing, Some(t.clone()));
        assert_eq!(s.find("bench-1").unwrap().typing, Some(t));
        let text = std::fs::read_to_string(dir.join(META_FILE)).unwrap();
        assert!(text.contains("target_os_override = \"linux\"") && text.contains("swap_cmd_ctrl = false"), "{text}");
        let r = s.find("bench-1").unwrap();
        assert_eq!((os_override(&r), r.swap_cmd_ctrl, effective_layout(&r)), (Some(TargetOs::Linux), Some(false), Layout::EnGb));
        // Back to automatic: the keys disappear again.
        s.set_target_os("bench-1", None).unwrap();
        s.set_swap("bench-1", None).unwrap();
        let text = std::fs::read_to_string(dir.join(META_FILE)).unwrap();
        assert!(!text.contains("target_os_override") && !text.contains("swap_cmd_ctrl"), "{text}");
        let junk = ReceiverMeta { target_os_override: Some("beos".into()), ..s.find("bench-1").unwrap() };
        assert_eq!(os_override(&junk), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn old_receivers_toml_without_layout_loads() {
        let (s, dir) = temp_store("compat");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(META_FILE),
            "[[receiver]]\ndev_id = \"0123456789abcdef\"\nname = \"bench-1\"\nboard = \"nicenano\"\ncreated = 1700000000\n",
        )
        .unwrap();
        let r = s.find("bench-1").unwrap();
        assert_eq!(r.layout, None);
        assert_eq!(effective_layout(&r), Layout::EnUs);
        let r = s.set_layout("bench-1", "uk".parse().unwrap()).unwrap();
        assert_eq!(r.layout.as_deref(), Some("en-GB"));
        let r = s.find("bench-1").unwrap();
        assert_eq!(effective_layout(&r), Layout::EnGb);
        assert_eq!(r.created, 1_700_000_000);
        assert!(std::fs::read_to_string(dir.join(META_FILE)).unwrap().contains("layout = \"en-GB\""));
        // A new receiver has no layout set (en-US) and doesn't write the key.
        s.add(0x99, &[1; 32], "new", "nicenano").unwrap();
        assert_eq!(effective_layout(&s.find("new").unwrap()), Layout::EnUs);
        let bad = ReceiverMeta { layout: Some("xx-XX".into()), ..s.find("new").unwrap() };
        assert_eq!(effective_layout(&bad), Layout::EnUs);
        assert!(s.set_layout("nope", Layout::EnGb).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn corrupt_files_are_errors_not_panics() {
        let (s, dir) = temp_store("corrupt");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(META_FILE), "this is [not toml").unwrap();
        assert!(s.list().is_err());
        std::fs::write(dir.join("keys.json"), "{\"0000000000000001\": \"zz\"}").unwrap();
        assert!(s.psk(1).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn switch_moves_keys_and_saves_setting() {
        let (s, dir) = temp_store("switch");
        s.add(1, &[1; 32], "a", "nicenano").unwrap();
        s.add(2, &[2; 32], "b", "nicenano").unwrap();
        let file = FileSecrets { path: dir.join("keys.json") };
        let other = FileSecrets { path: dir.join("other.json") };
        let n = switch_key_store_with(&dir, KeyStoreKind::Keychain, &file, &other, &file).unwrap();
        assert_eq!(n, 2);
        assert_eq!(Settings::load(&dir).unwrap().key_store, KeyStoreKind::Keychain);
        assert_eq!(other.get(1).unwrap(), Some([1; 32]));
        assert_eq!(file.get(2).unwrap(), None, "old copy removed");
        // Same backend: nothing to do.
        assert_eq!(switch_key_store_with(&dir, KeyStoreKind::Keychain, &file, &other, &file).unwrap(), 0);
        // And back.
        assert_eq!(switch_key_store_with(&dir, KeyStoreKind::File, &other, &file, &other).unwrap(), 2);
        assert_eq!(file.get(1).unwrap(), Some([1; 32]));
        assert_eq!(Settings::load(&dir).unwrap().key_store, KeyStoreKind::File);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A store whose writes fail after `ok` successes.
    struct Flaky {
        inner: FileSecrets,
        ok: std::cell::Cell<u32>,
    }
    impl SecretStore for Flaky {
        fn set(&self, id: u64, psk: &Psk) -> Result<()> {
            if self.ok.get() == 0 {
                bail!("disk full");
            }
            self.ok.set(self.ok.get() - 1);
            self.inner.set(id, psk)
        }
        fn get(&self, id: u64) -> Result<Option<Psk>> {
            self.inner.get(id)
        }
        fn delete(&self, id: u64) -> Result<()> {
            self.inner.delete(id)
        }
        fn describe(&self) -> String {
            "flaky".into()
        }
    }

    #[test]
    fn failed_switch_changes_nothing() {
        let (s, dir) = temp_store("switch-fail");
        s.add(1, &[1; 32], "a", "nicenano").unwrap();
        s.add(2, &[2; 32], "b", "nicenano").unwrap();
        let file = FileSecrets { path: dir.join("keys.json") };
        let flaky = Flaky { inner: FileSecrets { path: dir.join("other.json") }, ok: std::cell::Cell::new(1) };
        assert!(switch_key_store_with(&dir, KeyStoreKind::Keychain, &file, &flaky, &file).is_err());
        assert_eq!(Settings::load(&dir).unwrap().key_store, KeyStoreKind::File);
        assert_eq!(file.get(1).unwrap(), Some([1; 32]));
        assert_eq!(file.get(2).unwrap(), Some([2; 32]));
        assert_eq!(flaky.get(1).unwrap(), None, "partial copy rolled back");
        std::fs::remove_dir_all(&dir).ok();
    }
}
