//! Locating the firmware image for a board.
//!
//! The app embeds the firmware for each board (feature `embed-firmware`, on by
//! default): the "bundled firmware" the window sets up and updates receivers
//! with. The CLI prefers `firmware/dist/` (or `--firmware`) when present.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use hidcast_flash::FlashImage;
use hidcast_proto::board::BoardProfile;
use hidcast_proto::usb::Flavor;

include!(concat!(env!("OUT_DIR"), "/embedded_firmware.rs"));

/// Firmware embedded at build time for `board`, if any.
pub fn embedded(board: &str) -> Option<&'static [u8]> {
    EMBEDDED.iter().find(|(b, _)| *b == board).map(|(_, d)| *d)
}

/// Version string embedded for `board` ("0.1.0").
pub fn embedded_version(board: &str) -> Option<&'static str> {
    EMBEDDED_VERSION.iter().find(|(b, _)| *b == board).map(|(_, v)| *v)
}

/// "0.1.0" → (0, 1, 0).
pub fn parse_version(v: &str) -> Option<(u8, u8, u8)> {
    let mut it = v.trim().split(['.', '-', '+']).map(|p| p.parse::<u8>());
    Some((it.next()?.ok()?, it.next()?.ok()?, it.next()?.ok()?))
}

/// The firmware bundled with this app for one board.
#[derive(Clone)]
pub struct Bundled {
    pub image: FlashImage,
    pub version: Option<(u8, u8, u8)>,
    pub flavor: Option<Flavor>,
}

/// The embedded firmware for `profile`, if this build has one.
pub fn bundled(profile: &BoardProfile) -> Option<Bundled> {
    let data = embedded(profile.name)?;
    let image = FlashImage::from_bin(data, profile.app_start).ok()?;
    let flavor = flavor(&image, &Source::Embedded, profile.name);
    Some(Bundled { image, version: embedded_version(profile.name).and_then(parse_version), flavor })
}

/// Build flavor of an image: the marker the firmware embeds, else the
/// `hidcast-<board>.flavor` file that `firmware/build.sh` writes next to the
/// `.bin` (or the embedded copy of it). `None` = can't tell.
pub fn flavor(img: &FlashImage, source: &Source, board: &str) -> Option<Flavor> {
    if let Some(f) = img.flavor() {
        return Some(f);
    }
    match source {
        Source::File(p) => std::fs::read_to_string(p.with_extension("flavor")).ok().and_then(|s| Flavor::parse(&s)),
        Source::Embedded => {
            EMBEDDED_FLAVOR.iter().find(|(b, _)| *b == board).and_then(|(_, f)| Flavor::parse(f))
        }
    }
}

/// Version of an image: the `hidcast-<board>.version` file next to it, or
/// the embedded copy. `None` = can't tell.
pub fn version(source: &Source, board: &str) -> Option<(u8, u8, u8)> {
    match source {
        Source::File(p) => std::fs::read_to_string(p.with_extension("version")).ok().as_deref().and_then(parse_version),
        Source::Embedded => embedded_version(board).and_then(parse_version),
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(parse_version("0.1.0"), Some((0, 1, 0)));
        assert_eq!(parse_version("1.2.3-rc1\n"), Some((1, 2, 3)));
        assert_eq!(parse_version("1.2"), None);
        assert_eq!(parse_version("x"), None);
    }

    #[test]
    fn version_file_next_to_the_image() {
        let d = std::env::temp_dir().join(format!("hidcast-fwver-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let bin = d.join("hidcast-nicenano.bin");
        assert_eq!(version(&Source::File(bin.clone()), "nicenano"), None);
        std::fs::write(d.join("hidcast-nicenano.version"), "0.3.1\n").unwrap();
        assert_eq!(version(&Source::File(bin), "nicenano"), Some((0, 3, 1)));
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn bundled_matches_tables() {
        for b in hidcast_proto::board::ALL {
            if let Some(f) = bundled(b) {
                assert!(hidcast_proto::board::is_supported(b.name), "{}: bundled but not supported", b.name);
                assert!(f.image.validate(b).is_ok(), "{}", b.name);
                assert!(f.version.is_some(), "{}: version embedded", b.name);
            }
        }
    }
}
