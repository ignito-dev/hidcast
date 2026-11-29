//! With feature `embed-firmware`, embed every `firmware/dist/hidcast-<board>.bin`
//! that exists at build time (or from `$HIDCAST_FIRMWARE_DIR`). Without it (or with no files) the table is empty.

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
    if std::env::var_os("CARGO_FEATURE_EMBED_FIRMWARE").is_some() {
        println!("cargo:rerun-if-changed={}", dist.display());
        for b in hidcast_proto::board::ALL {
            let p = dist.join(format!("hidcast-{}.bin", b.name));
            println!("cargo:rerun-if-changed={}", p.display());
            if p.is_file() {
                let p = p.canonicalize().unwrap();
                code.push_str(&format!("    ({:?}, include_bytes!({:?})),\n", b.name, p.display().to_string()));
            }
        }
    }
    code.push_str("];\n");
    std::fs::write(out, code).unwrap();
}
