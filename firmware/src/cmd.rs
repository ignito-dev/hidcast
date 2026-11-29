//! The single command path into the USB HID side.
//!
//! Every report source (test mode now, the BLE session in Phase 2) sends
//! [`HidCommand`]s into [`HID_CMDS`]. The dispatcher routes them into one
//! pending queue per HID interface, each drained by its own writer task, so a
//! host that never polls one interface (e.g. a BIOS that ignores the mouse)
//! can't block the others.
//!
//! Failsafes: [`release_all`] is called on USB reset/suspend and by the link
//! watchdog when the active link stops feeding within `LINK_TIMEOUT_MS`.

use core::cell::RefCell;

use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, with_timeout};
use hidcast_proto::hid::{KeyboardReport, MouseReport};
use hidcast_proto::msg::{HostMsg, LINK_TIMEOUT_MS};

use crate::report::{CtlQueue, CtlReport, KbQueue, MouseQueue};

type Cs = CriticalSectionRawMutex;

/// HID-affecting subset of [`HostMsg`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HidCommand {
    Keyboard(KeyboardReport),
    Mouse(MouseReport),
    Consumer(u16),
    System(u8),
    ReleaseAll,
}

impl HidCommand {
    /// Map a decrypted link message to a HID command (None for non-HID msgs).
    pub fn from_host_msg(m: &HostMsg) -> Option<Self> {
        Some(match *m {
            HostMsg::Keyboard(r) => HidCommand::Keyboard(r),
            HostMsg::Mouse(r) => HidCommand::Mouse(r),
            HostMsg::Consumer(u) => HidCommand::Consumer(u),
            HostMsg::System(u) => HidCommand::System(u),
            HostMsg::ReleaseAll => HidCommand::ReleaseAll,
            _ => return None,
        })
    }
}

pub static HID_CMDS: Channel<Cs, HidCommand, 32> = Channel::new();

/// A pending-report queue plus a wakeup for its writer task.
pub struct Mailbox<Q> {
    q: Mutex<Cs, RefCell<Q>>,
    wake: Signal<Cs, ()>,
}

impl<Q> Mailbox<Q> {
    pub const fn new(q: Q) -> Self {
        Self { q: Mutex::new(RefCell::new(q)), wake: Signal::new() }
    }

    pub fn with<R>(&self, f: impl FnOnce(&mut Q) -> R) -> R {
        let r = self.q.lock(|q| f(&mut q.borrow_mut()));
        self.wake.signal(());
        r
    }

    /// Pop without signalling.
    pub fn take<T>(&self, f: impl FnOnce(&mut Q) -> Option<T>) -> Option<T> {
        self.q.lock(|q| f(&mut q.borrow_mut()))
    }

    /// Inspect without signalling.
    pub fn peek<R>(&self, f: impl FnOnce(&Q) -> R) -> R {
        self.q.lock(|q| f(&q.borrow()))
    }

    pub async fn wait(&self) {
        self.wake.wait().await
    }
}

pub static KB: Mailbox<KbQueue> = Mailbox::new(KbQueue::new());
pub static MOUSE: Mailbox<MouseQueue> = Mailbox::new(MouseQueue::new());
pub static CTL: Mailbox<CtlQueue> = Mailbox::new(CtlQueue::new());

/// Release every key and button on every interface, dropping anything
/// pending. Synchronous so USB event handlers can call it directly.
pub fn release_all() {
    KB.with(|q| q.release_all());
    MOUSE.with(|q| q.release_all());
    CTL.with(|q| q.release_all());
}

/// True once every command sent so far has left [`HID_CMDS`] and every
/// per-interface queue has been handed to the USB endpoints.
pub fn hid_drained() -> bool {
    HID_CMDS.is_empty()
        && KB.peek(|q| q.is_empty())
        && MOUSE.peek(|q| q.is_empty())
        && CTL.peek(|q| q.is_empty())
}

fn apply(c: HidCommand) {
    match c {
        HidCommand::Keyboard(r) => KB.with(|q| q.push(r)),
        HidCommand::Mouse(m) => MOUSE.with(|q| q.push(m)),
        HidCommand::Consumer(u) => CTL.with(|q| q.push(CtlReport::Consumer(u))),
        HidCommand::System(u) => CTL.with(|q| q.push(CtlReport::System(u))),
        HidCommand::ReleaseAll => release_all(),
    }
}

#[embassy_executor::task]
pub async fn dispatcher() -> ! {
    loop {
        apply(HID_CMDS.receive().await);
    }
}

// ------------------------------------------------------------ link failsafe

static LINK_FEED: Signal<Cs, ()> = Signal::new();
static LINK_LOST: Signal<Cs, ()> = Signal::new();

/// Call for every valid frame received on the link (BLE session).
/// The first feed arms the watchdog.
pub fn link_feed() {
    LINK_FEED.signal(());
}

/// Call on disconnect / handshake failure: releases everything immediately
/// and disarms the watchdog until the next feed.
pub fn link_lost() {
    LINK_LOST.signal(());
}

/// Releases everything if an active link stops feeding for LINK_TIMEOUT_MS.
#[embassy_executor::task]
pub async fn link_failsafe() -> ! {
    use embassy_futures::select::{Either, select};
    let timeout = Duration::from_millis(LINK_TIMEOUT_MS as u64);
    loop {
        // Disarmed: wait for the link to become active.
        LINK_FEED.wait().await;
        LINK_LOST.reset();
        // Armed.
        loop {
            match select(with_timeout(timeout, LINK_FEED.wait()), LINK_LOST.wait()).await {
                Either::First(Ok(())) => continue,
                Either::First(Err(_)) | Either::Second(()) => {
                    release_all();
                    break;
                }
            }
        }
    }
}
