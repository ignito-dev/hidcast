//! HID interfaces: request handlers (GET/SET_PROTOCOL, GET/SET_IDLE,
//! GET/SET_REPORT) and one writer task per interface.
//!
//! embassy-usb's HID class forwards SET_PROTOCOL/GET_PROTOCOL to the
//! `RequestHandler`, but its default rejects Boot protocol, so the handlers
//! here track the protocol per interface. USB bus reset restores Report
//! protocol (HID 1.11 §7.2.6), done in `usb::DeviceHandler::reset`.

use core::cell::Cell;
use core::sync::atomic::{AtomicU8, AtomicU32, Ordering};

use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, with_timeout};
use embassy_usb::class::hid::{HidProtocolMode, HidWriter, ReportId, RequestHandler};
use embassy_usb::control::OutResponse;
use hidcast_proto::hid::MouseReport;

use super::UsbDriver;
use crate::cmd::{CTL, KB, MOUSE};
use crate::report::{self, Protocol};

type Cs = CriticalSectionRawMutex;

pub const KB_REPORT_LEN: usize = 8;
pub const MOUSE_MAX_LEN: usize = report::MOUSE_REPORT_LEN;
pub const CTL_MAX_LEN: usize = 3;

/// "Indefinite" idle rate (only send on change).
const IDLE_INFINITE: u32 = u32::MAX;
/// HID 1.11 §7.2.4: keyboards default to 500 ms, mice to indefinite.
const KB_IDLE_DEFAULT: u32 = 500;

pub static KB_PROTOCOL: AtomicU8 = AtomicU8::new(Protocol::Report as u8);
pub static MOUSE_PROTOCOL: AtomicU8 = AtomicU8::new(Protocol::Report as u8);
static KB_IDLE_MS: AtomicU32 = AtomicU32::new(KB_IDLE_DEFAULT);
static MOUSE_IDLE_MS: AtomicU32 = AtomicU32::new(IDLE_INFINITE);
static CTL_IDLE_MS: AtomicU32 = AtomicU32::new(IDLE_INFINITE);

/// Keyboard LED state set by the target PC (Num/Caps/Scroll...).
pub static KB_LEDS: AtomicU8 = AtomicU8::new(0);
/// Signalled on every LED change; the BLE session forwards it as `DeviceMsg::Leds`.
pub static KB_LEDS_CHANGED: Signal<Cs, u8> = Signal::new();

/// Last input reports handed to USB, for GET_REPORT.
static KB_LAST: Mutex<Cs, Cell<[u8; KB_REPORT_LEN]>> = Mutex::new(Cell::new([0; KB_REPORT_LEN]));
static MOUSE_BUTTONS: AtomicU8 = AtomicU8::new(0);

pub fn protocol(p: &AtomicU8) -> Protocol {
    Protocol::from_u8(p.load(Ordering::Relaxed))
}

/// Bus reset: back to power-on defaults.
pub fn reset_state() {
    KB_PROTOCOL.store(Protocol::Report as u8, Ordering::Relaxed);
    MOUSE_PROTOCOL.store(Protocol::Report as u8, Ordering::Relaxed);
    KB_IDLE_MS.store(KB_IDLE_DEFAULT, Ordering::Relaxed);
    MOUSE_IDLE_MS.store(IDLE_INFINITE, Ordering::Relaxed);
    CTL_IDLE_MS.store(IDLE_INFINITE, Ordering::Relaxed);
}

fn to_hid_mode(p: Protocol) -> HidProtocolMode {
    match p {
        Protocol::Boot => HidProtocolMode::Boot,
        Protocol::Report => HidProtocolMode::Report,
    }
}

fn store_protocol(slot: &AtomicU8, mode: HidProtocolMode) {
    let p = match mode {
        HidProtocolMode::Boot => Protocol::Boot,
        HidProtocolMode::Report => Protocol::Report,
    };
    slot.store(p as u8, Ordering::Relaxed);
}

fn set_idle(slot: &AtomicU32, id: Option<ReportId>, ms: u32) {
    // We only have one input report per boot interface; accept "all" and 0.
    if matches!(id, None | Some(ReportId::In(0))) {
        slot.store(ms, Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------- keyboard

pub struct KbHandler;

impl RequestHandler for KbHandler {
    fn get_report(&mut self, id: ReportId, buf: &mut [u8]) -> Option<usize> {
        match id {
            ReportId::In(0) if buf.len() >= KB_REPORT_LEN => {
                buf[..KB_REPORT_LEN].copy_from_slice(&KB_LAST.lock(|c| c.get()));
                Some(KB_REPORT_LEN)
            }
            ReportId::Out(0) if !buf.is_empty() => {
                buf[0] = KB_LEDS.load(Ordering::Relaxed);
                Some(1)
            }
            _ => None,
        }
    }

    fn set_report(&mut self, id: ReportId, data: &[u8]) -> OutResponse {
        match (id, data.first()) {
            (ReportId::Out(0), Some(&leds)) => {
                if KB_LEDS.swap(leds, Ordering::Relaxed) != leds {
                    KB_LEDS_CHANGED.signal(leds);
                }
                OutResponse::Accepted
            }
            _ => OutResponse::Rejected,
        }
    }

    fn get_protocol(&self) -> HidProtocolMode {
        to_hid_mode(protocol(&KB_PROTOCOL))
    }

    fn set_protocol(&mut self, mode: HidProtocolMode) -> OutResponse {
        crate::dlog!("kbd SET_PROTOCOL {:?}", mode);
        store_protocol(&KB_PROTOCOL, mode);
        super::STATUS_CHANGED.signal(());
        OutResponse::Accepted
    }

    fn get_idle_ms(&mut self, _id: Option<ReportId>) -> Option<u32> {
        Some(KB_IDLE_MS.load(Ordering::Relaxed))
    }

    fn set_idle_ms(&mut self, id: Option<ReportId>, ms: u32) {
        set_idle(&KB_IDLE_MS, id, ms);
    }
}

#[embassy_executor::task]
pub async fn kb_writer(mut w: HidWriter<'static, UsbDriver, KB_REPORT_LEN>) -> ! {
    let mut last = [0u8; KB_REPORT_LEN];
    loop {
        w.ready().await;
        let bytes = match KB.take(|q| q.pop()) {
            Some(r) => r.to_boot_bytes(),
            None => {
                // Nothing pending. With a finite idle rate the host wants the
                // current report repeated every `idle` ms (some BIOSes do).
                let idle = KB_IDLE_MS.load(Ordering::Relaxed);
                if idle == IDLE_INFINITE {
                    KB.wait().await;
                    continue;
                }
                match with_timeout(Duration::from_millis(idle as u64), KB.wait()).await {
                    Ok(()) => continue,
                    Err(_) => last,
                }
            }
        };
        // Boot and report formats are identical for this keyboard, so the
        // protocol only matters for GET_PROTOCOL.
        if w.write(&bytes).await.is_ok() {
            last = bytes;
            KB_LAST.lock(|c| c.set(bytes));
        }
    }
}

// ------------------------------------------------------------------- mouse

pub struct MouseHandler;

impl RequestHandler for MouseHandler {
    fn get_report(&mut self, id: ReportId, buf: &mut [u8]) -> Option<usize> {
        if id != ReportId::In(0) {
            return None;
        }
        let buttons = MOUSE_BUTTONS.load(Ordering::Relaxed);
        let still = MouseReport { buttons, ..report::MOUSE_RELEASED };
        let n = match protocol(&MOUSE_PROTOCOL) {
            Protocol::Boot => {
                let b = report::mouse_boot_bytes(&still);
                buf.get_mut(..b.len())?.copy_from_slice(&b);
                b.len()
            }
            Protocol::Report => {
                let b = report::mouse_report_bytes(&still);
                buf.get_mut(..b.len())?.copy_from_slice(&b);
                b.len()
            }
        };
        Some(n)
    }

    fn get_protocol(&self) -> HidProtocolMode {
        to_hid_mode(protocol(&MOUSE_PROTOCOL))
    }

    fn set_protocol(&mut self, mode: HidProtocolMode) -> OutResponse {
        crate::dlog!("mouse SET_PROTOCOL {:?}", mode);
        store_protocol(&MOUSE_PROTOCOL, mode);
        OutResponse::Accepted
    }

    fn get_idle_ms(&mut self, _id: Option<ReportId>) -> Option<u32> {
        Some(MOUSE_IDLE_MS.load(Ordering::Relaxed))
    }

    fn set_idle_ms(&mut self, id: Option<ReportId>, ms: u32) {
        // Stored for GET_IDLE only: repeating a relative report would move
        // the pointer again.
        set_idle(&MOUSE_IDLE_MS, id, ms);
    }
}

#[embassy_executor::task]
pub async fn mouse_writer(mut w: HidWriter<'static, UsbDriver, MOUSE_MAX_LEN>) -> ! {
    loop {
        w.ready().await;
        let Some(mut r) = MOUSE.take(|q| q.pop()) else {
            MOUSE.wait().await;
            continue;
        };
        // Split large deltas into as many reports as the current protocol
        // needs (boot: ±127 per axis).
        loop {
            let proto = protocol(&MOUSE_PROTOCOL);
            let chunk = r.take_chunk(report::mouse_chunk_limit(proto));
            let res = match proto {
                Protocol::Boot => w.write(&report::mouse_boot_bytes(&chunk)).await,
                Protocol::Report => w.write(&report::mouse_report_bytes(&chunk)).await,
            };
            MOUSE_BUTTONS.store(chunk.buttons, Ordering::Relaxed);
            if res.is_err() || !r.has_motion() {
                break;
            }
        }
    }
}

// ------------------------------------------------- consumer/system control

pub struct CtlHandler;

impl RequestHandler for CtlHandler {
    fn get_report(&mut self, id: ReportId, buf: &mut [u8]) -> Option<usize> {
        let r = match id {
            ReportId::In(report::REPORT_ID_CONSUMER) => report::CtlReport::Consumer(0),
            ReportId::In(report::REPORT_ID_SYSTEM) => report::CtlReport::System(0),
            _ => return None,
        };
        let mut b = [0u8; CTL_MAX_LEN];
        let n = r.encode(&mut b);
        buf.get_mut(..n)?.copy_from_slice(&b[..n]);
        Some(n)
    }

    // Not a boot interface: default protocol handling (Report only) is right.

    fn get_idle_ms(&mut self, _id: Option<ReportId>) -> Option<u32> {
        Some(CTL_IDLE_MS.load(Ordering::Relaxed))
    }

    fn set_idle_ms(&mut self, id: Option<ReportId>, ms: u32) {
        if id.is_none() {
            CTL_IDLE_MS.store(ms, Ordering::Relaxed);
        }
    }
}

#[embassy_executor::task]
pub async fn ctl_writer(mut w: HidWriter<'static, UsbDriver, CTL_MAX_LEN>) -> ! {
    loop {
        w.ready().await;
        let Some(r) = CTL.take(|q| q.pop()) else {
            CTL.wait().await;
            continue;
        };
        let mut b = [0u8; CTL_MAX_LEN];
        let n = r.encode(&mut b);
        let _ = w.write(&b[..n]).await;
    }
}
