//! Bring-up test mode (feature `test-mode`): on the vendor TEST_TYPE request
//! the receiver types "HIDCast OK" + Enter, and with wValue=1 also moves the
//! mouse in a small square. Goes through the normal `HID_CMDS` path, the one
//! the BLE session uses, so it exercises the same queues and writers without
//! needing a link.

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Timer};
use hidcast_proto::hid::{KeyboardReport, MouseReport};

use crate::cmd::{self, HidCommand};
use crate::report::ascii_to_key;

const TEXT: &str = "HIDCast OK\n";
/// Per HID snapshot. Slow enough for a 10 ms-polling BIOS.
const KEY_STEP: Duration = Duration::from_millis(15);
const MOUSE_STEP: Duration = Duration::from_millis(10);

static REQUEST: Signal<CriticalSectionRawMutex, u16> = Signal::new();

pub fn request(mode: u16) {
    REQUEST.signal(mode);
}

async fn send(c: HidCommand) {
    cmd::submit(cmd::epoch(), c).await;
}

async fn type_str(s: &str) {
    for ch in s.chars() {
        let Some((modifiers, usage)) = ascii_to_key(ch) else { continue };
        // Press...
        send(HidCommand::Keyboard(KeyboardReport { modifiers, keys: [usage, 0, 0, 0, 0, 0] })).await;
        Timer::after(KEY_STEP).await;
        // ...and always release, so repeated characters ("OO") register twice.
        send(HidCommand::Keyboard(KeyboardReport::EMPTY)).await;
        Timer::after(KEY_STEP).await;
    }
}

async fn mouse_square() {
    const SIDE_STEPS: usize = 10;
    const STEP: i16 = 10;
    for (dx, dy) in [(STEP, 0), (0, STEP), (-STEP, 0), (0, -STEP)] {
        for _ in 0..SIDE_STEPS {
            send(HidCommand::Mouse(MouseReport { buttons: 0, dx, dy, wheel: 0, pan: 0 })).await;
            Timer::after(MOUSE_STEP).await;
        }
    }
}

#[embassy_executor::task]
pub async fn run() -> ! {
    loop {
        let mode = REQUEST.wait().await;
        type_str(TEXT).await;
        if mode == 1 {
            mouse_square().await;
        }
        send(HidCommand::ReleaseAll).await;
    }
}
