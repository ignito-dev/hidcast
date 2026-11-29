//! Locating the firmware image for a board.
//!
//! TODO: release builds embed the firmware (feature `embed-firmware`, built in
//! CI); then `--firmware` becomes an override for development only.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use hidcast_flash::FlashImage;
use hidcast_proto::board::BoardProfile;

include!(concat!(env!("OUT_DIR"), "/embedded_firmware.rs"));

/// Firmware embedded at build time for `board`, if any.
pub fn embedded(board: &str) -> Option<&'static [u8]> {
    EMBEDDED.iter().find(|(b, _)| *b == board).map(|(_, d)| *d)
}

/// `firmware/dist/hidcast-<board>.bin`, relative to the current directory
/// or, failing that, to this source tree's repository root.
pub fn default_path(board: &str) -> PathBuf {
    let rel = Path::new("firmware").join("dist").join(format!("hidcast-{board}.bin"));
    if rel.exists() {
        return rel;
    }
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(&rel);
    if repo.exists() { repo } else { rel }
}

/// Where the image came from, for messages.
pub enum Source {
    File(PathBuf),
    Embedded,
}

impl std::fmt::Display for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Source::File(p) => write!(f, "{}", p.display()),
            Source::Embedded => write!(f, "<embedded>"),
        }
    }
}

/// Load the firmware for `profile`. Raw binaries are placed at `base`
/// (default: the profile's application start).
pub fn load(path: Option<&Path>, profile: &BoardProfile, base: Option<u32>) -> Result<(FlashImage, Source)> {
    let base = base.unwrap_or(profile.app_start);
    if let Some(p) = path {
        let img = FlashImage::load(p, base).with_context(|| format!("loading firmware {}", p.display()))?;
        return Ok((img, Source::File(p.to_path_buf())));
    }
    let p = default_path(profile.name);
    if p.exists() {
        let img = FlashImage::load(&p, base).with_context(|| format!("loading firmware {}", p.display()))?;
        return Ok((img, Source::File(p)));
    }
    if let Some(data) = embedded(profile.name) {
        return Ok((FlashImage::from_bin(data, base)?, Source::Embedded));
    }
    bail!(
        "no firmware for board `{}`: {} does not exist and none is embedded; build it or pass --firmware PATH",
        profile.name,
        p.display()
    )
}
