//! `hidcast` binary entry point. All logic lives in the library modules.
//!
//! `hidcast` with no subcommand (or `hidcast gui`) opens the app window;
//! every other subcommand is the CLI in [`cli`].
//!
//! Windows: a GUI program (no console window when double-clicked). Started
//! with arguments from a terminal, it attaches to that terminal's console
//! so the command-line output still shows.

#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod backup;
mod cli;
mod control;
mod controller;
mod desktop;
mod dongle;
mod firmware;
mod gui;
mod qr;
#[cfg(target_os = "linux")]
mod session_linux;
mod store;
#[cfg(test)] mod review_f0323d0_store_perms;

use std::ffi::OsString;

use clap::Parser;

fn init_logging(verbose: u8) {
    let level = match verbose {
        0 => log::LevelFilter::Warn,
        1 => log::LevelFilter::Debug,
        _ => log::LevelFilter::Trace,
    };
    env_logger::Builder::new().filter_level(level).parse_default_env().init();
}

/// Is this a GUI invocation? `hidcast [global options] [gui] [gui options]`.
/// Anything with another subcommand (or `--help` / `--version`) is the CLI.
fn gui_invocation(args: &[OsString]) -> Option<gui::GuiArgs> {
    if let Ok(g) = gui::GuiArgs::try_parse_from(args) {
        return Some(g);
    }
    let i = args.iter().skip(1).position(|a| a == "gui")? + 1;
    let mut rest = args.to_vec();
    rest.remove(i);
    match gui::GuiArgs::try_parse_from(&rest) {
        Ok(g) => Some(g),
        // `hidcast gui --bogus`: report it against the GUI's options.
        Err(e) => e.exit(),
    }
}

/// Windows: print to the terminal we were started from, if any.
#[cfg(windows)]
fn attach_console(args: &[OsString]) {
    if args.len() > 1 {
        use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        // Fails (harmlessly) when there is no parent console.
        let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
}

fn main() -> std::process::ExitCode {
    let args: Vec<OsString> = std::env::args_os().collect();
    #[cfg(windows)]
    attach_console(&args);
    let result = match gui_invocation(&args) {
        Some(g) => {
            // The app logs to a file in the log folder; development runs
            // (canned states, screenshots) to the terminal.
            let dev = g.gui_smoke_test.is_some() || g.gui_shots.is_some();
            if dev || !desktop::init_file_logging(g.verbose) {
                init_logging(g.verbose);
            }
            gui::run(g)
        }
        None => {
            let cli = cli::Cli::parse_from(&args);
            init_logging(cli.verbose);
            cli::run(cli)
        }
    };
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            log::error!("{e:#}");
            eprintln!("error: {e:#}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(v: &[&str]) -> Vec<OsString> {
        v.iter().map(Into::into).collect()
    }

    #[test]
    fn gui_or_cli() {
        assert!(gui_invocation(&os(&["hidcast"])).is_some());
        assert!(gui_invocation(&os(&["hidcast", "gui"])).is_some());
        assert!(gui_invocation(&os(&["hidcast", "-v", "gui", "-r", "bench-1"])).is_some());
        let g = gui_invocation(&os(&["hidcast", "--config-dir", "/tmp/x", "--gui-smoke-test"])).unwrap();
        assert_eq!(g.gui_smoke_test.as_deref(), Some("released"));
        let g = gui_invocation(&os(&["hidcast", "--gui-smoke-test=captured"])).unwrap();
        assert_eq!(g.gui_smoke_test.as_deref(), Some("captured"));
        for cli in [&["hidcast", "connect"][..], &["hidcast", "scan", "--timeout", "2"], &["hidcast", "receivers", "list"]] {
            assert!(gui_invocation(&os(cli)).is_none(), "{cli:?}");
        }
        assert!(gui_invocation(&os(&["hidcast", "--help"])).is_none());
    }
}
