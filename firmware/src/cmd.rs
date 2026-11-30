//! The single command path into the USB HID side.
//!
//! Every report source (the BLE session, plus the bring-up test mode in dev
//! builds) sends [`HidCommand`]s into [`HID_CMDS`]. The dispatcher routes
//! them into the [`Outbox`]: one pending queue per HID interface, each
//! drained by its own writer task, so a host that never polls one interface
//! (e.g. a BIOS that ignores the mouse) can't block the others. A `Sync`
//! takes the same path, which puts it in order with the reports around it;
//! the outbox decides when (and whether) it is acknowledged, see
//! `delivery.rs`.
//!
//! Failsafes: everything is released when the target stops listening (USB
//! reset, suspend, deconfiguration, power loss: [`set_listening`]), on link
//! loss ([`link_lost`]) and by the link watchdog when the active link stops
//! feeding within `LINK_TIMEOUT_MS`. A release is synchronous and bumps the
//! release [`Epoch`]: every command is tagged with the epoch at submission
//! and the dispatcher drops stale ones, so a command accepted before a
//! release can never be applied after it (embassy may run the dispatcher
//! after the releasing task, e.g. with a key-down still sitting in
//! [`HID_CMDS`]). It also voids the report each writer is waiting to hand to
//! its endpoint, and wakes the writers so they notice.

use core::cell::RefCell;

use embassy_futures::select::{Either, select};
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer, with_timeout};
use hidcast_proto::hid::{KeyboardReport, MouseReport};
use hidcast_proto::msg::{HostMsg, LINK_TIMEOUT_MS};

pub use crate::delivery::{Iface, KbStep, Token};
use crate::delivery::{Outbox, Release, SyncPoll};
use crate::report::{CtlReport, Epoch};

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

#[derive(Clone, Copy)]
enum Cmd {
    Hid(HidCommand),
    /// `HostMsg::Sync(n)`: asks about the commands queued before it.
    Sync(u32),
}

/// A command plus the release epoch it was accepted in.
#[derive(Clone, Copy)]
struct Tagged {
    epoch: u32,
    cmd: Cmd,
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
    send(epoch, Cmd::Hid(cmd)).await;
}

/// Queue a `Sync` behind the commands submitted so far. [`next_sync_ack`]
/// yields `n` once those have reached the target. It never does if they
/// were thrown away instead, e.g. by a release-all since `epoch` was taken.
pub async fn submit_sync(epoch: u32, n: u32) {
    send(epoch, Cmd::Sync(n)).await;
}

async fn send(epoch: u32, cmd: Cmd) {
    if EPOCH.is_current(epoch) {
        HID_CMDS.send(Tagged { epoch, cmd }).await;
    } else {
        discard(cmd);
    }
}

/// `cmd` was overtaken by a failsafe release and is dropped. For a report
/// the outbox has to know: a `Sync` behind it must not be acknowledged. (A
/// `Sync` is simply not answered, and a ReleaseAll has just been done.)
fn discard(cmd: Cmd) {
    if matches!(cmd, Cmd::Hid(c) if c != HidCommand::ReleaseAll) {
        outbox(|o, _| o.discarded());
    }
}

static OUTBOX: Mutex<Cs, RefCell<Outbox>> = Mutex::new(RefCell::new(Outbox::new()));
/// One per interface: something changed that its writer has to look at.
static WAKE: [Signal<Cs, ()>; 3] = [Signal::new(), Signal::new(), Signal::new()];
/// Something changed that may decide a waiting `Sync`.
static SYNC_EVENT: Signal<Cs, ()> = Signal::new();

fn outbox<R>(f: impl FnOnce(&mut Outbox, u64) -> R) -> R {
    let now = Instant::now().as_millis();
    OUTBOX.lock(|o| f(&mut o.borrow_mut(), now))
}

/// [`outbox`] for changes a waiting `Sync` may depend on.
fn update<R>(f: impl FnOnce(&mut Outbox, u64) -> R) -> R {
    let (r, waiting) = outbox(|o, now| {
        let r = f(o, now);
        (r, o.sync_waiting())
    });
    if waiting {
        SYNC_EVENT.signal(());
    }
    r
}

fn wake(iface: Iface) {
    WAKE[iface as usize].signal(());
}

fn wake_all() {
    for w in &WAKE {
        w.signal(());
    }
}

/// Failsafe: release every key and button on every interface, dropping
/// anything pending, including commands still in [`HID_CMDS`] (via the
/// epoch) and the report each writer is holding. Synchronous.
fn release_all() {
    EPOCH.bump();
    update(|o, now| o.release_all(Release::Failsafe, now));
    wake_all();
}

/// The USB side reports whether the target takes reports (configured and
/// not suspended). Not listening is a failsafe release, and reports that
/// arrive until it listens again are dropped rather than kept for later.
/// Synchronous so USB event handlers can call it directly.
pub fn set_listening(listening: bool) {
    if !listening {
        EPOCH.bump();
    }
    update(|o, now| o.set_listening(listening, now));
    wake_all();
}

/// True once every command sent so far has left [`HID_CMDS`] and every
/// per-interface queue has been handed to the USB endpoints.
pub fn hid_drained() -> bool {
    HID_CMDS.is_empty() && outbox(|o, _| o.handed_over())
}

fn apply(c: Cmd) {
    match c {
        Cmd::Hid(HidCommand::Keyboard(r)) => {
            update(|o, now| o.keyboard(r, now));
            wake(Iface::Keyboard);
        }
        Cmd::Hid(HidCommand::Mouse(m)) => {
            update(|o, now| o.mouse(m, now));
            wake(Iface::Mouse);
        }
        Cmd::Hid(HidCommand::Consumer(u)) => {
            update(|o, now| o.control(CtlReport::Consumer(u), now));
            wake(Iface::Control);
        }
        Cmd::Hid(HidCommand::System(u)) => {
            update(|o, now| o.control(CtlReport::System(u), now));
            wake(Iface::Control);
        }
        // In-band: already ordered with the commands around it, so unlike a
        // failsafe release it must not invalidate the ones queued behind it.
        Cmd::Hid(HidCommand::ReleaseAll) => {
            update(|o, now| o.release_all(Release::Host, now));
            wake_all();
        }
        Cmd::Sync(n) => {
            update(|o, now| o.sync(n, now));
            // It may be waiting for the keyboard's last report to be
            // collected, which only the writer can find out.
            wake(Iface::Keyboard);
        }
    }
}

#[embassy_executor::task]
pub async fn dispatcher() -> ! {
    loop {
        let t = HID_CMDS.receive().await;
        // No await between the check and the queue push.
        if EPOCH.is_current(t.epoch) {
            apply(t.cmd);
        } else {
            discard(t.cmd);
        }
    }
}

// ------------------------------------------------------------- HID writers

/// Resolves when something changed for `iface`'s writer: a report was
/// queued, everything was released, the target started listening, or (for
/// the keyboard) a `Sync` started waiting.
pub async fn woken(iface: Iface) {
    WAKE[iface as usize].wait().await
}

pub fn kb_next() -> KbStep {
    outbox(|o, _| o.kb_next())
}

/// The next mouse report, at most `limit` counts per axis.
pub fn mouse_next(limit: i16) -> Option<(MouseReport, Token)> {
    outbox(|o, _| o.mouse_next(limit))
}

pub fn ctl_next() -> Option<(CtlReport, Token)> {
    outbox(|o, _| o.ctl_next())
}

/// False once a release-all has voided the report taken with `token`: it
/// must not be handed to the endpoint any more.
pub fn current(iface: Iface, token: Token) -> bool {
    outbox(|o, _| o.current(iface, token))
}

/// The endpoint took the report.
pub fn loaded(iface: Iface, token: Token) {
    update(|o, now| o.loaded(iface, token, now));
}

/// The endpoint refused the report.
pub fn failed(iface: Iface, token: Token) {
    update(|o, now| o.failed(iface, token, now));
}

/// The keyboard endpoint took a repeat of the last report.
pub fn kb_confirmed() {
    update(|o, now| o.kb_confirmed(now));
}

// -------------------------------------------------------------------- Sync

/// The number of the next `Sync` to acknowledge. Waits for as long as it
/// takes; a `Sync` that cannot be acknowledged is dropped silently. Safe to
/// drop and call again: a number is only taken in the poll that returns it.
pub async fn next_sync_ack() -> u32 {
    loop {
        match outbox(|o, now| o.poll_sync(now)) {
            SyncPoll::Ack(n) => return n,
            SyncPoll::Idle => SYNC_EVENT.wait().await,
            SyncPoll::Wait(at) => {
                // One millisecond past `at`: the timer runs on ticks, and the
                // tick it fires on can still read as the millisecond before.
                select(SYNC_EVENT.wait(), Timer::at(Instant::from_millis(at + 1))).await;
            }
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
/// (synchronously, so nothing from the old session can follow), forgets the
/// session's unanswered `Sync`s and disarms the watchdog until the next feed.
pub fn link_lost() {
    EPOCH.bump();
    // What the old session still has in the channel is void now. Dropped
    // here rather than by the dispatcher, which would count the reports as
    // lost: that is true, but it must not be held against the next session.
    while HID_CMDS.try_receive().is_ok() {}
    update(|o, now| o.end_session(now));
    wake_all();
    LINK_LOST.signal(());
}

/// Releases everything if an active link stops feeding for LINK_TIMEOUT_MS.
#[embassy_executor::task]
pub async fn link_failsafe() -> ! {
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
