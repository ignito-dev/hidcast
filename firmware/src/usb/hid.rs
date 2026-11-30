//! HID interfaces: request handlers (GET/SET_PROTOCOL, GET/SET_IDLE,
//! GET/SET_REPORT) and one writer task per interface.
//!
//! embassy-usb's HID class forwards SET_PROTOCOL/GET_PROTOCOL to the
//! `RequestHandler`, but its default rejects Boot protocol, so the handlers
//! here track the protocol per interface. USB bus reset restores Report
//! protocol (HID 1.11 §7.2.6), done in `usb::DeviceHandler::reset`.
//!
//! The writers take their reports from the outbox in `cmd` and tell it what
//! became of each one. Two properties of the nRF USB driver shape them:
//!
//! - A write waits until the endpoint is free and then loads the packet in
//!   one go; it returns before the target has collected anything. The only
//!   sign that the target took a packet is the endpoint accepting the next
//!   one. The keyboard writer uses that to confirm that a key release
//!   arrived (`delivery.rs` has the reasoning).
//! - Until the endpoint is free the write has done nothing, so a pending
//!   write can be dropped without a trace. That is how a release-all takes
//!   back a report that is still waiting (see [`write_report`]). It holds
//!   because every report here is a single packet: a larger one would be
//!   written packet by packet and could be cut off halfway.

use core::cell::Cell;
use core::sync::atomic::{AtomicU8, AtomicU32, Ordering};

use embassy_futures::select::{Either, select};
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, with_timeout};
use embassy_usb::class::hid::{HidProtocolMode, HidWriter, ReportId, RequestHandler};
use embassy_usb::control::OutResponse;
use hidcast_proto::hid::{KeyboardReport, MouseReport};

use super::UsbDriver;
use crate::cmd::{self, Iface, KbStep, Token};
use crate::report::{self, Protocol};

type Cs = CriticalSectionRawMutex;

pub const KB_REPORT_LEN: usize = 8;
pub const MOUSE_MAX_LEN: usize = report::MOUSE_REPORT_LEN;
pub const CTL_MAX_LEN: usize = 3;

// One packet per report: what makes dropping a pending write safe.
const _: () = assert!(KB_REPORT_LEN <= super::EP_SIZE as usize);
const _: () = assert!(MOUSE_MAX_LEN <= super::EP_SIZE as usize);
const _: () = assert!(CTL_MAX_LEN <= super::EP_SIZE as usize);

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

/// Hand the report taken with `token` to the endpoint, unless a release-all
/// voids it first. Returns whether the endpoint took it.
async fn write_report<const N: usize>(
    w: &mut HidWriter<'static, UsbDriver, N>,
    iface: Iface,
    token: Token,
    bytes: &[u8],
) -> bool {
    let res = loop {
        // The wake-up is polled first. A release-all and the endpoint coming
        // free can both happen before this task runs again, and the release
        // has to win: polling the write would load the report.
        match select(cmd::woken(iface), w.write(bytes)).await {
            Either::First(()) => {
                if !cmd::current(iface, token) {
                    return false;
                }
                // Woken for something else (a report queued behind this
                // one): start the write again, nothing was lost.
            }
            Either::Second(res) => break res,
        }
    };
    match res {
        Ok(()) => cmd::loaded(iface, token),
        // The endpoint was disabled: bus reset or deconfiguration.
        Err(_) => cmd::failed(iface, token),
    }
    res.is_ok()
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
    // The report the endpoint took last.
    let mut last = [0u8; KB_REPORT_LEN];
    loop {
        w.ready().await;
        match cmd::kb_next() {
            KbStep::Report(r, token) => {
                // Boot and report formats are identical for this keyboard,
                // so the protocol only matters for GET_PROTOCOL.
                let bytes = r.to_boot_bytes();
                if write_report(&mut w, Iface::Keyboard, token, &bytes).await {
                    last = bytes;
                    KB_LAST.lock(|c| c.set(bytes));
                }
            }
            // Only ever asked for while the all-released report is the one
            // the endpoint took last. Spelled out rather than taken from
            // `last`: a key-down must never be repeated on our own account,
            // a host may read that as the key repeating.
            KbStep::Confirm => kb_repeat(&mut w, &KeyboardReport::EMPTY.to_boot_bytes()).await,
            KbStep::Idle => {
                // With a finite idle rate the host wants the current report
                // repeated every `idle` ms (some BIOSes do).
                let idle = KB_IDLE_MS.load(Ordering::Relaxed);
                if idle == IDLE_INFINITE {
                    cmd::woken(Iface::Keyboard).await;
                } else if with_timeout(Duration::from_millis(idle as u64), cmd::woken(Iface::Keyboard)).await.is_err() {
                    kb_repeat(&mut w, &last).await;
                }
            }
            KbStep::Hold => cmd::woken(Iface::Keyboard).await,
        }
    }
}

/// Offer the target the report it was sent last, once more: an idle-rate
/// repeat, or the all-released report for a waiting `Sync`. The endpoint
/// taking it proves that the target collected the original. Given up as
/// soon as there is news for the keyboard: a new report must not wait behind
/// a repeat, and proves the same thing when the endpoint takes it.
async fn kb_repeat(w: &mut HidWriter<'static, UsbDriver, KB_REPORT_LEN>, last: &[u8; KB_REPORT_LEN]) {
    if let Either::Second(Ok(())) = select(cmd::woken(Iface::Keyboard), w.write(last)).await {
        cmd::kb_confirmed();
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
        // A large movement takes as many reports as the current protocol
        // needs (boot: ±127 per axis), one per turn of this loop. What is
        // not sent yet stays in the queue, where a release-all drops it;
        // only the one report in hand needs taking back.
        let proto = protocol(&MOUSE_PROTOCOL);
        let Some((chunk, token)) = cmd::mouse_next(report::mouse_chunk_limit(proto)) else {
            cmd::woken(Iface::Mouse).await;
            continue;
        };
        let sent = match proto {
            Protocol::Boot => write_report(&mut w, Iface::Mouse, token, &report::mouse_boot_bytes(&chunk)).await,
            Protocol::Report => write_report(&mut w, Iface::Mouse, token, &report::mouse_report_bytes(&chunk)).await,
        };
        if sent {
            MOUSE_BUTTONS.store(chunk.buttons, Ordering::Relaxed);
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
        let Some((r, token)) = cmd::ctl_next() else {
            cmd::woken(Iface::Control).await;
            continue;
        };
        let mut b = [0u8; CTL_MAX_LEN];
        let n = r.encode(&mut b);
        write_report(&mut w, Iface::Control, token, &b[..n]).await;
    }
}
