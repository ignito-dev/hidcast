//! The single command path into the USB HID side.
//!
//! Every report source (test mode now, the BLE session in Phase 2) sends
//! [`HidCommand`]s into [`HID_CMDS`]. The dispatcher routes them into one
//! pending queue per HID interface, each drained by its own writer task, so a
//! host that never polls one interface (e.g. a BIOS that ignores the mouse)
//! can't block the others.
//!
//! Failsafes: [`release_all`] is called on USB reset/suspend, on link loss
//! ([`link_lost`]) and by the link watchdog when the active link stops
//! feeding within `LINK_TIMEOUT_MS`. It is synchronous and bumps the release
//! [`Epoch`]: every command is tagged with the epoch at submission and the
//! dispatcher drops stale ones, so a command accepted before a release can
//! never be applied after it (embassy may run the dispatcher after the
//! releasing task, e.g. with a key-down still sitting in [`HID_CMDS`]).

use core::cell::RefCell;

use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, with_timeout};
use hidcast_proto::hid::{KeyboardReport, MouseReport};
use hidcast_proto::msg::{HostMsg, LINK_TIMEOUT_MS};

use crate::report::{CtlQueue, CtlReport, Epoch, KbQueue, MouseQueue};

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

/// A command plus the release epoch it was accepted in.
#[derive(Clone, Copy)]
struct Tagged {
    epoch: u32,
    cmd: HidCommand,
}

static HID_CMDS: Channel<Cs, Tagged, 32> = Channel::new();
static EPOCH: Epoch = Epoch::new();

/// The current release epoch. Take it when a command is *accepted* (e.g. a
/// frame authenticated) and pass it to [`submit`].
pub fn epoch() -> u32 {
    EPOCH.current()
}

/// Queue `cmd` for USB. Dropped if a release-all happened since `epoch`
/// was taken (also while waiting here for room).
pub async fn submit(epoch: u32, cmd: HidCommand) {
    if EPOCH.is_current(epoch) {
        HID_CMDS.send(Tagged { epoch, cmd }).await;
    }
}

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
/// pending, including commands still in [`HID_CMDS`] (via the epoch).
/// Synchronous so USB event handlers can call it directly.
pub fn release_all() {
    EPOCH.bump();
    clear_queues();
}

/// The in-band `HostMsg::ReleaseAll`: already ordered with the commands
/// around it, so it must not invalidate the ones queued behind it.
fn clear_queues() {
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
        HidCommand::ReleaseAll => clear_queues(),
    }
}

#[embassy_executor::task]
pub async fn dispatcher() -> ! {
    loop {
        let t = HID_CMDS.receive().await;
        // No await between the check and the queue push.
        if EPOCH.is_current(t.epoch) {
            apply(t.cmd);
        }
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

/// Call on disconnect / handshake failure: releases everything right now
/// (synchronously, so nothing from the old session can follow) and disarms
/// the watchdog until the next feed.
pub fn link_lost() {
    release_all();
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
                Either::First(Err(_)) => {
                    release_all();
                    break;
                }
                // link_lost() already released.
                Either::Second(()) => break,
            }
        }
    }
}
