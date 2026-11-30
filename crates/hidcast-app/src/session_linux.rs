//! The Linux session watcher ([`SessionSource`]): screen lock, session
//! switches and sleep, from D-Bus.
//!
//! - **logind** on the system bus, for the login session this process
//!   belongs to: the `LockedHint` and `Active` properties, the `Lock` and
//!   `Unlock` signals, and the manager's `PrepareForSleep`. `Active` goes
//!   false on a VT switch and when another user's session comes to the
//!   front.
//! - **Screen savers** on the session bus (`org.freedesktop.ScreenSaver`,
//!   `org.gnome.ScreenSaver`): `ActiveChanged`. Lock screens are not obliged
//!   to tell logind (`LockedHint` is set by GNOME and KDE, not by i3lock,
//!   xscreensaver or a bare swaylock), so every source is listened to and
//!   the session counts as locked while any of them says so.
//!
//! A lock screen that tells neither cannot be seen from here.
//!
//! Everything that decides something is plain code with tests: what a
//! message means ([`logind_inputs`], [`saver_input`]), how the sources
//! combine ([`Tracker`]), which session is ours ([`resolve_session`]) and
//! how a first read and a signal are ordered ([`Feed`]). The rest connects,
//! subscribes and reads; a test runs it against a private bus with a
//! stand-in logind and screen saver. What real desktops do with their lock
//! screens can only be tried on them.
//!
//! Without a system bus, logind or a session (a container, a CI runner),
//! nothing is reported and control works as it does without a watcher. A
//! missing bus is retried with a growing pause, so is a lost connection.
//! While a connection is down the last known state stands: a session that
//! was locked stays locked until a source says otherwise.
//!
//! The D-Bus client is the one the Bluetooth backend (btleplug) already
//! links: `dbus` over libdbus, driven by tokio through `dbus-tokio`.

use std::collections::HashSet;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use dbus::Message;
use dbus::arg::{Arg, Get, PropMap, Variant, prop_cast};
use dbus::message::MatchRule;
use dbus::nonblock::{MsgMatch, Proxy, SyncConnection};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::controller::session::{SessionEvent, SessionSource};

const LOGIND: &str = "org.freedesktop.login1";
const LOGIND_PATH: &str = "/org/freedesktop/login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";
const SESSION: &str = "org.freedesktop.login1.Session";
const USER: &str = "org.freedesktop.login1.User";
/// logind's name for "the caller's session, or else the caller's graphical
/// session". Newer systemd only; the other lookups come first.
const AUTO_SESSION: &str = "/org/freedesktop/login1/session/auto";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const DBUS: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
const CALL_TIMEOUT: Duration = Duration::from_secs(5);

/// How long logind's `Lock` signal alone counts as "locked".
///
/// `Lock` asks the session's lock screen to lock; it does not say that it
/// did, and nothing says when it is unlocked again. A lock screen that
/// reports its state (`LockedHint`, a screen saver) takes over within this
/// time. With one that doesn't, holding on to the request for good would
/// leave control switched off until HIDCast is restarted, so it expires:
/// control was returned at the signal, and that is what can be done.
const LOCK_REQUEST_HOLD: Duration = Duration::from_secs(10);

/// A screen saver service on the session bus. The bus name is also the
/// interface name.
struct Saver {
    name: &'static str,
    /// Where it answers `GetActive` (KDE also uses the short path).
    paths: &'static [&'static str],
}

const SAVERS: [Saver; 2] = [
    Saver { name: "org.freedesktop.ScreenSaver", paths: &["/org/freedesktop/ScreenSaver", "/ScreenSaver"] },
    Saver { name: "org.gnome.ScreenSaver", paths: &["/org/gnome/ScreenSaver"] },
];

// ------------------------------------------------------------------ facts ---

/// One fact from a bus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Input {
    /// logind's `LockedHint` for our session.
    LockedHint(bool),
    /// logind asked our session's lock screen to lock / to unlock.
    LockRequested,
    UnlockRequested,
    /// logind's `Active` for our session.
    Active(bool),
    /// logind is about to suspend the computer, or it is back.
    Sleeping(bool),
    /// Screen saver `SAVERS[i]`: active or not; `None` when it isn't
    /// running (any more).
    Saver(usize, Option<bool>),
}

/// What an [`Input`] is a value of, for [`Feed`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Topic {
    LockedHint,
    Active,
    Sleeping,
    Saver(usize),
}

impl Input {
    fn topic(self) -> Option<Topic> {
        Some(match self {
            Input::LockedHint(_) => Topic::LockedHint,
            Input::Active(_) => Topic::Active,
            Input::Sleeping(_) => Topic::Sleeping,
            Input::Saver(i, _) => Topic::Saver(i),
            Input::LockRequested | Input::UnlockRequested => return None,
        })
    }
}

/// What a signal from logind says. `session` is our session's object path:
/// signals for other sessions are not ours to act on.
fn logind_inputs(msg: &Message, session: Option<&str>) -> Vec<Input> {
    let (Some(iface), Some(member)) = (msg.interface(), msg.member()) else { return Vec::new() };
    let ours = || session.is_some() && msg.path().as_deref() == session;
    match (&*iface, &*member) {
        (MANAGER, "PrepareForSleep") => msg.read1::<bool>().ok().map(Input::Sleeping).into_iter().collect(),
        (SESSION, "Lock") if ours() => vec![Input::LockRequested],
        (SESSION, "Unlock") if ours() => vec![Input::UnlockRequested],
        (PROPERTIES, "PropertiesChanged") if ours() => {
            let Ok((changed_iface, changed, _invalidated)) = msg.read3::<&str, PropMap, Vec<String>>() else {
                return Vec::new();
            };
            if changed_iface != SESSION {
                return Vec::new();
            }
            let mut v = Vec::new();
            if let Some(&b) = prop_cast::<bool>(&changed, "LockedHint") {
                v.push(Input::LockedHint(b));
            }
            if let Some(&b) = prop_cast::<bool>(&changed, "Active") {
                v.push(Input::Active(b));
            }
            v
        }
        _ => Vec::new(),
    }
}

/// A screen saver's `ActiveChanged(b)`.
fn saver_input(msg: &Message) -> Option<Input> {
    let iface = msg.interface()?;
    if &*msg.member()? != "ActiveChanged" {
        return None;
    }
    let i = SAVERS.iter().position(|s| s.name == &*iface)?;
    msg.read1::<bool>().ok().map(|b| Input::Saver(i, Some(b)))
}

/// The bus's `NameOwnerChanged(name, old, new)` for one of the screen
/// savers: which one, and whether somebody owns the name now.
fn saver_owner_change(msg: &Message) -> Option<(usize, bool)> {
    let (name, _old, new) = msg.read3::<&str, &str, &str>().ok()?;
    let i = SAVERS.iter().position(|s| s.name == name)?;
    Some((i, !new.is_empty()))
}

// ---------------------------------------------------------------- tracker ---

/// Combines the sources into the three things the controller is told.
#[derive(Debug, Default)]
struct Tracker {
    locked_hint: bool,
    /// logind's `Lock` counts until then (see [`LOCK_REQUEST_HOLD`]).
    lock_requested: Option<Instant>,
    savers: [Option<bool>; SAVERS.len()],
    /// `None`: not known, which is not "inactive".
    active: Option<bool>,
    sleeping: bool,
    /// As last reported: (locked, inactive, sleeping). All false at first,
    /// which is what the controller assumes until told otherwise.
    told: (bool, bool, bool),
}

impl Tracker {
    fn apply(&mut self, i: Input, now: Instant) -> Vec<SessionEvent> {
        // A lock screen that reports going from locked to unlocked has dealt
        // with the request, so the request does not outlive it.
        match i {
            Input::LockedHint(b) => {
                if self.locked_hint && !b {
                    self.lock_requested = None;
                }
                self.locked_hint = b;
            }
            Input::LockRequested => self.lock_requested = Some(now + LOCK_REQUEST_HOLD),
            Input::UnlockRequested => self.lock_requested = None,
            Input::Active(b) => self.active = Some(b),
            Input::Sleeping(b) => self.sleeping = b,
            Input::Saver(n, v) => {
                if let Some(s) = self.savers.get_mut(n) {
                    if *s == Some(true) && v == Some(false) {
                        self.lock_requested = None;
                    }
                    *s = v;
                }
            }
        }
        self.changes(now)
    }

    /// When [`Tracker::changes`] has to run again without a new input.
    fn deadline(&self) -> Option<Instant> {
        self.lock_requested
    }

    /// The events that bring the controller up to date.
    fn changes(&mut self, now: Instant) -> Vec<SessionEvent> {
        if self.lock_requested.is_some_and(|until| now >= until) {
            self.lock_requested = None;
        }
        // Locked while any source says so.
        let locked = self.locked_hint || self.lock_requested.is_some() || self.savers.contains(&Some(true));
        let state = (locked, self.active == Some(false), self.sleeping);
        let mut out = Vec::new();
        if state.0 != self.told.0 {
            out.push(if state.0 { SessionEvent::Locked } else { SessionEvent::Unlocked });
        }
        if state.1 != self.told.1 {
            out.push(if state.1 { SessionEvent::Inactive } else { SessionEvent::Active });
        }
        if state.2 != self.told.2 {
            out.push(if state.2 { SessionEvent::PreparingForSleep } else { SessionEvent::Resumed });
        }
        self.told = state;
        out
    }
}

// ------------------------------------------------------------------- feed ---

/// Where the bus callbacks and the first reads put their [`Input`]s.
///
/// A property is read once after subscribing to its changes, and the two
/// arrive on different tasks. A read that is put in after a signal for the
/// same thing would overwrite the newer value with an older one (and a
/// stale "locked" would switch control off for good), so a read is dropped
/// once a signal for its topic has been seen on this connection.
struct Feed(Mutex<FeedInner>);

struct FeedInner {
    tx: mpsc::UnboundedSender<Input>,
    signalled: HashSet<Topic>,
}

impl Feed {
    fn new(tx: mpsc::UnboundedSender<Input>) -> Self {
        Feed(Mutex::new(FeedInner { tx, signalled: HashSet::new() }))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, FeedInner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A value from a signal: always the newest.
    fn signal(&self, i: Input) {
        let mut g = self.lock();
        if let Some(t) = i.topic() {
            g.signalled.insert(t);
        }
        let _ = g.tx.send(i);
    }

    /// A value from a read.
    fn read(&self, i: Input) {
        let g = self.lock();
        if i.topic().is_none_or(|t| !g.signalled.contains(&t)) {
            let _ = g.tx.send(i);
        }
    }

    /// `topic` starts over with value `i` (a new connection, a screen saver
    /// that was restarted): the next read counts again.
    fn restart(&self, topic: Topic, i: Input) {
        let mut g = self.lock();
        g.signalled.remove(&topic);
        let _ = g.tx.send(i);
    }

    /// A new connection: reads of `topics` count again.
    fn fresh(&self, topics: &[Topic]) {
        let mut g = self.lock();
        for t in topics {
            g.signalled.remove(t);
        }
    }

    fn closed(&self) -> bool {
        self.lock().tx.is_closed()
    }
}

// ---------------------------------------------------------- which session ---

/// The questions [`resolve_session`] asks logind. Answers are object paths.
#[async_trait]
trait Lookup: Sync {
    async fn session_by_id(&self, id: &str) -> Result<String, String>;
    async fn session_by_pid(&self, pid: u32) -> Result<String, String>;
    /// The ID of the session logind itself picks for the caller.
    async fn auto_session_id(&self) -> Result<String, String>;
    /// The graphical session of the user that process `pid` belongs to.
    async fn display_session(&self, pid: u32) -> Result<String, String>;
}

/// The login session this process belongs to, as logind's object path.
///
/// No single question answers this everywhere. `XDG_SESSION_ID` is set for
/// what is started inside the session, but can be missing, or left over
/// from a session that has ended (a terminal multiplexer). Asking by PID
/// fails for apps the desktop starts through the user's service manager,
/// which belong to the user but to no session. So each is tried in turn,
/// then what logind would pick, then the user's graphical session.
async fn resolve_session(l: &impl Lookup, xdg_session_id: Option<&str>, pid: u32) -> Option<String> {
    if let Some(id) = xdg_session_id.filter(|id| !id.is_empty()) {
        match l.session_by_id(id).await {
            Ok(p) => return Some(p),
            Err(e) => log::debug!("session: XDG_SESSION_ID={id}: {e}"),
        }
    }
    match l.session_by_pid(pid).await {
        Ok(p) => return Some(p),
        Err(e) => log::debug!("session: by PID: {e}"),
    }
    match l.auto_session_id().await {
        Ok(id) => match l.session_by_id(&id).await {
            Ok(p) => return Some(p),
            Err(e) => log::debug!("session: auto session {id}: {e}"),
        },
        Err(e) => log::debug!("session: auto session: {e}"),
    }
    match l.display_session(pid).await {
        Ok(p) => Some(p),
        Err(e) => {
            log::debug!("session: the user's display session: {e}");
            None
        }
    }
}

/// Whether there is a session bus to connect to. Without an address libdbus
/// would try to start a bus of its own, which must not happen just because
/// HIDCast looked for a screen saver.
fn session_bus_known(address: Option<&str>, socket_exists: bool) -> bool {
    address.is_some_and(|a| !a.is_empty()) || socket_exists
}

/// Pauses between attempts to reach a bus: 2 s, doubling up to 5 min.
struct Backoff(Duration);

impl Backoff {
    const FIRST: Duration = Duration::from_secs(2);
    const MAX: Duration = Duration::from_secs(300);

    fn new() -> Self {
        Backoff(Self::FIRST)
    }

    fn next(&mut self) -> Duration {
        let d = self.0;
        self.0 = (d * 2).min(Self::MAX);
        d
    }
}

// ------------------------------------------------------------------ shell ---

/// [`SessionSource`] for a Linux desktop.
pub struct LogindSession;

impl SessionSource for LogindSession {
    fn watch(&self) -> mpsc::UnboundedReceiver<SessionEvent> {
        let (tx, rx) = mpsc::unbounded_channel();
        let here = Env { logind: Bus::System, savers: Bus::Session, session_id: std::env::var("XDG_SESSION_ID").ok() };
        tokio::spawn(run(tx, here));
        rx
    }
}

/// Where to watch, and what this process knows about its session.
#[derive(Clone)]
struct Env {
    logind: Bus,
    savers: Bus,
    /// `XDG_SESSION_ID`.
    session_id: Option<String>,
}

#[derive(Clone)]
enum Bus {
    System,
    Session,
    /// The bus at this address (tests).
    #[cfg(test)]
    At(String),
}

impl Bus {
    /// Connect. Blocks, briefly, on a local socket.
    fn open(&self) -> Opened {
        match self {
            Bus::System => dbus_tokio::connection::new_system_sync(),
            Bus::Session => dbus_tokio::connection::new_session_sync(),
            #[cfg(test)]
            Bus::At(address) => {
                let mut channel = dbus::channel::Channel::open_private(address)?;
                channel.register()?;
                dbus_tokio::connection::from_channel(channel)
            }
        }
    }
}

/// Stops its task when dropped, and with it the bus connection the task owns.
struct AbortOnDrop<T>(JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn run(out: mpsc::UnboundedSender<SessionEvent>, env: Env) {
    let (tx, mut inputs) = mpsc::unbounded_channel();
    let feed = Arc::new(Feed::new(tx));
    let Env { logind, savers, session_id } = env;
    let logind = move |feed| watch_logind(feed, logind.clone(), session_id.clone());
    let _logind = AbortOnDrop(tokio::spawn(supervise("the login session (logind)", feed.clone(), logind)));
    let savers = move |feed| watch_savers(feed, savers.clone());
    let _savers = AbortOnDrop(tokio::spawn(supervise("screen savers (session bus)", feed.clone(), savers)));
    let mut tracker = Tracker::default();
    loop {
        let deadline = tracker.deadline();
        let events = tokio::select! {
            // The controller is gone.
            _ = out.closed() => return,
            i = inputs.recv() => match i {
                Some(i) => {
                    log::debug!("session: {i:?}");
                    tracker.apply(i, Instant::now())
                }
                None => return,
            },
            _ = async {
                match deadline {
                    Some(t) => tokio::time::sleep_until(t.into()).await,
                    None => std::future::pending().await,
                }
            } => tracker.changes(Instant::now()),
        };
        for e in events {
            if out.send(e).is_err() {
                return;
            }
        }
    }
}

/// How one attempt to watch a bus ended.
struct Ended {
    /// It got as far as watching.
    connected: bool,
    why: String,
}

/// Keep `watch` running: again after a pause whenever it ends. A bus that
/// isn't there is mentioned once, not at every attempt.
async fn supervise<F, Fut>(what: &'static str, feed: Arc<Feed>, watch: F)
where
    F: Fn(Arc<Feed>) -> Fut,
    Fut: Future<Output = Ended>,
{
    let mut backoff = Backoff::new();
    let mut said: Option<String> = None;
    loop {
        let end = watch(feed.clone()).await;
        if feed.closed() {
            return;
        }
        if end.connected {
            log::warn!("session: {what}: {}; trying again", end.why);
            backoff = Backoff::new();
            said = None;
        } else if said.as_deref() != Some(end.why.as_str()) {
            log::info!("session: {what} not watched: {}", end.why);
            said = Some(end.why);
        }
        tokio::time::sleep(backoff.next()).await;
    }
}

type Conn = Arc<SyncConnection>;
/// A new connection and the future that does its I/O.
type Opened = Result<(dbus_tokio::connection::IOResource<SyncConnection>, Conn), dbus::Error>;

/// Open a bus connection and start its I/O task.
async fn connect(bus: Bus) -> Result<(Conn, AbortOnDrop<dbus_tokio::connection::IOResourceError>), String> {
    let opened = tokio::task::spawn_blocking(move || bus.open()).await.map_err(|e| e.to_string())?;
    let (resource, conn) = opened.map_err(|e| e.to_string())?;
    Ok((conn, AbortOnDrop(tokio::spawn(resource))))
}

/// Subscribe to `rule`. The returned handle keeps the subscription alive.
async fn subscribe(conn: &SyncConnection, rule: MatchRule<'static>, mut f: impl FnMut(Message) + Send + 'static) -> Result<MsgMatch, String> {
    let m = conn.add_match(rule).await.map_err(|e| e.to_string())?;
    Ok(m.msg_cb(move |msg| {
        f(msg);
        true
    }))
}

async fn property<T: Arg + for<'a> Get<'a> + 'static>(conn: &Conn, dest: &'static str, path: dbus::Path<'static>, iface: &str, name: &str) -> Result<T, String> {
    let (Variant(v),): (Variant<T>,) = Proxy::new(dest, path, CALL_TIMEOUT, conn.clone())
        .method_call(PROPERTIES, "Get", (iface, name))
        .await
        .map_err(|e| e.to_string())?;
    Ok(v)
}

fn object_path(p: &str) -> Result<dbus::Path<'static>, String> {
    dbus::Path::new(p.to_string())
}

struct Logind(Conn);

impl Logind {
    fn manager(&self) -> Proxy<'static, Conn> {
        Proxy::new(LOGIND, LOGIND_PATH, CALL_TIMEOUT, self.0.clone())
    }

    async fn manager_path(&self, method: &'static str, args: impl dbus::arg::AppendAll) -> Result<String, String> {
        let (p,): (dbus::Path<'static>,) = self.manager().method_call(MANAGER, method, args).await.map_err(|e| e.to_string())?;
        Ok(p.to_string())
    }
}

#[async_trait]
impl Lookup for Logind {
    async fn session_by_id(&self, id: &str) -> Result<String, String> {
        self.manager_path("GetSession", (id,)).await
    }

    async fn session_by_pid(&self, pid: u32) -> Result<String, String> {
        self.manager_path("GetSessionByPID", (pid,)).await
    }

    async fn auto_session_id(&self) -> Result<String, String> {
        property::<String>(&self.0, LOGIND, object_path(AUTO_SESSION)?, SESSION, "Id").await
    }

    async fn display_session(&self, pid: u32) -> Result<String, String> {
        let user = self.manager_path("GetUserByPID", (pid,)).await?;
        let (id, path) = property::<(String, dbus::Path<'static>)>(&self.0, LOGIND, object_path(&user)?, USER, "Display").await?;
        // No graphical session: ("", "/").
        if id.is_empty() { Err("the user has no display session".into()) } else { Ok(path.to_string()) }
    }
}

async fn watch_logind(feed: Arc<Feed>, bus: Bus, session_id: Option<String>) -> Ended {
    let mut connected = false;
    let why = match logind_session(&feed, bus, session_id.as_deref(), &mut connected).await {
        Ok(why) | Err(why) => why,
    };
    Ended { connected, why }
}

/// Watch logind until the connection is lost. `Err`: it never got that far.
async fn logind_session(feed: &Arc<Feed>, bus: Bus, session_id: Option<&str>, connected: &mut bool) -> Result<String, String> {
    let (conn, mut io) = connect(bus).await.map_err(|e| format!("no system bus ({e})"))?;
    feed.fresh(&[Topic::Sleeping, Topic::LockedHint, Topic::Active]);
    let mut subs = Vec::new();

    let on_signal = |session: Option<String>| {
        let feed = feed.clone();
        move |msg: Message| {
            for i in logind_inputs(&msg, session.as_deref()) {
                feed.signal(i);
            }
        }
    };
    let sleep = MatchRule::new_signal(MANAGER, "PrepareForSleep").with_sender(LOGIND).with_path(LOGIND_PATH);
    subs.push(subscribe(&conn, sleep, on_signal(None)).await?);
    // The first question to logind itself: is it there at all?
    let sleeping = property::<bool>(&conn, LOGIND, object_path(LOGIND_PATH)?, MANAGER, "PreparingForSleep")
        .await
        .map_err(|e| format!("no logind ({e})"))?;
    feed.read(Input::Sleeping(sleeping));
    *connected = true;

    match resolve_session(&Logind(conn.clone()), session_id, std::process::id()).await {
        Some(session) => {
            let path = object_path(&session)?;
            for (iface, member) in [(SESSION, "Lock"), (SESSION, "Unlock"), (PROPERTIES, "PropertiesChanged")] {
                let rule = MatchRule::new_signal(iface, member).with_sender(LOGIND).with_path(path.clone());
                subs.push(subscribe(&conn, rule, on_signal(Some(session.clone()))).await?);
            }
            // `LockedHint` is newer than the rest of the interface.
            let locked = property::<bool>(&conn, LOGIND, path.clone(), SESSION, "LockedHint").await.unwrap_or(false);
            feed.read(Input::LockedHint(locked));
            let active = property::<bool>(&conn, LOGIND, path, SESSION, "Active").await?;
            feed.read(Input::Active(active));
            log::info!("session: watching {session} (locked: {locked}, active: {active})");
        }
        None => log::info!("session: this process belongs to no login session; only sleep is watched"),
    }

    let lost = (&mut io.0).await;
    drop(subs);
    Ok(match lost {
        Ok(e) => format!("connection to the system bus lost ({e})"),
        Err(e) => format!("connection to the system bus lost ({e})"),
    })
}

async fn watch_savers(feed: Arc<Feed>, bus: Bus) -> Ended {
    let mut connected = false;
    let why = match saver_session(&feed, bus, &mut connected).await {
        Ok(why) | Err(why) => why,
    };
    Ended { connected, why }
}

/// Watch the screen savers until the connection is lost. `Err`: it never
/// got that far.
async fn saver_session(feed: &Arc<Feed>, bus: Bus, connected: &mut bool) -> Result<String, String> {
    if matches!(bus, Bus::Session) {
        let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok();
        let socket = std::env::var_os("XDG_RUNTIME_DIR").is_some_and(|d| std::path::Path::new(&d).join("bus").exists());
        if !session_bus_known(address.as_deref(), socket) {
            return Err("no session bus".into());
        }
    }
    let (conn, mut io) = connect(bus).await.map_err(|e| format!("no session bus ({e})"))?;
    // What an earlier connection knew may no longer be true.
    for i in 0..SAVERS.len() {
        feed.restart(Topic::Saver(i), Input::Saver(i, None));
    }
    let mut subs = Vec::new();
    for s in &SAVERS {
        let feed = feed.clone();
        let rule = MatchRule::new_signal(s.name, "ActiveChanged").with_sender(s.name);
        let sub = subscribe(&conn, rule, move |msg| {
            if let Some(i) = saver_input(&msg) {
                feed.signal(i);
            }
        });
        subs.push(sub.await?);
    }
    // A screen saver that goes away can't say that it is no longer active,
    // and one that starts has to be asked.
    let (ask_tx, mut ask) = mpsc::unbounded_channel();
    let owners = MatchRule::new_signal(DBUS, "NameOwnerChanged").with_sender(DBUS).with_path(DBUS_PATH);
    let on_owner = {
        let feed = feed.clone();
        move |msg: Message| {
            if let Some((i, present)) = saver_owner_change(&msg) {
                feed.restart(Topic::Saver(i), Input::Saver(i, None));
                if present {
                    let _ = ask_tx.send(i);
                }
            }
        }
    };
    subs.push(subscribe(&conn, owners, on_owner).await?);
    *connected = true;
    for i in 0..SAVERS.len() {
        ask_saver(&conn, feed, i).await;
    }
    log::info!("session: watching the screen savers on the session bus");

    let lost = loop {
        tokio::select! {
            r = &mut io.0 => break r,
            Some(i) = ask.recv() => ask_saver(&conn, feed, i).await,
        }
    };
    drop(subs);
    Ok(match lost {
        Ok(e) => format!("connection to the session bus lost ({e})"),
        Err(e) => format!("connection to the session bus lost ({e})"),
    })
}

/// Ask screen saver `i` whether it is active, if it is running.
async fn ask_saver(conn: &Conn, feed: &Feed, i: usize) {
    let s = &SAVERS[i];
    // Calling a name nobody owns would start the service if one is
    // installed for it: only ask a screen saver that is already running.
    let bus = Proxy::new(DBUS, DBUS_PATH, CALL_TIMEOUT, conn.clone());
    let owned: Result<(bool,), dbus::Error> = bus.method_call(DBUS, "NameHasOwner", (s.name,)).await;
    if !matches!(owned, Ok((true,))) {
        return;
    }
    for path in s.paths {
        let r: Result<(bool,), dbus::Error> = Proxy::new(s.name, *path, CALL_TIMEOUT, conn.clone()).method_call(s.name, "GetActive", ()).await;
        if let Ok((active,)) = r {
            feed.read(Input::Saver(i, Some(active)));
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SessionEvent::*;
    use dbus::arg::RefArg;

    const OURS: &str = "/org/freedesktop/login1/session/_32";
    const THEIRS: &str = "/org/freedesktop/login1/session/c1";

    fn signal(path: &str, iface: &str, member: &str) -> Message {
        Message::new_signal(path, iface, member).unwrap()
    }

    fn props_changed(path: &str, iface: &str, props: &[(&str, bool)]) -> Message {
        let map: PropMap = props.iter().map(|&(k, v)| (k.to_string(), Variant(Box::new(v) as Box<dyn RefArg>))).collect();
        signal(path, PROPERTIES, "PropertiesChanged").append3(iface, map, Vec::<String>::new())
    }

    // ------------------------------------------------------ messages ---

    #[test]
    fn logind_signals_become_inputs() {
        let ours = Some(OURS);
        let sleep = |b: bool| signal(LOGIND_PATH, MANAGER, "PrepareForSleep").append1(b);
        assert_eq!(logind_inputs(&sleep(true), ours), [Input::Sleeping(true)]);
        assert_eq!(logind_inputs(&sleep(false), ours), [Input::Sleeping(false)]);
        // Sleep concerns everyone, with or without a session.
        assert_eq!(logind_inputs(&sleep(true), None), [Input::Sleeping(true)]);

        assert_eq!(logind_inputs(&signal(OURS, SESSION, "Lock"), ours), [Input::LockRequested]);
        assert_eq!(logind_inputs(&signal(OURS, SESSION, "Unlock"), ours), [Input::UnlockRequested]);

        let m = props_changed(OURS, SESSION, &[("LockedHint", true)]);
        assert_eq!(logind_inputs(&m, ours), [Input::LockedHint(true)]);
        let m = props_changed(OURS, SESSION, &[("Active", false)]);
        assert_eq!(logind_inputs(&m, ours), [Input::Active(false)]);
        let m = props_changed(OURS, SESSION, &[("LockedHint", false), ("Active", true), ("IdleHint", true)]);
        assert_eq!(logind_inputs(&m, ours), [Input::LockedHint(false), Input::Active(true)]);
        // Properties we don't follow.
        assert!(logind_inputs(&props_changed(OURS, SESSION, &[("IdleHint", true)]), ours).is_empty());
    }

    #[test]
    fn signals_that_are_not_ours_are_ignored() {
        let ours = Some(OURS);
        // Another session's lock, unlock and properties.
        assert!(logind_inputs(&signal(THEIRS, SESSION, "Lock"), ours).is_empty());
        assert!(logind_inputs(&signal(THEIRS, SESSION, "Unlock"), ours).is_empty());
        assert!(logind_inputs(&props_changed(THEIRS, SESSION, &[("LockedHint", false), ("Active", true)]), ours).is_empty());
        // No session of ours: nobody's is.
        assert!(logind_inputs(&signal(OURS, SESSION, "Lock"), None).is_empty());
        // Our object, but another interface's properties of the same name.
        assert!(logind_inputs(&props_changed(OURS, USER, &[("Active", false)]), ours).is_empty());
        // Wrong argument types, missing arguments, unknown members.
        assert!(logind_inputs(&signal(LOGIND_PATH, MANAGER, "PrepareForSleep").append1("yes"), ours).is_empty());
        assert!(logind_inputs(&signal(LOGIND_PATH, MANAGER, "PrepareForSleep"), ours).is_empty());
        assert!(logind_inputs(&signal(OURS, PROPERTIES, "PropertiesChanged").append1(SESSION), ours).is_empty());
        assert!(logind_inputs(&signal(LOGIND_PATH, MANAGER, "PrepareForShutdown").append1(true), ours).is_empty());
        let wrong_type: PropMap = [("LockedHint".to_string(), Variant(Box::new("true".to_string()) as Box<dyn RefArg>))].into_iter().collect();
        let m = signal(OURS, PROPERTIES, "PropertiesChanged").append3(SESSION, wrong_type, Vec::<String>::new());
        assert!(logind_inputs(&m, ours).is_empty());
    }

    #[test]
    fn screen_saver_signals_become_inputs() {
        let fdo = |b: bool| signal("/org/freedesktop/ScreenSaver", "org.freedesktop.ScreenSaver", "ActiveChanged").append1(b);
        assert_eq!(saver_input(&fdo(true)), Some(Input::Saver(0, Some(true))));
        assert_eq!(saver_input(&fdo(false)), Some(Input::Saver(0, Some(false))));
        // KDE's short path: the interface decides.
        let kde = signal("/ScreenSaver", "org.freedesktop.ScreenSaver", "ActiveChanged").append1(true);
        assert_eq!(saver_input(&kde), Some(Input::Saver(0, Some(true))));
        let gnome = signal("/org/gnome/ScreenSaver", "org.gnome.ScreenSaver", "ActiveChanged").append1(true);
        assert_eq!(saver_input(&gnome), Some(Input::Saver(1, Some(true))));
        // Not a screen saver we know, not this signal, not a boolean.
        assert_eq!(saver_input(&signal("/x", "org.example.ScreenSaver", "ActiveChanged").append1(true)), None);
        assert_eq!(saver_input(&signal("/org/gnome/ScreenSaver", "org.gnome.ScreenSaver", "WakeUpScreen")), None);
        assert_eq!(saver_input(&signal("/org/gnome/ScreenSaver", "org.gnome.ScreenSaver", "ActiveChanged").append1(1u32)), None);
    }

    #[test]
    fn screen_saver_coming_and_going() {
        let owner = |name: &str, old: &str, new: &str| signal(DBUS_PATH, DBUS, "NameOwnerChanged").append3(name, old, new);
        assert_eq!(saver_owner_change(&owner("org.gnome.ScreenSaver", ":1.7", "")), Some((1, false)));
        assert_eq!(saver_owner_change(&owner("org.gnome.ScreenSaver", "", ":1.9")), Some((1, true)));
        assert_eq!(saver_owner_change(&owner("org.freedesktop.ScreenSaver", ":1.7", ":1.9")), Some((0, true)));
        assert_eq!(saver_owner_change(&owner("org.example.Other", ":1.7", "")), None);
        assert_eq!(saver_owner_change(&signal(DBUS_PATH, DBUS, "NameOwnerChanged")), None);
    }

    // ------------------------------------------------------- tracker ---

    struct T {
        t: Tracker,
        now: Instant,
    }

    impl T {
        fn new() -> Self {
            T { t: Tracker::default(), now: Instant::now() }
        }
        fn put(&mut self, i: Input) -> Vec<SessionEvent> {
            self.t.apply(i, self.now)
        }
        fn after(&mut self, d: Duration) -> Vec<SessionEvent> {
            self.now += d;
            self.t.changes(self.now)
        }
    }

    #[test]
    fn first_reads_report_only_what_differs_from_the_default() {
        // An ordinary start: unlocked, active, awake. Nothing to say.
        let mut t = T::new();
        assert!(t.put(Input::Sleeping(false)).is_empty());
        assert!(t.put(Input::LockedHint(false)).is_empty());
        assert!(t.put(Input::Active(true)).is_empty());
        assert!(t.put(Input::Saver(1, Some(false))).is_empty());
        // Started in a locked session in the background.
        let mut t = T::new();
        assert_eq!(t.put(Input::LockedHint(true)), [Locked]);
        assert_eq!(t.put(Input::Active(false)), [Inactive]);
        assert!(t.put(Input::LockedHint(true)).is_empty(), "said once");
        assert_eq!(t.put(Input::Active(true)), [Active]);
        assert_eq!(t.put(Input::LockedHint(false)), [Unlocked]);
    }

    #[test]
    fn locked_while_any_source_says_so() {
        let mut t = T::new();
        // GNOME: the hint and its own screen saver.
        assert_eq!(t.put(Input::Saver(1, Some(true))), [Locked]);
        assert!(t.put(Input::LockedHint(true)).is_empty());
        assert!(t.put(Input::Saver(1, Some(false))).is_empty(), "the hint still says locked");
        assert_eq!(t.put(Input::LockedHint(false)), [Unlocked]);
        // Only a screen saver (xscreensaver-like: no hint at all).
        assert_eq!(t.put(Input::Saver(0, Some(true))), [Locked]);
        assert_eq!(t.put(Input::Saver(0, Some(false))), [Unlocked]);
        // Two screen savers.
        assert_eq!(t.put(Input::Saver(0, Some(true))), [Locked]);
        assert!(t.put(Input::Saver(1, Some(true))).is_empty());
        assert!(t.put(Input::Saver(0, Some(false))).is_empty());
        assert_eq!(t.put(Input::Saver(1, Some(false))), [Unlocked]);
    }

    #[test]
    fn a_screen_saver_that_exits_no_longer_counts() {
        let mut t = T::new();
        assert_eq!(t.put(Input::Saver(0, Some(true))), [Locked]);
        // It crashed or was replaced: it can't say "inactive" any more.
        assert_eq!(t.put(Input::Saver(0, None)), [Unlocked]);
        // An index that doesn't exist is not a panic.
        assert!(t.put(Input::Saver(99, Some(true))).is_empty());
    }

    #[test]
    fn lock_request_counts_until_a_lock_screen_takes_over() {
        // A lock screen that reports: no gap between request and hint.
        let mut t = T::new();
        assert_eq!(t.put(Input::LockRequested), [Locked]);
        assert_eq!(t.t.deadline(), Some(t.now + LOCK_REQUEST_HOLD));
        assert!(t.after(Duration::from_millis(300)).is_empty());
        assert!(t.put(Input::LockedHint(true)).is_empty());
        assert!(t.after(LOCK_REQUEST_HOLD).is_empty(), "the hint holds it");
        assert_eq!(t.t.deadline(), None);
        assert_eq!(t.put(Input::LockedHint(false)), [Unlocked]);

        // One that doesn't: the request runs out instead of locking HIDCast
        // out for good.
        let mut t = T::new();
        assert_eq!(t.put(Input::LockRequested), [Locked]);
        assert!(t.after(LOCK_REQUEST_HOLD - Duration::from_millis(1)).is_empty());
        assert_eq!(t.after(Duration::from_millis(1)), [Unlocked]);
        assert_eq!(t.t.deadline(), None);

        // Locked and unlocked again within the time the request counts: the
        // lock screen saying "unlocked" settles it, without a wait.
        let mut t = T::new();
        assert_eq!(t.put(Input::LockRequested), [Locked]);
        assert!(t.put(Input::LockedHint(true)).is_empty());
        assert!(t.put(Input::Saver(1, Some(true))).is_empty());
        assert!(t.after(Duration::from_secs(2)).is_empty());
        assert!(t.put(Input::Saver(1, Some(false))).is_empty(), "the hint still says locked");
        assert_eq!(t.put(Input::LockedHint(false)), [Unlocked]);
        assert_eq!(t.t.deadline(), None);
        // A first "not locked" (nothing was locked before) settles nothing.
        let mut t = T::new();
        assert_eq!(t.put(Input::LockRequested), [Locked]);
        assert!(t.put(Input::LockedHint(false)).is_empty());
        assert!(t.put(Input::Saver(0, Some(false))).is_empty());
        assert!(t.put(Input::Saver(0, None)).is_empty());
        assert_eq!(t.after(LOCK_REQUEST_HOLD), [Unlocked]);

        // logind asking to unlock ends the request at once.
        let mut t = T::new();
        assert_eq!(t.put(Input::LockRequested), [Locked]);
        assert_eq!(t.put(Input::UnlockRequested), [Unlocked]);
        // But it is a request too: a lock screen that is still up decides.
        assert_eq!(t.put(Input::LockedHint(true)), [Locked]);
        assert!(t.put(Input::UnlockRequested).is_empty());
    }

    #[test]
    fn sleep_and_session_switches() {
        let mut t = T::new();
        assert_eq!(t.put(Input::Sleeping(true)), [PreparingForSleep]);
        assert!(t.put(Input::Sleeping(true)).is_empty());
        // Lid closed: the lock screen comes up as well.
        assert_eq!(t.put(Input::LockedHint(true)), [Locked]);
        assert_eq!(t.put(Input::Sleeping(false)), [Resumed]);
        assert_eq!(t.put(Input::LockedHint(false)), [Unlocked]);
        // VT switch away and back.
        assert_eq!(t.put(Input::Active(false)), [Inactive]);
        assert_eq!(t.put(Input::Active(true)), [Active]);
    }

    // ---------------------------------------------------------- feed ---

    fn feed() -> (Feed, mpsc::UnboundedReceiver<Input>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Feed::new(tx), rx)
    }

    fn drain(rx: &mut mpsc::UnboundedReceiver<Input>) -> Vec<Input> {
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    #[test]
    fn a_first_read_never_overrides_a_newer_signal() {
        let (f, mut rx) = feed();
        // Unlocked just as HIDCast starts: the signal is handled before the
        // answer to the read that was sent earlier.
        f.signal(Input::LockedHint(false));
        f.read(Input::LockedHint(true));
        assert_eq!(drain(&mut rx), [Input::LockedHint(false)]);
        // Other topics are not affected.
        f.read(Input::Active(false));
        f.read(Input::Saver(0, Some(true)));
        f.signal(Input::Saver(1, Some(true)));
        f.read(Input::Saver(1, Some(false)));
        assert_eq!(drain(&mut rx), [Input::Active(false), Input::Saver(0, Some(true)), Input::Saver(1, Some(true))]);
        // Requests have no state to read; they always pass.
        f.signal(Input::LockRequested);
        f.signal(Input::UnlockRequested);
        assert_eq!(drain(&mut rx), [Input::LockRequested, Input::UnlockRequested]);
    }

    #[test]
    fn reads_count_again_on_a_new_connection_or_a_restarted_saver() {
        let (f, mut rx) = feed();
        f.signal(Input::LockedHint(true));
        f.signal(Input::Saver(0, Some(true)));
        drain(&mut rx);
        f.fresh(&[Topic::LockedHint]);
        f.read(Input::LockedHint(false));
        f.read(Input::Saver(0, Some(false)));
        assert_eq!(drain(&mut rx), [Input::LockedHint(false)], "the saver was not restarted");
        f.restart(Topic::Saver(0), Input::Saver(0, None));
        f.read(Input::Saver(0, Some(false)));
        assert_eq!(drain(&mut rx), [Input::Saver(0, None), Input::Saver(0, Some(false))]);
        assert!(!f.closed());
        drop(rx);
        assert!(f.closed());
        f.signal(Input::LockRequested); // nobody listens: no panic
    }

    // ------------------------------------------------------- session ---

    /// logind with canned answers; records what it was asked.
    #[derive(Default)]
    struct Fake {
        by_id: Vec<(&'static str, &'static str)>,
        by_pid: Option<&'static str>,
        auto: Option<&'static str>,
        display: Option<&'static str>,
        asked: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl Lookup for Fake {
        async fn session_by_id(&self, id: &str) -> Result<String, String> {
            self.asked.lock().unwrap().push(format!("id {id}"));
            self.by_id.iter().find(|(k, _)| *k == id).map(|(_, p)| p.to_string()).ok_or_else(|| "NoSuchSession".to_string())
        }
        async fn session_by_pid(&self, pid: u32) -> Result<String, String> {
            self.asked.lock().unwrap().push(format!("pid {pid}"));
            self.by_pid.map(str::to_string).ok_or_else(|| "NoSessionForPID".to_string())
        }
        async fn auto_session_id(&self) -> Result<String, String> {
            self.asked.lock().unwrap().push("auto".into());
            self.auto.map(str::to_string).ok_or_else(|| "UnknownObject".to_string())
        }
        async fn display_session(&self, pid: u32) -> Result<String, String> {
            self.asked.lock().unwrap().push(format!("display {pid}"));
            self.display.map(str::to_string).ok_or_else(|| "the user has no display session".to_string())
        }
    }

    fn resolve(f: &Fake, xdg: Option<&str>) -> (Option<String>, Vec<String>) {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let r = rt.block_on(resolve_session(f, xdg, 4242));
        (r, std::mem::take(&mut *f.asked.lock().unwrap()))
    }

    #[test]
    fn session_from_the_environment_first() {
        let f = Fake { by_id: vec![("2", OURS)], by_pid: Some(THEIRS), ..Default::default() };
        let (r, asked) = resolve(&f, Some("2"));
        assert_eq!(r.as_deref(), Some(OURS));
        assert_eq!(asked, ["id 2"]);
    }

    #[test]
    fn stale_or_missing_session_id_falls_back_to_the_pid() {
        let f = Fake { by_id: vec![("2", OURS)], by_pid: Some(THEIRS), ..Default::default() };
        // Left over from a session that has ended.
        let (r, asked) = resolve(&f, Some("17"));
        assert_eq!(r.as_deref(), Some(THEIRS));
        assert_eq!(asked, ["id 17", "pid 4242"]);
        let (r, asked) = resolve(&f, None);
        assert_eq!(r.as_deref(), Some(THEIRS));
        assert_eq!(asked, ["pid 4242"]);
        // Set but empty is not an ID.
        let (_, asked) = resolve(&f, Some(""));
        assert_eq!(asked, ["pid 4242"]);
    }

    #[test]
    fn a_process_outside_any_session_uses_what_logind_picks() {
        // Started by the user's service manager: no ID, and the PID belongs
        // to no session.
        let f = Fake { by_id: vec![("2", OURS)], auto: Some("2"), display: Some(THEIRS), ..Default::default() };
        let (r, asked) = resolve(&f, None);
        assert_eq!(r.as_deref(), Some(OURS));
        assert_eq!(asked, ["pid 4242", "auto", "id 2"]);
    }

    #[test]
    fn older_logind_falls_back_to_the_users_display_session() {
        let f = Fake { display: Some(OURS), ..Default::default() };
        let (r, asked) = resolve(&f, None);
        assert_eq!(r.as_deref(), Some(OURS));
        assert_eq!(asked, ["pid 4242", "auto", "display 4242"]);
        // "auto" names a session that is gone by the time it is looked up.
        let f = Fake { auto: Some("9"), display: Some(OURS), ..Default::default() };
        let (r, asked) = resolve(&f, None);
        assert_eq!(r.as_deref(), Some(OURS));
        assert_eq!(asked, ["pid 4242", "auto", "id 9", "display 4242"]);
    }

    #[test]
    fn no_session_at_all() {
        let (r, asked) = resolve(&Fake::default(), Some("3"));
        assert_eq!(r, None);
        assert_eq!(asked, ["id 3", "pid 4242", "auto", "display 4242"]);
    }

    // ---------------------------------------------------------- rest ---

    #[test]
    fn session_bus_only_when_there_is_one() {
        assert!(session_bus_known(Some("unix:path=/run/user/1000/bus"), false));
        assert!(session_bus_known(None, true));
        assert!(!session_bus_known(None, false));
        assert!(!session_bus_known(Some(""), false));
    }

    #[test]
    fn backoff_grows_and_stops_growing() {
        let mut b = Backoff::new();
        let secs: Vec<u64> = (0..10).map(|_| b.next().as_secs()).collect();
        assert_eq!(secs, [2, 4, 8, 16, 32, 64, 128, 256, 300, 300]);
    }

    /// The shell against whatever this machine has: with no bus (a build
    /// machine, a container) it must stay quiet and never end or panic; on
    /// a desktop it may report the session's real state.
    #[test]
    fn watching_never_fails_whatever_the_machine_has() {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let mut rx = {
            let _in_rt = rt.enter();
            LogindSession.watch()
        };
        rt.block_on(async {
            let end = tokio::time::Instant::now() + Duration::from_millis(400);
            loop {
                match tokio::time::timeout_at(end, rx.recv()).await {
                    Ok(Some(e)) => println!("session event on this machine: {e:?}"),
                    Ok(None) => panic!("the watcher ended"),
                    Err(_) => break,
                }
            }
        });
        // Dropping the receiver ends the watcher.
        drop(rx);
        rt.shutdown_timeout(Duration::from_secs(2));
    }

    // ---------------------------------------------- a private bus ---

    /// A bus daemon of this test's own, so that nothing here touches the
    /// real session. `None`: `dbus-daemon` is not installed.
    struct TestBus {
        daemon: std::process::Child,
        address: String,
    }

    impl TestBus {
        fn start() -> Option<Self> {
            use std::io::BufRead;
            use std::process::{Command, Stdio};
            let mut daemon = Command::new("dbus-daemon")
                .args(["--session", "--nofork", "--nopidfile", "--print-address"])
                // Not the temporary directory: a socket path has to be short.
                .arg("--address=unix:dir=/tmp")
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .ok()?;
            let mut address = String::new();
            let read = daemon.stdout.take().and_then(|out| std::io::BufReader::new(out).read_line(&mut address).ok());
            let address = address.trim().to_string();
            let mut bus = TestBus { daemon, address };
            if read.is_none() || bus.address.is_empty() {
                bus.stop();
                return None;
            }
            Some(bus)
        }

        fn stop(&mut self) {
            let _ = self.daemon.kill();
            let _ = self.daemon.wait();
            // Killed, it leaves its socket behind ("unix:path=/tmp/dbus-…,guid=…").
            if let Some(socket) = self.address.split(',').find_map(|part| part.strip_prefix("unix:path=")) {
                let _ = std::fs::remove_file(socket);
            }
        }
    }

    impl Drop for TestBus {
        fn drop(&mut self) {
            self.stop();
        }
    }

    type Peer = (Conn, AbortOnDrop<dbus_tokio::connection::IOResourceError>);

    /// Another connection to the test bus, owning `name` if given.
    async fn peer(bus: &TestBus, name: Option<&'static str>) -> Peer {
        let p = connect(Bus::At(bus.address.clone())).await.expect("connect to the test bus");
        if let Some(name) = name {
            p.0.request_name(name, false, true, true).await.expect("own the name");
        }
        p
    }

    fn emit(from: &Conn, msg: Message) {
        use dbus::channel::Sender;
        from.send(msg).expect("signal sent");
    }

    fn refused(call: &Message) -> Message {
        call.error(&"org.freedesktop.DBus.Error.Failed".into(), c"not here")
    }

    /// A logind with one session, `OURS` (ID "7"), locked and in front.
    fn stand_in_logind(conn: &Conn) {
        use dbus::channel::{MatchingReceiver, Sender};
        conn.start_receive(
            MatchRule::new_method_call(),
            Box::new(|call, conn| {
                let path = call.path().map(|p| p.to_string()).unwrap_or_default();
                let iface = call.interface().map(|i| i.to_string()).unwrap_or_default();
                let member = call.member().map(|m| m.to_string()).unwrap_or_default();
                let reply = match (path.as_str(), iface.as_str(), member.as_str()) {
                    (LOGIND_PATH, MANAGER, "GetSession") if call.read1::<&str>() == Ok("7") => {
                        call.method_return().append1(dbus::Path::new(OURS).unwrap())
                    }
                    (LOGIND_PATH, PROPERTIES, "Get") if call.read2::<&str, &str>() == Ok((MANAGER, "PreparingForSleep")) => {
                        call.method_return().append1(Variant(false))
                    }
                    (OURS, PROPERTIES, "Get") if call.read2::<&str, &str>() == Ok((SESSION, "LockedHint")) => {
                        call.method_return().append1(Variant(true))
                    }
                    (OURS, PROPERTIES, "Get") if call.read2::<&str, &str>() == Ok((SESSION, "Active")) => {
                        call.method_return().append1(Variant(true))
                    }
                    _ => refused(&call),
                };
                let _ = conn.send(reply);
                true
            }),
        );
    }

    /// A screen saver that is not active, and says when it was asked.
    fn stand_in_saver(conn: &Conn, asked: mpsc::UnboundedSender<()>) {
        use dbus::channel::{MatchingReceiver, Sender};
        conn.start_receive(
            MatchRule::new_method_call(),
            Box::new(move |call, conn| {
                let reply = if call.member().as_deref() == Some("GetActive") {
                    let _ = asked.send(());
                    call.method_return().append1(false)
                } else {
                    refused(&call)
                };
                let _ = conn.send(reply);
                true
            }),
        );
    }

    async fn next(rx: &mut mpsc::UnboundedReceiver<SessionEvent>) -> SessionEvent {
        tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.expect("an event in time").expect("the watcher is running")
    }

    async fn quiet(rx: &mut mpsc::UnboundedReceiver<SessionEvent>, why: &str) {
        if let Ok(e) = tokio::time::timeout(Duration::from_millis(250), rx.recv()).await {
            panic!("{why}: {e:?}");
        }
    }

    /// The whole watcher against a bus of its own, with a stand-in logind
    /// and screen saver: subscriptions, first reads, whose signals count.
    #[test]
    fn watches_a_bus_end_to_end() {
        const GNOME: &str = "org.gnome.ScreenSaver";
        let Some(bus) = TestBus::start() else {
            eprintln!("skipped: dbus-daemon is not installed");
            return;
        };
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        rt.block_on(async {
            let logind = peer(&bus, Some(LOGIND)).await;
            stand_in_logind(&logind.0);
            let saver = peer(&bus, Some(GNOME)).await;
            let (asked_tx, mut asked) = mpsc::unbounded_channel();
            stand_in_saver(&saver.0, asked_tx);
            // Somebody on the bus who is neither.
            let stranger = peer(&bus, None).await;

            let (tx, mut rx) = mpsc::unbounded_channel();
            let at = Bus::At(bus.address.clone());
            let watcher = tokio::spawn(run(tx, Env { logind: at.clone(), savers: at, session_id: Some("7".into()) }));

            // Started in a locked session: said at once. By then the
            // session's signals are subscribed to.
            assert_eq!(next(&mut rx).await, Locked);
            tokio::time::timeout(Duration::from_secs(10), asked.recv()).await.expect("the screen saver is asked").unwrap();
            quiet(&mut rx, "in front, awake, screen saver off: nothing more to say").await;

            let sleep = |b: bool| signal(LOGIND_PATH, MANAGER, "PrepareForSleep").append1(b);
            let saver_active = |b: bool| signal("/org/gnome/ScreenSaver", GNOME, "ActiveChanged").append1(b);

            emit(&logind.0, props_changed(OURS, SESSION, &[("LockedHint", false)]));
            assert_eq!(next(&mut rx).await, Unlocked);
            emit(&logind.0, signal(OURS, SESSION, "Lock"));
            assert_eq!(next(&mut rx).await, Locked);
            emit(&logind.0, signal(OURS, SESSION, "Unlock"));
            assert_eq!(next(&mut rx).await, Unlocked);

            // Another session's signals.
            emit(&logind.0, signal(THEIRS, SESSION, "Lock"));
            emit(&logind.0, props_changed(THEIRS, SESSION, &[("LockedHint", true), ("Active", false)]));
            quiet(&mut rx, "another session's state").await;

            // Our session's signals, but not from logind: anyone on the bus
            // can send these, and none of them may count.
            emit(&stranger.0, signal(OURS, SESSION, "Lock"));
            emit(&stranger.0, props_changed(OURS, SESSION, &[("LockedHint", true), ("Active", false)]));
            emit(&stranger.0, sleep(true));
            emit(&stranger.0, saver_active(true));
            quiet(&mut rx, "signals from a stranger").await;

            emit(&logind.0, sleep(true));
            assert_eq!(next(&mut rx).await, PreparingForSleep);
            emit(&logind.0, sleep(false));
            assert_eq!(next(&mut rx).await, Resumed);

            emit(&logind.0, props_changed(OURS, SESSION, &[("Active", false)]));
            assert_eq!(next(&mut rx).await, Inactive);
            emit(&logind.0, props_changed(OURS, SESSION, &[("Active", true)]));
            assert_eq!(next(&mut rx).await, Active);

            emit(&saver.0, saver_active(true));
            assert_eq!(next(&mut rx).await, Locked);
            emit(&saver.0, saver_active(false));
            assert_eq!(next(&mut rx).await, Unlocked);
            emit(&saver.0, saver_active(true));
            assert_eq!(next(&mut rx).await, Locked);
            // The screen saver exits while active: it no longer holds the lock.
            drop(saver);
            assert_eq!(next(&mut rx).await, Unlocked);

            // The bus goes away: the watcher keeps what it knows, says
            // nothing, and stays up to try again.
            drop(bus);
            quiet(&mut rx, "a lost bus").await;
            assert!(!watcher.is_finished());
            // The controller goes away: so does the watcher.
            drop(rx);
            tokio::time::timeout(Duration::from_secs(10), watcher).await.expect("the watcher ends").unwrap();
        });
    }

    /// For trying a desktop by hand: prints what the watcher reports while
    /// you lock, unlock, switch sessions or suspend.
    ///
    /// `cargo test -p hidcast-app watch_this_session -- --ignored --nocapture`
    /// (`HIDCAST_WATCH_SECS` sets how long, 60 by default).
    #[test]
    #[ignore = "manual: prints this session's events as they happen"]
    fn watch_this_session() {
        let _ = env_logger::builder().filter_level(log::LevelFilter::Debug).try_init();
        let secs = std::env::var("HIDCAST_WATCH_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(60);
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let mut rx = {
            let _in_rt = rt.enter();
            LogindSession.watch()
        };
        let started = Instant::now();
        rt.block_on(async {
            let end = tokio::time::Instant::now() + Duration::from_secs(secs);
            while let Ok(Some(e)) = tokio::time::timeout_at(end, rx.recv()).await {
                println!("{:7.1} s  {e:?}", started.elapsed().as_secs_f32());
            }
        });
    }
}
