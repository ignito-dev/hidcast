//! What becomes of queued reports on their way to USB, and from that, when a
//! `Sync` may be acknowledged.
//!
//! Pure logic like `report.rs` (no hardware access, time is passed in as
//! milliseconds): host unit tests live in
//! `crates/hidcast-proto/tests/firmware_delivery.rs`, which includes this
//! file. `cmd.rs` holds the one [`Outbox`] and wakes the tasks involved.
//!
//! # Model
//!
//! [`Outbox`] owns the three per-interface queues and counts, per interface,
//! the entries ever queued and the entries done with. Entries are finished in
//! order, so "everything queued before this `Sync`" is one number per
//! interface: the `Sync`'s ticket. The `Sync` is acknowledged when every
//! interface is done up to its ticket.
//!
//! "Done" should mean that the target has the report, and the USB driver
//! cannot say so directly: a write returns as soon as the endpoint has taken
//! the packet. What it does tell is that the endpoint only takes the next
//! packet after the target has collected the one it holds. So:
//!
//! - **Keyboard**: a report with a key or modifier down is done when the
//!   endpoint has taken it; the next report cannot be handed over before the
//!   target has collected it. The all-released report, where typing ends and
//!   nothing may follow, is done only when the endpoint takes another
//!   packet. If none comes and a `Sync` is waiting, the writer offers the
//!   all-released report a second time ([`KbStep::Confirm`]). So a `Sync`
//!   after a key release is acknowledged only once the target has collected
//!   every keyboard report up to and including that release: a job cannot
//!   end "done" with a key stuck down or a report left in the receiver.
//!
//!   Only the all-released report is ever repeated for this. A repeated
//!   key-down is what a HID idle rate produces, and there are hosts that
//!   turn those into key repeats.
//! - **Mouse, consumer/system control**: an entry is done when the endpoint
//!   has taken it. A BIOS typically reads the boot keyboard and nothing
//!   else, so these interfaces must not decide whether typing is
//!   acknowledged: one that has had a report waiting for [`STALL_MS`] without
//!   taking anything counts as not read by the target and is left out, until
//!   it moves again.
//!
//! A report that is thrown away instead of delivered (a release-all dropped
//! it, its queue overflowed, the target was not listening) must not be
//! acknowledged either. `Sync`s already waiting for it are forgotten, and
//! while the newest thing the host sent is such a report, new `Sync`s are not
//! registered. No reply is the only way to say no: hosts treat a missing
//! `SyncAck` as a failed step and release.
//!
//! All-released reports queued by a failsafe (link lost, watchdog, USB
//! events) are the receiver's own doing. They go out like everything else,
//! but no `Sync` waits for them: a session on a receiver without a target
//! must still get its acknowledgements.
//!
//! While the target is not listening (suspended, or the receiver is not
//! configured) the queues hold nothing but those all-released reports:
//! what the host sends is dropped on arrival, and nothing is handed to the
//! endpoints until the target is back.

use heapless::Deque;
use hidcast_proto::hid::{KeyboardReport, MouseReport};

use crate::report::{CtlQueue, CtlReport, KbQueue, MouseQueue, Push};

/// A mouse or control interface that has had a report waiting this long
/// without its endpoint taking anything is not being read by the target.
/// Well above the interval any target polls at (the endpoints ask for 1 ms).
/// Guessing wrong is cheap in both directions: an unread interface delays
/// one `Sync` by this much, once, and a slow one only loses its say over
/// `Sync`s until its endpoint takes the next report.
pub const STALL_MS: u64 = 100;

/// How long a `Sync` waits for the reports before it. Hosts give up after
/// one second by default; waiting longer here could only acknowledge a step
/// the host has already failed.
pub const SYNC_WAIT_MS: u64 = 1000;

/// `Sync`s that can wait at once. Hosts send the next one after the previous
/// was answered or timed out, so even two is unusual.
const MAX_SYNCS: usize = 8;

const IFACES: usize = 3;

/// A HID interface with its own queue, endpoint and writer task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Iface {
    Keyboard = 0,
    Mouse = 1,
    Control = 2,
}

/// Who asked for a release-all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Release {
    /// `HostMsg::ReleaseAll`, in order with the reports around it.
    Host,
    /// The receiver itself: link lost, link watchdog, target not listening.
    Failsafe,
}

/// Names the report a writer took with one of the `*_next` calls. A
/// release-all makes it stale: the report must then not be sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token(u32);

/// What the keyboard writer should do next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KbStep {
    /// Hand this report to the endpoint, then call [`Outbox::loaded`] (or
    /// [`Outbox::failed`]).
    Report(KeyboardReport, Token),
    /// A `Sync` is waiting to learn that the target collected the
    /// all-released report, the last thing it was sent: offer that report
    /// again, and call [`Outbox::kb_confirmed`] once the endpoint has taken
    /// it.
    Confirm,
    /// Nothing to send. Idle-rate repeats are welcome (and also go to
    /// [`Outbox::kb_confirmed`]).
    Idle,
    /// The target is not listening: send nothing at all.
    Hold,
}

/// Result of [`Outbox::poll_sync`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncPoll {
    /// No `Sync` is waiting.
    Idle,
    /// Send `SyncAck` with this number.
    Ack(u32),
    /// Not yet: ask again at this time, or when something happens.
    Wait(u64),
}

/// `pos` is at or past `target`, for counters that wrap.
fn at_or_past(pos: u32, target: u32) -> bool {
    (pos.wrapping_sub(target) as i32) >= 0
}

/// Progress of one interface. Entries are numbered in queue order: `queued`
/// is the number of the newest one, `done` that of the newest finished one.
struct Lane {
    /// Entries ever appended to the queue.
    queued: u32,
    /// Entries done with: delivered or discarded.
    done: u32,
    /// The newest entry that carries something the host sent (as opposed to
    /// a failsafe's all-released report). `Sync` tickets are taken from here.
    mark: u32,
    /// Bumped by every clear, to tell a writer its report is void.
    generation: u32,
    /// The report the writer holds and has not handed to the endpoint yet.
    flight: Option<Flight>,
    /// The endpoint has taken an entry that is not done until the target
    /// has collected it (see [`Flight::confirm`]).
    held: bool,
    /// Since when entries have been waiting without the endpoint taking
    /// anything. `None` when nothing is waiting.
    since: Option<u64>,
}

/// A report on its way from the queue to the endpoint.
#[derive(Clone, Copy)]
struct Flight {
    /// It is the last (or only) report of its entry; a long mouse movement
    /// goes out as several.
    completes_entry: bool,
    /// Its entry is done only when the target has collected it, not when
    /// the endpoint has taken it: the all-released keyboard report.
    confirm: bool,
}

impl Lane {
    const fn new() -> Self {
        Self { queued: 0, done: 0, mark: 0, generation: 0, flight: None, held: false, since: None }
    }

    fn unfinished(&self) -> bool {
        self.done != self.queued
    }

    fn reached(&self, ticket: u32) -> bool {
        at_or_past(self.done, ticket)
    }

    fn stalled(&self, now: u64) -> bool {
        self.since.is_some_and(|t| now.saturating_sub(t) >= STALL_MS)
    }

    /// Something the host sent is still queued or with the writer. (An entry
    /// the endpoint already holds is on its way out whatever happens.)
    fn host_report_waiting(&self) -> bool {
        !at_or_past(self.done.wrapping_add(self.held as u32), self.mark)
    }

    /// The endpoint took something: restart the stall clock.
    fn progressed(&mut self, now: u64) {
        self.since = self.unfinished().then_some(now);
    }

    /// The queue took a report from the host. True if a pending entry was
    /// discarded for it.
    fn accept(&mut self, push: Push, now: u64) -> bool {
        let overflowed = match push {
            Push::Merged => false,
            Push::Queued => {
                self.queued = self.queued.wrapping_add(1);
                false
            }
            // One entry out, one in. Counting the lost one as done keeps
            // `queued - done` equal to what is pending; that it was not the
            // oldest only matters to `Sync`s waiting here, and the caller
            // forgets those.
            Push::Overflowed => {
                self.queued = self.queued.wrapping_add(1);
                self.done = self.done.wrapping_add(1);
                true
            }
        };
        // Also when nothing was queued: the report then repeats or extends
        // the newest entry, which now stands for it.
        self.mark = self.queued;
        if self.since.is_none() && self.unfinished() {
            self.since = Some(now);
        }
        overflowed
    }

    /// The queue was cleared and `appended` all-released entries put in.
    /// Returns (entries were unfinished, something from the host was still
    /// waiting to go out).
    fn clear(&mut self, appended: u32, now: u64) -> (bool, bool) {
        let had = self.unfinished();
        let host = self.host_report_waiting();
        self.done = self.queued;
        self.generation = self.generation.wrapping_add(1);
        self.flight = None;
        self.held = false;
        self.queued = self.queued.wrapping_add(appended);
        // A clear is no progress: an interface that was stuck stays stuck.
        if !self.unfinished() {
            self.since = None;
        } else if !had {
            self.since = Some(now);
        }
        (had, host)
    }

    fn begin(&mut self, flight: Flight) -> Token {
        self.flight = Some(flight);
        Token(self.generation)
    }

    fn current(&self, token: Token) -> bool {
        token.0 == self.generation && self.flight.is_some()
    }

    /// The endpoint took the writer's report.
    fn loaded(&mut self, token: Token, now: u64) {
        if !self.current(token) {
            return;
        }
        let Some(flight) = self.flight.take() else { return };
        // Taking this packet means the target collected the one before.
        if self.held {
            self.held = false;
            self.done = self.done.wrapping_add(1);
        }
        if flight.completes_entry {
            if flight.confirm {
                self.held = true;
            } else {
                self.done = self.done.wrapping_add(1);
            }
        }
        self.progressed(now);
    }

    /// The endpoint took a repeat of the last report, so the target
    /// collected the original.
    fn confirmed(&mut self, now: u64) {
        if self.held {
            self.held = false;
            self.done = self.done.wrapping_add(1);
        }
        self.progressed(now);
    }

    /// The endpoint refused the writer's report. Returns whether something
    /// from the host was lost with it, or `None` if the report was void
    /// anyway.
    fn failed(&mut self, token: Token, now: u64) -> Option<bool> {
        if !self.current(token) {
            return None;
        }
        let host = self.host_report_waiting();
        // An endpoint only refuses when it is disabled, and then whatever it
        // held is gone too.
        let gone = self.flight.take().is_some_and(|f| f.completes_entry) as u32 + self.held as u32;
        self.held = false;
        self.done = self.done.wrapping_add(gone);
        self.progressed(now);
        Some(host)
    }
}

/// A `Sync` waiting for the reports that came before it.
#[derive(Clone, Copy)]
struct Waiter {
    n: u32,
    /// Per interface: the entry that has to be done.
    tickets: [u32; IFACES],
    deadline: u64,
}

/// The three report queues, what the writers did with their contents, and
/// the `Sync`s waiting on that.
pub struct Outbox {
    kb: KbQueue,
    mouse: MouseQueue,
    ctl: CtlQueue,
    lanes: [Lane; IFACES],
    syncs: Deque<Waiter, MAX_SYNCS>,
    /// The newest thing the host sent was thrown away, not delivered.
    lost: bool,
    /// The target is configured and awake.
    listening: bool,
}

impl Outbox {
    pub const fn new() -> Self {
        Self {
            kb: KbQueue::new(),
            mouse: MouseQueue::new(),
            ctl: CtlQueue::new(),
            lanes: [Lane::new(), Lane::new(), Lane::new()],
            syncs: Deque::new(),
            lost: false,
            listening: false,
        }
    }

    // ------------------------------------------------------ from the host

    pub fn keyboard(&mut self, r: KeyboardReport, now: u64) {
        if self.accepting() {
            let push = self.kb.push(r);
            self.accepted(Iface::Keyboard, push, now);
        }
    }

    pub fn mouse(&mut self, m: MouseReport, now: u64) {
        if self.accepting() {
            let push = self.mouse.push(m);
            self.accepted(Iface::Mouse, push, now);
        }
    }

    pub fn control(&mut self, r: CtlReport, now: u64) {
        if self.accepting() {
            let push = self.ctl.push(r);
            self.accepted(Iface::Control, push, now);
        }
    }

    /// Reports for a target that is suspended or not configured are dropped
    /// here. Queued, they would all be typed into the machine the moment it
    /// wakes up or finishes enumerating, long after they were meant.
    fn accepting(&mut self) -> bool {
        if !self.listening {
            self.lost = true;
        }
        self.listening
    }

    /// A report from the host never got as far as its queue: a failsafe
    /// release overtook it (the release epoch in `cmd.rs`).
    pub fn discarded(&mut self) {
        self.lost = true;
    }

    fn accepted(&mut self, iface: Iface, push: Push, now: u64) {
        let i = iface as usize;
        let unread = self.unread(i, now);
        let before = self.lanes[i].done;
        self.lost = false;
        if self.lanes[i].accept(push, now) && !unread {
            self.forget_waiters(i, before);
            self.lost = true;
        }
    }

    /// Release every key and button: drop everything pending on every
    /// interface, the report each writer is holding included, and queue
    /// all-released reports instead.
    pub fn release_all(&mut self, by: Release, now: u64) {
        self.kb.release_all();
        self.mouse.release_all();
        self.ctl.release_all();
        let appended = [self.kb.len(), self.mouse.len(), self.ctl.len()];
        for (i, appended) in appended.into_iter().enumerate() {
            let unread = self.unread(i, now);
            let before = self.lanes[i].done;
            let (had, host) = self.lanes[i].clear(appended as u32, now);
            if unread {
                continue;
            }
            if had {
                self.forget_waiters(i, before);
            }
            self.lost |= host;
        }
        if by == Release::Host {
            // The host replaced whatever it had pending with "everything
            // released", so that is now the state a following `Sync` asks
            // about, and nothing the host still cares for was lost.
            for lane in &mut self.lanes {
                lane.mark = lane.queued;
            }
            self.lost = false;
        }
    }

    /// `HostMsg::Sync(n)`, in order with the reports around it.
    pub fn sync(&mut self, n: u32, now: u64) {
        // Never acknowledged: the report this `Sync` follows was thrown away,
        // or more `Sync`s are waiting than a host ever has outstanding.
        if self.lost || self.syncs.is_full() {
            return;
        }
        let tickets = [self.lanes[0].mark, self.lanes[1].mark, self.lanes[2].mark];
        let _ = self.syncs.push_back(Waiter { n, tickets, deadline: now.saturating_add(SYNC_WAIT_MS) });
    }

    /// The link is gone: release everything and forget the session's `Sync`s
    /// (their numbers mean nothing to the next session).
    pub fn end_session(&mut self, now: u64) {
        self.release_all(Release::Failsafe, now);
        self.syncs.clear();
        self.lost = false;
    }

    // ---------------------------------------------------- from the USB side

    /// The target started or stopped taking reports (configured and not
    /// suspended). When it stops, everything is released; until it starts
    /// again nothing is handed to the endpoints and new reports are dropped.
    pub fn set_listening(&mut self, listening: bool, now: u64) {
        if !listening {
            self.release_all(Release::Failsafe, now);
        } else if !self.listening {
            // Nothing could move while the target was away: the stall clocks
            // start over.
            for lane in &mut self.lanes {
                lane.progressed(now);
            }
        }
        self.listening = listening;
    }

    pub fn kb_next(&mut self) -> KbStep {
        if !self.listening {
            return KbStep::Hold;
        }
        let lane = &mut self.lanes[Iface::Keyboard as usize];
        if let Some(r) = self.kb.pop() {
            // With everything released nothing has to follow, so nothing
            // would ever show that the target collected this report.
            let confirm = r == KeyboardReport::EMPTY;
            return KbStep::Report(r, lane.begin(Flight { completes_entry: true, confirm }));
        }
        if lane.held && self.syncs.iter().any(|w| !lane.reached(w.tickets[Iface::Keyboard as usize])) {
            KbStep::Confirm
        } else {
            KbStep::Idle
        }
    }

    /// The next mouse report, at most `limit` counts per axis.
    pub fn mouse_next(&mut self, limit: i16) -> Option<(MouseReport, Token)> {
        if !self.listening {
            return None;
        }
        let entries = self.mouse.len();
        let chunk = self.mouse.pop_chunk(limit)?;
        let flight = Flight { completes_entry: self.mouse.len() < entries, confirm: false };
        Some((chunk, self.lanes[Iface::Mouse as usize].begin(flight)))
    }

    pub fn ctl_next(&mut self) -> Option<(CtlReport, Token)> {
        if !self.listening {
            return None;
        }
        let r = self.ctl.pop()?;
        let flight = Flight { completes_entry: true, confirm: false };
        Some((r, self.lanes[Iface::Control as usize].begin(flight)))
    }

    /// False once a release-all has voided the report taken with `token`.
    pub fn current(&self, iface: Iface, token: Token) -> bool {
        self.lanes[iface as usize].current(token)
    }

    /// The endpoint took the report.
    pub fn loaded(&mut self, iface: Iface, token: Token, now: u64) {
        self.lanes[iface as usize].loaded(token, now);
    }

    /// The endpoint refused the report (it was disabled meanwhile).
    pub fn failed(&mut self, iface: Iface, token: Token, now: u64) {
        let i = iface as usize;
        let unread = self.unread(i, now);
        let before = self.lanes[i].done;
        if let Some(host) = self.lanes[i].failed(token, now)
            && !unread
        {
            self.forget_waiters(i, before);
            self.lost |= host;
        }
    }

    /// The keyboard endpoint took a repeat of the last report
    /// ([`KbStep::Confirm`] or an idle-rate repeat).
    pub fn kb_confirmed(&mut self, now: u64) {
        self.lanes[Iface::Keyboard as usize].confirmed(now);
    }

    /// Everything queued has been handed to the endpoints. (Not: collected
    /// by the target.)
    pub fn handed_over(&self) -> bool {
        self.kb.is_empty()
            && self.mouse.is_empty()
            && self.ctl.is_empty()
            && self.lanes.iter().all(|l| l.flight.is_none())
    }

    // ---------------------------------------------------------------- Sync

    pub fn sync_waiting(&self) -> bool {
        !self.syncs.is_empty()
    }

    /// Decide the oldest waiting `Sync`. `Sync`s are answered in order: a
    /// host takes `SyncAck(n)` as the answer to every `Sync` up to `n`.
    pub fn poll_sync(&mut self, now: u64) -> SyncPoll {
        while let Some(w) = self.syncs.front().copied() {
            let mut ready = true;
            let mut again = w.deadline;
            for (i, lane) in self.lanes.iter().enumerate() {
                if lane.reached(w.tickets[i]) {
                    continue;
                }
                if self.unread(i, now) {
                    continue;
                }
                ready = false;
                if i != Iface::Keyboard as usize
                    && let Some(t) = lane.since
                {
                    again = again.min(t.saturating_add(STALL_MS));
                }
            }
            if ready {
                self.syncs.pop_front();
                return SyncPoll::Ack(w.n);
            }
            if now < w.deadline {
                return SyncPoll::Wait(again);
            }
            // Out of time: no answer.
            self.syncs.pop_front();
        }
        SyncPoll::Idle
    }

    /// The target is not reading interface `i`, so what happens to its
    /// reports says nothing about the reports a `Sync` is for. Never true
    /// for the keyboard: every HID target reads that one, and a key that
    /// got stuck there is exactly what must not be acknowledged.
    fn unread(&self, i: usize, now: u64) -> bool {
        i != Iface::Keyboard as usize && self.lanes[i].stalled(now)
    }

    /// Entries of interface `i` after `done` were lost: the `Sync`s waiting
    /// for them will never be acknowledged.
    fn forget_waiters(&mut self, i: usize, done: u32) {
        self.syncs.retain(|w| at_or_past(done, w.tickets[i]));
    }
}
