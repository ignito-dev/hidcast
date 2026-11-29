//! Interactive capture demo. **Grabs your real keyboard and mouse.**
//!
//! ```text
//! cargo run -p hidcast-capture --example capture_demo -- --i-understand [--hotkey "double-tap RAlt"] [--seconds 60]
//! ```
//!
//! Double-tap Right Alt (Right Option on a Mac) to grab. While grabbed, local
//! input is suppressed and the events that would go to the target are
//! printed. To release: double-tap again (enters the command layer), then
//! double-tap once more or press Esc, or wait 1.5 s; or just wait: a hard
//! watchdog releases the grab after 10 s no matter what. The demo exits after `--seconds` (default 60).

use std::sync::Arc;
use std::time::{Duration, Instant};

use hidcast_capture::{
    check_permissions, default_backend, secure_input_active, EventSink, HotkeyConfig, Output, Router, RouterConfig,
};

const MAX_GRAB: Duration = Duration::from_secs(10);

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.iter().any(|a| a == "--i-understand") {
        eprintln!(
            "This demo captures and can suppress your keyboard and mouse.\n\
             Grabs auto-release after {} s. Re-run with --i-understand to proceed.",
            MAX_GRAB.as_secs()
        );
        std::process::exit(2);
    }
    let arg = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let hotkey = match arg("--hotkey") {
        Some(s) => HotkeyConfig::parse(&s).unwrap_or_else(|e| {
            eprintln!("bad --hotkey: {e}");
            std::process::exit(2)
        }),
        None => HotkeyConfig::default(),
    };
    let run_for = Duration::from_secs(arg("--seconds").and_then(|s| s.parse().ok()).unwrap_or(60));

    #[cfg(target_os = "macos")]
    {
        let p = hidcast_capture::mac_permissions();
        println!("permissions: input monitoring={} accessibility={}", p.input_monitoring, p.accessibility);
        if !p.granted() {
            let p = hidcast_capture::mac_request_permissions();
            println!("after request: input monitoring={} accessibility={}", p.input_monitoring, p.accessibility);
        }
    }
    if let Err(e) = check_permissions() {
        eprintln!("{e}");
        std::process::exit(1);
    }
    if secure_input_active() {
        println!("warning: Secure Event Input is on (password field / terminal setting); keys won't be seen");
    }

    let cfg = RouterConfig { hotkey: hotkey.clone(), max_grab: Some(MAX_GRAB), ..Default::default() };
    let (router, outputs) = Router::new(cfg);
    let mouse = router.mouse();
    let mut backend = default_backend();
    if let Err(e) = backend.start(router.clone() as Arc<dyn EventSink>) {
        eprintln!("capture failed to start: {e}");
        std::process::exit(1);
    }
    println!("backend {} running for {} s. Hotkey: {hotkey}. Watchdog: {} s.", backend.name(), run_for.as_secs(), MAX_GRAB.as_secs());

    // Independent watchdog: drives timeouts even if no input arrives.
    {
        let r = router.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(50));
            r.tick(Instant::now());
        });
    }

    let start = Instant::now();
    let mut grabbed_at: Option<Instant> = None;
    let mut mouse_sum = (0i64, 0i64, 0i64, 0i64, 0u8);
    let mut last_mouse_print = Instant::now();
    while start.elapsed() < run_for {
        // Belt and braces on top of the router's own max_grab.
        if grabbed_at.is_some_and(|t| t.elapsed() > MAX_GRAB + Duration::from_secs(1)) {
            println!("demo watchdog: forcing release");
            router.force_release();
            let _ = backend.set_grab(false);
            grabbed_at = None;
        }
        let Ok(o) = outputs.recv_timeout(Duration::from_millis(100)) else {
            continue;
        };
        match o {
            Output::Engaged => {
                let _ = backend.set_grab(true);
                grabbed_at = Some(Instant::now());
                println!("== ENGAGED (input now suppressed locally) ==");
            }
            Output::Released(why) => {
                let _ = backend.set_grab(false);
                grabbed_at = None;
                println!("== RELEASED ({why:?}) ==");
            }
            Output::MouseDirty => {
                while let Some(r) = mouse.take() {
                    mouse_sum.0 += r.dx as i64;
                    mouse_sum.1 += r.dy as i64;
                    mouse_sum.2 += r.wheel as i64;
                    mouse_sum.3 += r.pan as i64;
                    mouse_sum.4 = r.buttons;
                }
                if last_mouse_print.elapsed() > Duration::from_millis(200) {
                    let (dx, dy, w, p, b) = mouse_sum;
                    println!("mouse: dx={dx} dy={dy} wheel={w} pan={p} buttons={b:#04x}");
                    mouse_sum = (0, 0, 0, 0, b);
                    last_mouse_print = Instant::now();
                }
            }
            other => println!("{other:?}"),
        }
    }
    router.force_release();
    let _ = backend.set_grab(false);
    backend.stop();
    println!("done");
}
