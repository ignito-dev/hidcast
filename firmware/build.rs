//! Selects the board's memory.x and checks it against the shared board
//! profile in hidcast-proto, so the linker layout can't drift from what the
//! host flasher assumes.

use std::{env, fs, path::PathBuf};

use hidcast_proto::board;

fn main() {
    let boards: Vec<&str> = ["nicenano", "pca10059", "mdkdongle"]
        .into_iter()
        .filter(|b| env::var_os(format!("CARGO_FEATURE_BOARD_{}", b.to_uppercase())).is_some())
        .collect();
    let name = match boards.as_slice() {
        [one] => *one,
        [] => panic!("enable exactly one board feature (board-nicenano, board-pca10059 or board-mdkdongle)"),
        _ => panic!(
            "more than one board feature enabled ({boards:?}); use --no-default-features --features board-<name>,..."
        ),
    };
    let profile = board::by_name(name).expect("board profile in hidcast-proto");

    let src = PathBuf::from(format!("boards/{name}/memory.x"));
    let text = fs::read_to_string(&src).expect("read memory.x");
    let (origin, length) = parse_flash(&text).expect("FLASH ORIGIN/LENGTH in memory.x");
    assert_eq!(origin, profile.app_start, "{name}: memory.x FLASH ORIGIN != profile app_start");
    assert_eq!(origin + length, profile.app_end, "{name}: memory.x FLASH end != profile app_end");
    assert!(profile.app_end <= profile.key_page, "{name}: app overlaps key page");

    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::write(out.join("memory.x"), &text).unwrap();
    println!("cargo:rustc-link-search={}", out.display());
    println!("cargo:rerun-if-changed=boards");
    println!("cargo:rerun-if-changed=build.rs");
}

/// Finds `FLASH : ORIGIN = 0x..., LENGTH = 0x...` (hex only, outside comments).
fn parse_flash(text: &str) -> Option<(u32, u32)> {
    let line = text.lines().map(str::trim).find(|l| l.starts_with("FLASH"))?;
    let hex_after = |key: &str| -> Option<u32> {
        let rest = &line[line.find(key)? + key.len()..];
        let rest = rest.trim_start_matches([' ', '=']).trim_start();
        let digits = rest.strip_prefix("0x")?;
        let end = digits.find(|c: char| !c.is_ascii_hexdigit()).unwrap_or(digits.len());
        u32::from_str_radix(&digits[..end], 16).ok()
    };
    Some((hex_after("ORIGIN")?, hex_after("LENGTH")?))
}
