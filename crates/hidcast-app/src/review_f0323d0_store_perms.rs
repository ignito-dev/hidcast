//! Review f0323d0, finding D3: a `--keystore-file` in a directory the user
//! chose must not have that directory's permissions changed.
//!
//! These tests assert the CORRECT behaviour, so they fail while the finding
//! is real.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::store::KeyStore;

fn mode(p: &Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o7777
}

/// A fresh "shared project" directory with mode 0775, plus a separate
/// config directory. Returns (shared, config).
fn dirs(tag: &str) -> (PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("hidcast-review-f0323d0-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let shared = root.join("shared-project");
    let config = root.join("config");
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::create_dir_all(&config).unwrap();
    // Explicit chmod: create_dir_all is subject to the umask.
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o775)).unwrap();
    assert_eq!(mode(&shared), 0o775);
    (shared, config)
}

/// The path `--keystore-file` takes: `KeyStore::open(config_dir, Some(path))`
/// (cli.rs:239, gui/mod.rs:97, control.rs:579).
fn open(config: &Path, key_file: &Path) -> KeyStore {
    KeyStore::open(Some(config.to_path_buf()), Some(key_file.to_path_buf())).unwrap()
}

/// Reading a key through a not-yet-existing custom key file: nothing is
/// written, so nothing about the directory should change.
#[test]
fn read_of_missing_key_file_keeps_parent_mode() {
    let (shared, config) = dirs("read-missing");
    let store = open(&config, &shared.join("keys.json"));
    assert_eq!(store.psk(1).unwrap(), None);
    assert_eq!(mode(&shared), 0o775, "a read changed the mode of the caller's directory");
}

/// Reading an existing key file in a group-accessible directory.
#[test]
fn read_of_existing_key_file_keeps_parent_mode() {
    let (shared, config) = dirs("read-existing");
    let key_file = shared.join("keys.json");
    std::fs::write(&key_file, format!("{{\"{:016x}\": \"{}\"}}", 1u64, "09".repeat(32))).unwrap();
    std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let store = open(&config, &key_file);
    assert_eq!(store.psk(1).unwrap(), Some([9; 32]));
    assert_eq!(mode(&key_file), 0o600);
    assert_eq!(mode(&shared), 0o775, "a read changed the mode of the caller's directory");
}

/// The review's acceptance check: read and update a key file in an existing
/// group-accessible directory; the file is private, the directory keeps its
/// mode.
#[test]
fn save_keeps_parent_mode_and_file_is_private() {
    let (shared, config) = dirs("save");
    let key_file = shared.join("keys.json");
    let store = open(&config, &key_file);
    store.add(0x42, &[7; 32], "bench-1", "nicenano").unwrap();
    assert_eq!(store.psk(0x42).unwrap(), Some([7; 32]));
    assert_eq!(mode(&key_file), 0o600, "the key file must be owner-only");
    assert_eq!(mode(&shared), 0o775, "saving a key changed the mode of the caller's directory");
}

/// Isolates the write path (`write_atomic`, store.rs:257) from the read path
/// (`tighten_permissions`, store.rs:202). `FileSecrets::set` reads first, but
/// `tighten_permissions` only acts when group/other bits are set, so on a
/// directory with mode 1700 (sticky, no group/other access) the read is a
/// no-op and only `write_atomic`'s unconditional chmod can change the mode.
#[test]
fn write_atomic_alone_keeps_parent_mode() {
    let (shared, _config) = dirs("write-only");
    let key_file = shared.join("keys.json");
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o1700)).unwrap();
    assert_eq!(mode(&shared), 0o1700);
    use crate::store::{FileSecrets, SecretStore};
    let s = FileSecrets { path: key_file.clone() };
    assert_eq!(s.get(1).unwrap(), None);
    assert_eq!(mode(&shared), 0o1700, "the read path was expected to leave a 1700 directory alone");
    s.set(1, &[1; 32]).unwrap();
    assert_eq!(mode(&key_file), 0o600);
    assert_eq!(mode(&shared), 0o1700, "saving changed the mode of the caller's directory");
}

/// What `Path::parent` gives the two permission paths for relative
/// `--keystore-file` values. Documents why a bare file name is harmless and
/// `./keys.json` is not (it names the current working directory). This test
/// states facts about `std`; it passes today and is here as the trace for
/// the report, not as a repro.
#[test]
fn relative_key_file_parents() {
    // Bare name: parent is "", which `write_atomic` filters out and on which
    // `tighten_permissions`' `metadata("")` fails, so nothing is chmod-ed.
    assert_eq!(Path::new("keys.json").parent(), Some(Path::new("")));
    assert!(std::fs::metadata("").is_err());
    // "./keys.json": parent is ".", the current working directory.
    assert_eq!(Path::new("./keys.json").parent(), Some(Path::new(".")));
    assert_eq!(Path::new("../keys.json").parent(), Some(Path::new("..")));
}

/// A key file that already exists with loose permissions should still be
/// tightened (this is the part of the behaviour worth keeping).
#[test]
fn loose_key_file_is_still_tightened() {
    let (shared, config) = dirs("loose-file");
    let key_file = shared.join("keys.json");
    std::fs::write(&key_file, "{}").unwrap();
    std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o644)).unwrap();
    let store = open(&config, &key_file);
    assert_eq!(store.psk(1).unwrap(), None);
    assert_eq!(mode(&key_file), 0o600);
}
