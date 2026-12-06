//! Key backup files: every saved receiver, its key and its settings, in one
//! password-protected file, to keep safe or to load on another computer.
//!
//! `hidcast_core::backup` seals the file; the contents are this module's
//! JSON. The file is as good as the keys in it for whoever knows the
//! password, for as long as each receiver keeps its key: the window and the
//! guide say so where they offer it.

use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use hidcast_core::backup;
use serde::{Deserialize, Serialize};

use crate::store::{KeyStore, ReceiverMeta, from_hex, to_hex};

/// The largest file read as a backup. A real one is a few hundred bytes for
/// each receiver.
const MAX_FILE_LEN: u64 = 1024 * 1024;
const CONTENTS_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct Contents {
    hidcast_keys: u32,
    receivers: Vec<Entry>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    #[serde(flatten)]
    meta: ReceiverMeta,
    /// The receiver's key: 64 hex digits.
    key: String,
}

/// What an import did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// Names of the receivers added, as saved here.
    pub added: Vec<String>,
    /// Already saved here with the same key: nothing to do.
    pub already_saved: usize,
    /// Saved here with a different key: this computer's key was kept. One
    /// of the two is out of date, and only the receiver can tell which.
    pub different_key: Vec<String>,
}

impl ImportReport {
    /// One or two sentences for the window and the command line.
    pub fn sentence(&self) -> String {
        let n = |n: usize| if n == 1 { "1 receiver".to_string() } else { format!("{n} receivers") };
        let mut out = match self.added.len() {
            0 => "No new receivers in that backup.".to_string(),
            a => format!("Added {}.", n(a)),
        };
        if self.already_saved > 0 {
            let verb = if self.already_saved == 1 { "was" } else { "were" };
            out.push_str(&format!(" {} {verb} already saved here.", n(self.already_saved)));
        }
        if !self.different_key.is_empty() {
            out.push_str(&format!(
                " Kept this computer's key for {}: the backup has a different one.",
                self.different_key.join(", ")
            ));
        }
        out
    }
}

/// Seal every saved receiver under `password`. Returns the file's bytes and
/// how many receivers are in it.
pub fn export(store: &KeyStore, password: &str) -> Result<(Vec<u8>, usize)> {
    let mut receivers = Vec::new();
    for meta in store.list()? {
        match store.psk(meta.dev_id()?)? {
            Some(psk) => receivers.push(Entry { key: to_hex(&psk), meta }),
            None => log::warn!("receiver {:?} has no key in the key store; left out of the backup", meta.name),
        }
    }
    if receivers.is_empty() {
        bail!("there are no saved receivers to back up");
    }
    let n = receivers.len();
    let json = serde_json::to_vec(&Contents { hidcast_keys: CONTENTS_VERSION, receivers })?;
    Ok((backup::seal(password, &json)?, n))
}

/// [`export`] into a new file at `path`, readable by the user only.
pub fn export_to(store: &KeyStore, path: &Path, password: &str) -> Result<usize> {
    let (file, n) = export(store, password)?;
    crate::store::write_private_file(path, &file).with_context(|| format!("writing {}", path.display()))?;
    Ok(n)
}

/// Open a backup and add the receivers this computer doesn't have yet.
/// Receivers already saved here are left exactly as they are.
pub fn import(store: &KeyStore, file: &[u8], password: &str) -> Result<ImportReport> {
    let json = backup::open(password, file)?;
    let contents: Contents = serde_json::from_slice(&json).map_err(|_| anyhow!("the backup's contents can't be read"))?;
    if contents.hidcast_keys != CONTENTS_VERSION {
        bail!("this backup needs a newer version of HIDCast (contents {})", contents.hidcast_keys);
    }
    // Check everything before saving anything: a bad entry stops the import
    // with nothing changed.
    let mut entries = Vec::with_capacity(contents.receivers.len());
    for e in contents.receivers {
        let dev_id = e.meta.dev_id().map_err(|_| anyhow!("the backup has a receiver with a bad ID"))?;
        let psk = from_hex(&e.key)
            .and_then(|k| <[u8; 32]>::try_from(k).ok())
            .ok_or_else(|| anyhow!("the backup has a bad key for {:?}", e.meta.name))?;
        entries.push((dev_id, psk, e.meta));
    }
    let mut report = ImportReport::default();
    for (dev_id, psk, meta) in entries {
        match store.find_by_dev_id(dev_id)? {
            Some(here) => match store.psk(dev_id)? {
                Some(k) if k == psk => report.already_saved += 1,
                _ => report.different_key.push(here.name),
            },
            None => report.added.push(store.add_imported(meta, &psk)?.name),
        }
    }
    Ok(report)
}

/// [`import`] from the file at `path`.
pub fn import_from(store: &KeyStore, path: &Path, password: &str) -> Result<ImportReport> {
    let len = std::fs::metadata(path).with_context(|| format!("reading {}", path.display()))?.len();
    if len > MAX_FILE_LEN {
        bail!("{} is too large to be a HIDCast key backup", path.display());
    }
    let file = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    import(store, &file, password)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::TypingMeta;

    const PASSWORD: &str = "a good long password";

    fn temp_store(tag: &str) -> (KeyStore, std::path::PathBuf) {
        let d = std::env::temp_dir().join(format!("hidcast-backup-{tag}-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        (KeyStore::open(Some(d.clone()), Some(d.join("keys.json"))).unwrap(), d)
    }

    #[test]
    fn a_backup_carries_keys_and_settings_to_an_empty_computer() {
        let (a, da) = temp_store("from");
        a.add(0x11, &[1; 32], "Press", "mdkdongle").unwrap();
        a.add(0x22, &[2; 32], "Lathe", "mdkdongle").unwrap();
        a.set_layout("Lathe", hidcast_link::Layout::EnGb).unwrap();
        a.set_swap("Lathe", Some(true)).unwrap();
        a.set_typing("Lathe", Some(TypingMeta { speed: Some("slow".into()), skip_blank_lines: true, line_wait_ms: 250 })).unwrap();
        let (file, n) = export(&a, PASSWORD).unwrap();
        assert_eq!(n, 2);
        // Neither a name nor a key is readable in the file.
        assert!(!file.windows(5).any(|w| w == b"Lathe"));
        assert!(!file.windows(8).any(|w| w == [2u8; 8]));

        let (b, db) = temp_store("to");
        let r = import(&b, &file, PASSWORD).unwrap();
        assert_eq!(r, ImportReport { added: vec!["Press".into(), "Lathe".into()], already_saved: 0, different_key: vec![] });
        assert_eq!(r.sentence(), "Added 2 receivers.");
        assert_eq!(b.list().unwrap(), a.list().unwrap(), "names, boards, dates and settings come across unchanged");
        assert_eq!(b.psk(0x22).unwrap(), Some([2; 32]));
        let _ = (std::fs::remove_dir_all(da), std::fs::remove_dir_all(db));
    }

    #[test]
    fn importing_never_changes_what_is_saved_here() {
        let (a, da) = temp_store("src");
        a.add(0x11, &[1; 32], "Press", "mdkdongle").unwrap();
        a.add(0x22, &[2; 32], "Lathe", "mdkdongle").unwrap();
        a.add(0x33, &[3; 32], "Mill", "mdkdongle").unwrap();
        let (file, _) = export(&a, PASSWORD).unwrap();

        let (b, db) = temp_store("dst");
        // The same receiver and key under another name; a receiver whose key
        // was replaced since; and a different receiver that has the name of
        // one in the backup.
        b.add(0x11, &[1; 32], "Press (office)", "mdkdongle").unwrap();
        b.add(0x22, &[9; 32], "Lathe", "mdkdongle").unwrap();
        b.add(0x44, &[4; 32], "Mill", "mdkdongle").unwrap();
        let before = b.list().unwrap();
        let r = import(&b, &file, PASSWORD).unwrap();
        assert_eq!(r, ImportReport { added: vec!["Mill 2".into()], already_saved: 1, different_key: vec!["Lathe".into()] });
        assert_eq!(
            r.sentence(),
            "Added 1 receiver. 1 receiver was already saved here. Kept this computer's key for Lathe: the backup has a different one."
        );
        let after = b.list().unwrap();
        assert_eq!(after[..3], before[..], "the three saved here are untouched");
        assert_eq!(b.psk(0x22).unwrap(), Some([9; 32]));
        assert_eq!(b.psk(0x33).unwrap(), Some([3; 32]));
        // Again: nothing new.
        let again = import(&b, &file, PASSWORD).unwrap();
        assert_eq!(again.added, Vec::<String>::new());
        assert_eq!(again.already_saved, 2);
        assert!(again.sentence().starts_with("No new receivers in that backup."));
        let _ = (std::fs::remove_dir_all(da), std::fs::remove_dir_all(db));
    }

    #[test]
    fn a_wrong_password_or_another_file_changes_nothing() {
        let (a, da) = temp_store("pw");
        a.add(0x11, &[1; 32], "Press", "mdkdongle").unwrap();
        let (file, _) = export(&a, PASSWORD).unwrap();
        let (b, db) = temp_store("pw-to");
        let e = import(&b, &file, "not the password").unwrap_err();
        assert_eq!(e.to_string(), "wrong password, or the file is damaged");
        let e = import(&b, b"{\"0000000000000011\": \"00\"}", PASSWORD).unwrap_err();
        assert_eq!(e.to_string(), "this isn't a HIDCast key backup");
        assert!(b.list().unwrap().is_empty());
        assert_eq!(export(&a, "short").unwrap_err().to_string(), "the password needs at least 8 characters");
        assert_eq!(export(&b, PASSWORD).unwrap_err().to_string(), "there are no saved receivers to back up");
        let _ = (std::fs::remove_dir_all(da), std::fs::remove_dir_all(db));
    }

    #[test]
    fn one_bad_entry_stops_the_import_before_anything_is_saved() {
        let bad = Contents {
            hidcast_keys: CONTENTS_VERSION,
            receivers: vec![
                Entry { meta: meta("0000000000000011", "Press"), key: to_hex(&[1; 32]) },
                Entry { meta: meta("0000000000000022", "Lathe"), key: "abcd".into() },
            ],
        };
        let file = backup::seal(PASSWORD, &serde_json::to_vec(&bad).unwrap()).unwrap();
        let (b, db) = temp_store("bad");
        assert_eq!(import(&b, &file, PASSWORD).unwrap_err().to_string(), "the backup has a bad key for \"Lathe\"");
        assert!(b.list().unwrap().is_empty());
        let newer = Contents { hidcast_keys: 2, receivers: vec![] };
        let file = backup::seal(PASSWORD, &serde_json::to_vec(&newer).unwrap()).unwrap();
        assert!(import(&b, &file, PASSWORD).unwrap_err().to_string().contains("newer version"));
        let _ = std::fs::remove_dir_all(db);
    }

    #[test]
    fn the_file_on_disk_is_private_and_reads_back() {
        let (a, da) = temp_store("disk");
        a.add(0x11, &[1; 32], "Press", "mdkdongle").unwrap();
        let path = da.join(format!("keys.{}", backup::EXTENSION));
        assert_eq!(export_to(&a, &path, PASSWORD).unwrap(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let (b, db) = temp_store("disk-to");
        assert_eq!(import_from(&b, &path, PASSWORD).unwrap().added, vec!["Press".to_string()]);
        assert!(import_from(&b, &da.join("missing"), PASSWORD).is_err());
        let _ = (std::fs::remove_dir_all(da), std::fs::remove_dir_all(db));
    }

    fn meta(dev_id: &str, name: &str) -> ReceiverMeta {
        ReceiverMeta {
            dev_id: dev_id.into(),
            name: name.into(),
            board: "mdkdongle".into(),
            created: 1,
            layout: None,
            target_os_override: None,
            swap_cmd_ctrl: None,
            typing: None,
        }
    }
}
