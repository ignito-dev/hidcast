//! With feature `embed-firmware` (default), embed every
//! `firmware/dist/hidcast-<board>.bin` that exists at build time (or from
//! `$HIDCAST_FIRMWARE_DIR`), plus its build flavor and version from the
//! `hidcast-<board>.flavor` / `.version` files next to it (the version falls
//! back to `firmware/Cargo.toml`). Without it (or with no files) the tables
//! are empty.

use std::path::PathBuf;

fn main() {
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("embedded_firmware.rs");
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    // Release packaging points this at firmware/dist/release (FLAVOR=release builds).
    println!("cargo:rerun-if-env-changed=HIDCAST_FIRMWARE_DIR");
    let dist = match std::env::var_os("HIDCAST_FIRMWARE_DIR") {
        Some(d) => PathBuf::from(d),
        None => manifest.join("../../firmware/dist"),
    };
    let mut code = String::from("pub static EMBEDDED: &[(&str, &[u8])] = &[\n");
    let mut flavors = String::from("pub static EMBEDDED_FLAVOR: &[(&str, &str)] = &[\n");
    let mut versions = String::from("pub static EMBEDDED_VERSION: &[(&str, &str)] = &[\n");
    let fw_toml = manifest.join("../../firmware/Cargo.toml");
    println!("cargo:rerun-if-changed={}", fw_toml.display());
    let crate_version = std::fs::read_to_string(&fw_toml).ok().and_then(|t| {
        t.lines().find_map(|l| l.trim().strip_prefix("version = \"").and_then(|v| v.strip_suffix('"')).map(str::to_owned))
    });
    if std::env::var_os("CARGO_FEATURE_EMBED_FIRMWARE").is_some() {
        println!("cargo:rerun-if-changed={}", dist.display());
        for b in hidcast_proto::board::ALL {
            let p = dist.join(format!("hidcast-{}.bin", b.name));
            println!("cargo:rerun-if-changed={}", p.display());
            if p.is_file() {
                let p = p.canonicalize().unwrap();
                code.push_str(&format!("    ({:?}, include_bytes!({:?})),\n", b.name, p.display().to_string()));
                let vf = dist.join(format!("hidcast-{}.version", b.name));
                println!("cargo:rerun-if-changed={}", vf.display());
                let v = std::fs::read_to_string(&vf).ok().map(|s| s.trim().to_owned()).or_else(|| crate_version.clone());
                if let Some(v) = v {
                    versions.push_str(&format!("    ({:?}, {:?}),\n", b.name, v));
                }
            }
            let f = dist.join(format!("hidcast-{}.flavor", b.name));
            println!("cargo:rerun-if-changed={}", f.display());
            if let Ok(fl) = std::fs::read_to_string(&f) {
                flavors.push_str(&format!("    ({:?}, {:?}),\n", b.name, fl.trim()));
            }
        }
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
fn windows_icon(manifest: &std::path::Path) {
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
