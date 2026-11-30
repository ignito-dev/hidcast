//! Generates `embedded_firmware.rs`: the receiver firmware bundled with the
//! app (feature `embed-firmware`, on by default), and checks what it bundles.
//!
//! The images come from `firmware/dist`, or from `$HIDCAST_FIRMWARE_DIR`; a
//! relative path there is taken from the workspace root, not from the
//! directory cargo runs this script in. For every board in
//! `hidcast_proto::board::SUPPORTED` the script takes `hidcast-<board>.bin`
//! and the `.flavor` / `.version` files `firmware/build.sh` writes next to
//! it. Images of other boards in that directory are not bundled.
//! Without the feature, or with no images, the tables are empty.
//!
//! What is bundled is what the app writes to receivers, so the script warns
//! (`cargo:warning`, one line per condition) when:
//!
//! - nothing is bundled, or some boards are missing;
//! - an image is not the version in `firmware/Cargo.toml`, or has no
//!   `.version` file (it then counts as that version);
//! - a `.flavor` file contradicts the marker in its image;
//! - a `--release` build bundles dev firmware, or firmware whose flavor it
//!   can't tell. Dev firmware obeys an unauthenticated USB request to enter
//!   the bootloader, where the computer it is plugged into can read the
//!   receiver's key.
//!
//! `HIDCAST_REQUIRE_RELEASE_FIRMWARE=1` (packaging and the release workflow
//! set it) fails the build instead, unless every supported board is bundled
//! as release firmware of the current version. That holds for any profile.
//!
//! The decisions are in [`check`] and [`resolve_dir`], which have unit tests
//! at the end of this file. Cargo doesn't run a build script's tests, so
//! everything that needs a dependency is `cfg(not(test))` and the tests
//! build on their own:
//!
//! ```sh
//! rustc --edition 2024 --test crates/hidcast-app/build.rs -o /tmp/build-rs-tests && /tmp/build-rs-tests
//! ```

use std::path::{Path, PathBuf};

/// `1`: fail the build unless every board is bundled as current release
/// firmware.
const STRICT_VAR: &str = "HIDCAST_REQUIRE_RELEASE_FIRMWARE";

const BUILD_RELEASE: &str = "`FLAVOR=release ./firmware/build.sh all`, then build the app with \
                             HIDCAST_FIRMWARE_DIR=firmware/dist/release";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flavor {
    Dev,
    Release,
}

/// One `hidcast-<board>.bin` that was found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Image {
    /// The flavor marker in the image itself.
    marker: Option<Flavor>,
    /// The `.flavor` file, if there is one and it says dev or release.
    flavor_file: Option<Flavor>,
    /// The `.version` file, trimmed.
    version: Option<String>,
}

impl Image {
    /// As the app decides it: the marker, else the file.
    fn flavor(&self) -> Option<Flavor> {
        self.marker.or(self.flavor_file)
    }
}

struct Policy<'a> {
    /// Feature `embed-firmware`.
    embed: bool,
    /// `[package] version` of `firmware/Cargo.toml`.
    current_version: Option<&'a str>,
    /// A `--release` build of the app.
    release_profile: bool,
    /// [`STRICT_VAR`] is set.
    strict: bool,
    /// The directory searched, for the messages.
    dir: &'a str,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Verdict {
    /// One line each, for `cargo:warning`.
    warnings: Vec<String>,
    /// Any of these fails the build.
    errors: Vec<String>,
}

/// Where the images are: `given` (`$HIDCAST_FIRMWARE_DIR`) if set, a
/// relative path counted from the workspace root; else `firmware/dist`.
fn resolve_dir(given: Option<&str>, workspace: &Path) -> PathBuf {
    match given.map(str::trim).filter(|g| !g.is_empty()) {
        Some(g) => workspace.join(g), // `join` keeps an absolute path as it is
        None => workspace.join("firmware").join("dist"),
    }
}

fn list(boards: &[&str]) -> String {
    boards.join(", ")
}

/// Judges what was found for each board (`None`: no image). Every finding is
/// a warning, or an error under [`Policy::strict`]; the two findings about
/// dev firmware are only made for a release build or under `strict`.
fn check(p: &Policy, boards: &[(&str, Option<Image>)]) -> Verdict {
    let mut found: Vec<String> = Vec::new();
    if !p.embed {
        // Asked for by turning the feature off: only strict mode objects.
        let errors = if p.strict {
            vec![format!("{STRICT_VAR} is set, but feature `embed-firmware` is off: this build bundles no receiver firmware")]
        } else {
            Vec::new()
        };
        return Verdict { warnings: Vec::new(), errors };
    }

    let missing: Vec<&str> = boards.iter().filter(|(_, i)| i.is_none()).map(|(b, _)| *b).collect();
    let images: Vec<(&str, &Image)> = boards.iter().filter_map(|(b, i)| i.as_ref().map(|i| (*b, i))).collect();
    if images.is_empty() {
        found.push(format!(
            "no receiver firmware is bundled (no hidcast-<board>.bin in {}): this build cannot set up or update \
             receivers. Build the firmware first: {BUILD_RELEASE} (or `./firmware/build.sh <board>` for development)",
            p.dir
        ));
    } else if !missing.is_empty() {
        found.push(format!(
            "no firmware is bundled for {} (no hidcast-<board>.bin in {}): this build cannot set up or update those \
             boards",
            list(&missing),
            p.dir
        ));
    }

    match p.current_version {
        Some(current) => {
            let stale: Vec<String> = images
                .iter()
                .filter_map(|(b, i)| i.version.as_deref().filter(|v| *v != current).map(|v| format!("{b} is {v}")))
                .collect();
            if !stale.is_empty() {
                found.push(format!(
                    "the bundled firmware is not the current version {current} (firmware/Cargo.toml): {}. Rebuild it \
                     with firmware/build.sh",
                    stale.join(", ")
                ));
            }
        }
        None if !images.is_empty() => {
            found.push("can't read the firmware version from firmware/Cargo.toml: the bundled images are not checked \
                        against it"
                .into());
        }
        None => {}
    }
    let unversioned: Vec<&str> = images.iter().filter(|(_, i)| i.version.is_none()).map(|(b, _)| *b).collect();
    if !unversioned.is_empty() {
        found.push(format!(
            "no hidcast-<board>.version file for {}: the app takes those images for version {}. Rebuild them with \
             firmware/build.sh",
            list(&unversioned),
            p.current_version.unwrap_or("unknown")
        ));
    }

    let contradicted: Vec<&str> = images
        .iter()
        .filter(|(_, i)| matches!((i.marker, i.flavor_file), (Some(m), Some(f)) if m != f))
        .map(|(b, _)| *b)
        .collect();
    if !contradicted.is_empty() {
        found.push(format!(
            "the .flavor file contradicts the image for {} (the image decides). Rebuild them with firmware/build.sh",
            list(&contradicted)
        ));
    }

    if p.release_profile || p.strict {
        let dev: Vec<&str> = images.iter().filter(|(_, i)| i.flavor() == Some(Flavor::Dev)).map(|(b, _)| *b).collect();
        if !dev.is_empty() {
            found.push(format!(
                "DEV firmware is bundled for {}. Dev firmware obeys an unauthenticated USB request to enter the \
                 bootloader, where the computer it is plugged into can read the receiver's key: never deploy it. \
                 Bundle release firmware instead: {BUILD_RELEASE}",
                list(&dev)
            ));
        }
        let unknown: Vec<&str> = images.iter().filter(|(_, i)| i.flavor().is_none()).map(|(b, _)| *b).collect();
        if !unknown.is_empty() {
            found.push(format!(
                "can't tell whether the firmware bundled for {} is a dev or a release build (no marker in the image, \
                 no .flavor file). Bundle release firmware: {BUILD_RELEASE}",
                list(&unknown)
            ));
        }
    }

    if p.strict { Verdict { warnings: Vec::new(), errors: found } } else { Verdict { warnings: found, errors: Vec::new() } }
}

#[cfg(not(test))]
fn main() {
    script::run();
}

/// Everything that touches the file system, the environment or a dependency.
#[cfg(not(test))]
mod script {
    use std::path::{Path, PathBuf};

    use super::{Flavor, Image, Policy, STRICT_VAR, check, resolve_dir};

    /// Overrides the directory the images are taken from.
    const DIR_VAR: &str = "HIDCAST_FIRMWARE_DIR";

    fn env(name: &str) -> Option<String> {
        std::env::var(name).ok()
    }

    /// Stop the build. Cargo shows the script's stderr.
    fn fail(errors: &[String]) -> ! {
        for e in errors {
            eprintln!("error: {e}");
        }
        std::process::exit(1);
    }

    fn flavor(f: hidcast_proto::usb::Flavor) -> Flavor {
        match f {
            hidcast_proto::usb::Flavor::Dev => Flavor::Dev,
            hidcast_proto::usb::Flavor::Release => Flavor::Release,
        }
    }

    fn read_trimmed(p: &Path) -> Option<String> {
        std::fs::read_to_string(p).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
    }

    pub fn run() {
        let out = PathBuf::from(env("OUT_DIR").unwrap()).join("embedded_firmware.rs");
        let manifest = PathBuf::from(env("CARGO_MANIFEST_DIR").unwrap());
        // crates/hidcast-app → the workspace root.
        let workspace = manifest.ancestors().nth(2).expect("crates/hidcast-app inside the workspace").to_path_buf();
        println!("cargo:rerun-if-changed=build.rs");
        println!("cargo:rerun-if-env-changed={DIR_VAR}");
        println!("cargo:rerun-if-env-changed={STRICT_VAR}");

        let embed = std::env::var_os("CARGO_FEATURE_EMBED_FIRMWARE").is_some();
        let strict = match env(STRICT_VAR).as_deref().map(str::trim) {
            None | Some("" | "0") => false,
            Some("1") => true,
            Some(other) => fail(&[format!("{STRICT_VAR} must be 1 (or 0 / unset), not {other:?}")]),
        };
        let given = env(DIR_VAR).filter(|g| !g.trim().is_empty());
        let dist = resolve_dir(given.as_deref(), &workspace);
        if embed
            && let Some(given) = &given
            && !dist.is_dir()
        {
            fail(&[format!("{DIR_VAR}={given}: {} is not a directory", dist.display())]);
        }

        let fw_toml = workspace.join("firmware").join("Cargo.toml");
        println!("cargo:rerun-if-changed={}", fw_toml.display());
        let current_version = std::fs::read_to_string(&fw_toml).ok().and_then(|t| {
            t.lines().find_map(|l| l.trim().strip_prefix("version = \"").and_then(|v| v.strip_suffix('"')).map(str::to_owned))
        });

        let mut code = String::from("pub static EMBEDDED: &[(&str, &[u8])] = &[\n");
        let mut flavors = String::from("pub static EMBEDDED_FLAVOR: &[(&str, &str)] = &[\n");
        let mut versions = String::from("pub static EMBEDDED_VERSION: &[(&str, &str)] = &[\n");
        let mut boards: Vec<(&str, Option<Image>)> = Vec::new();
        if embed {
            // Covers every file in it. While the directory is missing, cargo
            // runs the script on every build, so it notices when it appears.
            println!("cargo:rerun-if-changed={}", dist.display());
            for b in hidcast_proto::board::SUPPORTED {
                let bin = dist.join(format!("hidcast-{}.bin", b.name));
                let Ok(data) = std::fs::read(&bin) else {
                    boards.push((b.name, None));
                    continue;
                };
                let bin = bin.canonicalize().unwrap();
                code.push_str(&format!("    ({:?}, include_bytes!({:?})),\n", b.name, bin.display().to_string()));
                let flavor_text = read_trimmed(&dist.join(format!("hidcast-{}.flavor", b.name)));
                if let Some(f) = &flavor_text {
                    flavors.push_str(&format!("    ({:?}, {:?}),\n", b.name, f));
                }
                let version = read_trimmed(&dist.join(format!("hidcast-{}.version", b.name)));
                if let Some(v) = version.as_ref().or(current_version.as_ref()) {
                    versions.push_str(&format!("    ({:?}, {:?}),\n", b.name, v));
                }
                let image = Image {
                    marker: hidcast_proto::usb::Flavor::from_image_bytes(&data).map(flavor),
                    flavor_file: flavor_text.as_deref().and_then(hidcast_proto::usb::Flavor::parse).map(flavor),
                    version,
                };
                boards.push((b.name, Some(image)));
            }
        }

        let dir = dist.display().to_string();
        let policy = Policy {
            embed,
            current_version: current_version.as_deref(),
            release_profile: env("PROFILE").as_deref() == Some("release"),
            strict,
            dir: &dir,
        };
        let verdict = check(&policy, &boards);
        for w in &verdict.warnings {
            println!("cargo:warning={w}");
        }
        if !verdict.errors.is_empty() {
            let mut errors = verdict.errors;
            errors.push(format!("({STRICT_VAR} is set: the bundled firmware must be release builds of every board, at the current version)"));
            fail(&errors);
        }

        code.push_str("];\n");
        flavors.push_str("];\n");
        versions.push_str("];\n");
        code.push_str(&flavors);
        code.push_str(&versions);
        std::fs::write(out, code).unwrap();
        windows_icon(&manifest);
    }

    /// Windows: embed assets/icon/HIDCast.ico as icon resource 1, which GPUI
    /// loads for every window (and Explorer shows for the .exe). Needs a
    /// resource compiler: rc.exe with MSVC, `llvm-rc` when cross-checking.
    fn windows_icon(manifest: &Path) {
        if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
            return;
        }
        let ico = manifest.join("../../assets/icon/HIDCast.ico");
        println!("cargo:rerun-if-changed={}", ico.display());
        let ico = ico.canonicalize().expect("assets/icon/HIDCast.ico");
        let rc = PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("hidcast-icon.rc");
        let path = ico.display().to_string().replace('\\', "/");
        std::fs::write(&rc, format!("1 ICON \"{path}\"\n")).unwrap();
        embed_resource::compile(&rc, embed_resource::NONE).manifest_optional().unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOARDS: [&str; 3] = ["nicenano", "pca10059", "mdkdongle"];

    fn image(flavor: Flavor, version: &str) -> Option<Image> {
        Some(Image { marker: Some(flavor), flavor_file: Some(flavor), version: Some(version.into()) })
    }

    fn all(flavor: Flavor, version: &str) -> Vec<(&'static str, Option<Image>)> {
        BOARDS.iter().map(|b| (*b, image(flavor, version))).collect()
    }

    fn policy(release_profile: bool, strict: bool) -> Policy<'static> {
        Policy { embed: true, current_version: Some("2.1.0"), release_profile, strict, dir: "/ws/firmware/dist" }
    }

    const DEBUG: (bool, bool) = (false, false);
    const RELEASE: (bool, bool) = (true, false);

    fn run(mode: (bool, bool), boards: &[(&str, Option<Image>)]) -> Verdict {
        check(&policy(mode.0, mode.1), boards)
    }

    /// Exactly one finding, a warning, that contains every one of `needles`.
    #[track_caller]
    fn one_warning(v: &Verdict, needles: &[&str]) {
        assert!(v.errors.is_empty(), "{v:?}");
        assert_eq!(v.warnings.len(), 1, "{v:?}");
        for n in needles {
            assert!(v.warnings[0].contains(n), "{n:?} not in {:?}", v.warnings[0]);
        }
        assert!(!v.warnings[0].contains('\n'), "cargo:warning takes one line");
    }

    #[test]
    fn dir_relative_to_the_workspace() {
        let ws = Path::new("/ws");
        assert_eq!(resolve_dir(None, ws), Path::new("/ws/firmware/dist"));
        assert_eq!(resolve_dir(Some(""), ws), Path::new("/ws/firmware/dist"));
        assert_eq!(resolve_dir(Some("firmware/dist/release"), ws), Path::new("/ws/firmware/dist/release"));
        assert_eq!(resolve_dir(Some("/abs/fw"), ws), Path::new("/abs/fw"));
    }

    #[test]
    fn developer_builds_are_quiet() {
        // The fast loop: dev firmware in a debug build.
        assert_eq!(run(DEBUG, &all(Flavor::Dev, "2.1.0")), Verdict::default());
        assert_eq!(run(DEBUG, &all(Flavor::Release, "2.1.0")), Verdict::default());
        assert_eq!(run(RELEASE, &all(Flavor::Release, "2.1.0")), Verdict::default());
    }

    #[test]
    fn nothing_bundled_is_one_warning() {
        let none: Vec<_> = BOARDS.iter().map(|b| (*b, None)).collect();
        one_warning(&run(DEBUG, &none), &["no receiver firmware is bundled", "/ws/firmware/dist"]);
        one_warning(&run(RELEASE, &none), &["no receiver firmware is bundled"]);
    }

    #[test]
    fn missing_boards_are_named() {
        let mut b = all(Flavor::Dev, "2.1.0");
        b[1].1 = None;
        b[2].1 = None;
        one_warning(&run(DEBUG, &b), &["pca10059, mdkdongle", "/ws/firmware/dist"]);
    }

    #[test]
    fn stale_version_warns_in_every_profile() {
        let mut b = all(Flavor::Dev, "2.1.0");
        b[0].1 = image(Flavor::Dev, "2.0.0");
        one_warning(&run(DEBUG, &b), &["nicenano is 2.0.0", "current version 2.1.0"]);
        let mut b = all(Flavor::Release, "2.1.0");
        b[2].1 = image(Flavor::Release, "2.0.3");
        one_warning(&run(RELEASE, &b), &["mdkdongle is 2.0.3"]);
    }

    #[test]
    fn missing_version_file_warns() {
        let mut b = all(Flavor::Dev, "2.1.0");
        b[0].1.as_mut().unwrap().version = None;
        one_warning(&run(DEBUG, &b), &["nicenano", ".version", "2.1.0"]);
    }

    #[test]
    fn unreadable_firmware_manifest_warns() {
        let p = Policy { current_version: None, ..policy(false, false) };
        one_warning(&check(&p, &all(Flavor::Dev, "2.1.0")), &["firmware/Cargo.toml"]);
    }

    #[test]
    fn release_build_with_dev_firmware_warns() {
        one_warning(&run(RELEASE, &all(Flavor::Dev, "2.1.0")), &["DEV firmware", "nicenano, pca10059, mdkdongle"]);
        // One dev image among release ones is named alone.
        let mut b = all(Flavor::Release, "2.1.0");
        b[1].1 = image(Flavor::Dev, "2.1.0");
        let v = run(RELEASE, &b);
        one_warning(&v, &["DEV firmware is bundled for pca10059."]);
    }

    #[test]
    fn the_image_decides_the_flavor() {
        // A release .flavor file next to a dev image.
        let mut b = all(Flavor::Release, "2.1.0");
        b[0].1 = Some(Image { marker: Some(Flavor::Dev), flavor_file: Some(Flavor::Release), version: Some("2.1.0".into()) });
        let v = run(RELEASE, &b);
        assert_eq!(v.warnings.len(), 2, "{v:?}");
        assert!(v.warnings[0].contains(".flavor file contradicts the image for nicenano"));
        assert!(v.warnings[1].contains("DEV firmware is bundled for nicenano."));
        // Without a marker the file is believed, as the app does.
        b[0].1 = Some(Image { marker: None, flavor_file: Some(Flavor::Dev), version: Some("2.1.0".into()) });
        one_warning(&run(RELEASE, &b), &["DEV firmware is bundled for nicenano."]);
    }

    #[test]
    fn unknown_flavor_matters_only_for_release() {
        let mut b = all(Flavor::Release, "2.1.0");
        b[0].1 = Some(Image { marker: None, flavor_file: None, version: Some("2.1.0".into()) });
        assert_eq!(run(DEBUG, &b), Verdict::default());
        one_warning(&run(RELEASE, &b), &["can't tell", "nicenano"]);
    }

    #[test]
    fn strict_accepts_only_current_release_firmware_for_every_board() {
        for release_profile in [false, true] {
            let strict = (release_profile, true);
            assert_eq!(run(strict, &all(Flavor::Release, "2.1.0")), Verdict::default());

            let errors = |boards: &[(&str, Option<Image>)]| {
                let v = run(strict, boards);
                assert!(v.warnings.is_empty(), "strict mode has no warnings: {v:?}");
                assert!(!v.errors.is_empty());
                v.errors.join("\n")
            };
            // Dev firmware, also in a debug build.
            assert!(errors(&all(Flavor::Dev, "2.1.0")).contains("DEV firmware"));
            // A board missing.
            let mut b = all(Flavor::Release, "2.1.0");
            b[2].1 = None;
            assert!(errors(&b).contains("no firmware is bundled for mdkdongle"));
            // Nothing at all.
            let none: Vec<_> = BOARDS.iter().map(|b| (*b, None)).collect();
            assert!(errors(&none).contains("no receiver firmware is bundled"));
            // A stale image.
            let mut b = all(Flavor::Release, "2.1.0");
            b[2].1 = image(Flavor::Release, "2.0.0");
            assert!(errors(&b).contains("mdkdongle is 2.0.0"));
            // No version file, or no version to compare with.
            let mut b = all(Flavor::Release, "2.1.0");
            b[0].1.as_mut().unwrap().version = None;
            assert!(errors(&b).contains(".version"));
            let p = Policy { current_version: None, ..policy(release_profile, true) };
            assert!(!check(&p, &all(Flavor::Release, "2.1.0")).errors.is_empty());
            // Flavor unknown, or the file and the image disagree.
            let mut b = all(Flavor::Release, "2.1.0");
            b[0].1 = Some(Image { marker: None, flavor_file: None, version: Some("2.1.0".into()) });
            assert!(errors(&b).contains("can't tell"));
            b[0].1 = Some(Image { marker: Some(Flavor::Release), flavor_file: Some(Flavor::Dev), version: Some("2.1.0".into()) });
            assert!(errors(&b).contains("contradicts"));
        }
    }

    #[test]
    fn feature_off() {
        let off = |strict| Policy { embed: false, ..policy(true, strict) };
        assert_eq!(check(&off(false), &[]), Verdict::default());
        let v = check(&off(true), &[]);
        assert!(v.warnings.is_empty());
        assert!(v.errors[0].contains("embed-firmware"), "{v:?}");
    }
}
