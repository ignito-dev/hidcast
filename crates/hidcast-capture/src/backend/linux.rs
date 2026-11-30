//! Linux backend: evdev on every keyboard and mouse, one poll(2) thread, no
//! tokio. Reads are non-exclusive while released (so the desktop keeps
//! working and verdicts don't matter); grabbing is `EVIOCGRAB` on every
//! device. Hotplug is handled by rescanning `/dev/input` every 2 s. The
//! kernel drops the grab automatically when the process exits.
//!
//! A grab is all or nothing: if a device can't be grabbed, every device is
//! let go again and the sink is told ([`EventSink::on_grab_failed`]), so
//! nobody is shown "captured" while a keyboard still types into this
//! computer. The exception is a device another program already holds
//! exclusively (a key remapper such as keyd or kmonad, a VM with evdev
//! passthrough): the kernel then delivers its events to that program only,
//! neither to us nor to the desktop, so there is nothing to take over and
//! nothing that could leak. A remapper's own virtual keyboard is a device
//! like any other and is grabbed.
//!
//! A device that disappears (unplugged, Bluetooth keyboard asleep) can't
//! send the releases of what it held, so they are sent for it.
//!
//! Works on X11, Wayland and the console. Needs read access to
//! `/dev/input/event*` (the `input` group or a udev rule) — that is
//! keylogger-level access, so document it to users.

use std::collections::{BTreeSet, HashSet};
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use evdev::raw_stream::RawDevice;
use evdev::{KeyCode, RelativeAxisCode};
use hidcast_proto::hid::button;

use crate::keymap::OsKey;
use crate::{CaptureBackend, CaptureError, EventSink, RawEvent, Result};

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_REL: u16 = 0x02;
const SYN_REPORT: u16 = 0;
const REL_X: u16 = 0x00;
const REL_Y: u16 = 0x01;
const REL_HWHEEL: u16 = 0x06;
const REL_WHEEL: u16 = 0x08;
const REL_WHEEL_HI_RES: u16 = 0x0B;
const REL_HWHEEL_HI_RES: u16 = 0x0C;
const RESCAN_EVERY: Duration = Duration::from_secs(2);

fn permission_message() -> String {
    "cannot read /dev/input/event*: add your user to the `input` group \
     (`sudo usermod -aG input $USER`, then log out and back in) or install a udev rule granting \
     this app access. Note this is keylogger-level access to every keyboard and mouse."
        .into()
}

/// Map an evdev button code to a HID button bit.
pub(crate) fn evdev_button(code: u16) -> Option<u8> {
    Some(match code {
        0x110 => button::LEFT,
        0x111 => button::RIGHT,
        0x112 => button::MIDDLE,
        0x113 | 0x116 => button::BACK,    // BTN_SIDE, BTN_BACK
        0x114 | 0x115 => button::FORWARD, // BTN_EXTRA, BTN_FORWARD
        _ => return None,
    })
}

fn event_paths() -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir("/dev/input") else { return Vec::new() };
    let mut v: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("event")))
        .collect();
    v.sort();
    v
}

/// Ok if at least one input device can be opened.
pub fn check_permissions() -> Result<()> {
    let paths = event_paths();
    if paths.is_empty() {
        return Err(CaptureError::Unsupported("no /dev/input/event* devices".into()));
    }
    let mut denied = false;
    for p in &paths {
        match std::fs::File::open(p) {
            Ok(_) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => denied = true,
            Err(_) => {}
        }
    }
    if denied {
        Err(CaptureError::PermissionDenied(permission_message()))
    } else {
        Err(CaptureError::Os("no input device could be opened".into()))
    }
}

struct Dev {
    path: PathBuf,
    dev: RawDevice,
    grabbed: bool,
    hires_v: bool,
    hires_h: bool,
    /// Motion accumulated until SYN_REPORT: dx, dy, v120, h120.
    pending: (i32, i32, i32, i32),
    held: Held,
}

/// The keys and buttons one device has down, as reported to the sink.
#[derive(Default, Debug, PartialEq, Eq)]
struct Held {
    keys: BTreeSet<u16>,
    buttons: u8,
}

impl Held {
    fn key(&mut self, code: u16, down: bool) {
        if down {
            self.keys.insert(code);
        } else {
            self.keys.remove(&code);
        }
    }

    fn button(&mut self, bit: u8, down: bool) {
        if down {
            self.buttons |= bit;
        } else {
            self.buttons &= !bit;
        }
    }

    /// Tell the sink that everything this device held is up. For a device
    /// that is gone: its own releases will never come, and the sink would
    /// keep the keys down on the target, and wait for them before the next
    /// grab.
    fn release_all(&mut self, sink: &dyn EventSink) {
        for code in std::mem::take(&mut self.keys) {
            sink.on_event(RawEvent::Key { code: OsKey::Evdev(code), down: false, repeat: false });
        }
        for bit in (0..8).map(|b| 1u8 << b).filter(|b| self.buttons & b != 0) {
            sink.on_event(RawEvent::MouseButton { button: bit, down: false });
        }
        self.buttons = 0;
    }
}

fn open_device(path: &Path) -> io::Result<Option<Dev>> {
    let dev = RawDevice::open(path)?;
    let keys = dev.supported_keys();
    let rel = dev.supported_relative_axes();
    let keyboard = keys.is_some_and(|k| {
        (k.contains(KeyCode::KEY_A) && k.contains(KeyCode::KEY_Z)) || k.contains(KeyCode::KEY_VOLUMEUP)
    });
    let mouse = rel.is_some_and(|r| r.contains(RelativeAxisCode::REL_X) && r.contains(RelativeAxisCode::REL_Y));
    if !keyboard && !mouse {
        return Ok(None);
    }
    let fd = dev.as_raw_fd();
    unsafe {
        let fl = libc::fcntl(fd, libc::F_GETFL);
        libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
    }
    let hires_v = rel.is_some_and(|r| r.contains(RelativeAxisCode::REL_WHEEL_HI_RES));
    let hires_h = rel.is_some_and(|r| r.contains(RelativeAxisCode::REL_HWHEEL_HI_RES));
    log::info!("evdev: using {} ({})", path.display(), dev.name().unwrap_or("?"));
    Ok(Some(Dev { path: path.to_owned(), dev, grabbed: false, hires_v, hires_h, pending: (0, 0, 0, 0), held: Held::default() }))
}

struct Shared {
    stop: AtomicBool,
    grab_req: AtomicBool,
    wake_fd: i32,
}

impl Shared {
    fn wake(&self) {
        let one: u64 = 1;
        unsafe {
            libc::write(self.wake_fd, &one as *const u64 as *const _, 8);
        }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        unsafe {
            libc::close(self.wake_fd);
        }
    }
}

pub struct EvdevBackend {
    thread: Option<JoinHandle<()>>,
    shared: Option<Arc<Shared>>,
}

impl EvdevBackend {
    pub fn new() -> Self {
        Self { thread: None, shared: None }
    }
}

impl Default for EvdevBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl CaptureBackend for EvdevBackend {
    fn name(&self) -> &'static str {
        "linux-evdev"
    }

    fn start(&mut self, sink: Arc<dyn EventSink>) -> Result<()> {
        if self.thread.is_some() {
            return Err(CaptureError::AlreadyStarted);
        }
        check_permissions()?;
        let mut devs = Vec::new();
        let mut seen = HashSet::new();
        for p in event_paths() {
            seen.insert(p.clone());
            if let Ok(Some(d)) = open_device(&p) {
                devs.push(d);
            }
        }
        if devs.is_empty() {
            return Err(CaptureError::PermissionDenied(permission_message()));
        }
        let wake_fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if wake_fd < 0 {
            return Err(CaptureError::Os(io::Error::last_os_error().to_string()));
        }
        let shared = Arc::new(Shared { stop: AtomicBool::new(false), grab_req: AtomicBool::new(false), wake_fd });
        let sh = shared.clone();
        let t = std::thread::Builder::new()
            .name("hidcast-evdev".into())
            .spawn(move || run(sink, sh, devs, seen))
            .map_err(|e| CaptureError::Os(e.to_string()))?;
        self.thread = Some(t);
        self.shared = Some(shared);
        Ok(())
    }

    fn set_grab(&mut self, grab: bool) -> Result<()> {
        let sh = self.shared.as_ref().ok_or(CaptureError::NotStarted)?;
        sh.grab_req.store(grab, Ordering::Release);
        sh.wake();
        Ok(())
    }

    fn stop(&mut self) {
        if let Some(sh) = self.shared.take() {
            sh.stop.store(true, Ordering::Release);
            sh.grab_req.store(false, Ordering::Release);
            sh.wake();
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for EvdevBackend {
    fn drop(&mut self) {
        self.stop();
    }
}

/// How `EVIOCGRAB` went for one device.
#[derive(Debug, PartialEq, Eq)]
enum GrabTry {
    Grabbed,
    /// Another program holds the device exclusively (`EBUSY`).
    Busy,
    /// The device is going away (`ENODEV`); the next read drops it.
    Gone,
    Failed(String),
}

fn classify_grab(r: io::Result<()>) -> GrabTry {
    match r {
        Ok(()) => GrabTry::Grabbed,
        Err(e) => match e.raw_os_error() {
            Some(libc::EBUSY) => GrabTry::Busy,
            Some(libc::ENODEV) => GrabTry::Gone,
            _ => GrabTry::Failed(e.to_string()),
        },
    }
}

/// The outcome of grabbing every device.
#[derive(Default, Debug)]
struct GrabTally {
    grabbed: usize,
    busy: usize,
    failed: Option<String>,
}

impl GrabTally {
    fn add(&mut self, path: &Path, t: GrabTry) {
        match t {
            GrabTry::Grabbed => self.grabbed += 1,
            GrabTry::Busy => self.busy += 1,
            GrabTry::Gone => {}
            GrabTry::Failed(e) => {
                self.failed.get_or_insert_with(|| format!("{}: {e}", path.display()));
            }
        }
    }

    /// `Err`: input is not exclusively ours, with the reason. One device
    /// that can't be grabbed is enough, and so is every device being held
    /// by someone else: then nothing typed here reaches us at all. No
    /// devices is not a failure (a Bluetooth keyboard that fell asleep
    /// while captured): there is nothing to leak, and it is grabbed when it
    /// comes back.
    fn verdict(self) -> Result<(), String> {
        if let Some(e) = self.failed {
            return Err(format!("could not grab {e}"));
        }
        if self.grabbed == 0 && self.busy > 0 {
            return Err("every keyboard and mouse is held by another program".into());
        }
        Ok(())
    }
}

fn ungrab(d: &mut Dev) {
    if d.grabbed {
        if let Err(e) = d.dev.ungrab() {
            // Nothing more to do: the kernel drops the grab with the fd.
            log::debug!("evdev: ungrab {}: {e}", d.path.display());
        }
        d.grabbed = false;
    }
}

/// Grab every device, or none: see the module docs. `warned` keeps a failure
/// that repeats (the sink still asks for the grab) to one log line.
fn sync_grab(sink: &dyn EventSink, sh: &Shared, devs: &mut [Dev], warned: &mut bool) {
    let want = sh.grab_req.load(Ordering::Acquire) || sink.wants_grab();
    if !want {
        *warned = false;
        devs.iter_mut().for_each(ungrab);
        return;
    }
    let mut tally = GrabTally::default();
    for d in devs.iter_mut() {
        let t = if d.grabbed { GrabTry::Grabbed } else { classify_grab(d.dev.grab()) };
        d.grabbed = t == GrabTry::Grabbed;
        tally.add(&d.path, t);
    }
    if let Err(why) = tally.verdict() {
        if !std::mem::replace(warned, true) {
            log::warn!("evdev: {why}; releasing every device");
        }
        devs.iter_mut().for_each(ungrab);
        sink.on_grab_failed();
    }
}

fn process(sink: &dyn EventSink, d: &mut Dev, ty: u16, code: u16, value: i32) {
    match ty {
        EV_KEY => {
            if let Some(b) = evdev_button(code) {
                if value != 2 {
                    d.held.button(b, value != 0);
                    sink.on_event(RawEvent::MouseButton { button: b, down: value != 0 });
                }
            } else if !(0x100..0x160).contains(&code) {
                d.held.key(code, value != 0);
                sink.on_event(RawEvent::Key { code: OsKey::Evdev(code), down: value != 0, repeat: value == 2 });
            }
        }
        EV_REL => {
            let p = &mut d.pending;
            match code {
                REL_X => p.0 += value,
                REL_Y => p.1 += value,
                REL_WHEEL if !d.hires_v => p.2 += value * 120,
                REL_HWHEEL if !d.hires_h => p.3 += value * 120,
                REL_WHEEL_HI_RES => p.2 += value,
                REL_HWHEEL_HI_RES => p.3 += value,
                _ => {}
            }
        }
        EV_SYN if code == SYN_REPORT => {
            let (dx, dy, v, h) = std::mem::take(&mut d.pending);
            if dx != 0 || dy != 0 {
                sink.on_event(RawEvent::MouseMove { dx, dy });
            }
            if v != 0 || h != 0 {
                sink.on_event(RawEvent::Scroll { v120: v, h120: h });
            }
        }
        _ => {}
    }
}

fn run(sink: Arc<dyn EventSink>, sh: Arc<Shared>, mut devs: Vec<Dev>, mut seen: HashSet<PathBuf>) {
    let mut last_scan = Instant::now();
    let mut events = Vec::with_capacity(64);
    let mut grab_warned = false;
    while !sh.stop.load(Ordering::Acquire) {
        sync_grab(&*sink, &sh, &mut devs, &mut grab_warned);

        let mut fds: Vec<libc::pollfd> = Vec::with_capacity(devs.len() + 1);
        fds.push(libc::pollfd { fd: sh.wake_fd, events: libc::POLLIN, revents: 0 });
        fds.extend(devs.iter().map(|d| libc::pollfd { fd: d.dev.as_raw_fd(), events: libc::POLLIN, revents: 0 }));
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 250) };
        if n < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            log::error!("evdev poll: {}", io::Error::last_os_error());
            break;
        }
        if fds[0].revents != 0 {
            let mut buf = 0u64;
            unsafe {
                libc::read(sh.wake_fd, &mut buf as *mut u64 as *mut _, 8);
            }
        }
        let mut dead = Vec::new();
        for (i, pfd) in fds.iter().enumerate().skip(1) {
            if pfd.revents == 0 {
                continue;
            }
            let d = &mut devs[i - 1];
            events.clear();
            match d.dev.fetch_events() {
                Ok(it) => events.extend(it.map(|e| (e.event_type().0, e.code(), e.value()))),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => {
                    log::info!("evdev: {} gone: {e}", d.path.display());
                    dead.push(i - 1);
                    continue;
                }
            }
            for &(ty, code, value) in &events {
                process(&*sink, d, ty, code, value);
            }
            // Apply grab changes from the router right away (e.g. the
            // deferred grab once the last key is released).
            sync_grab(&*sink, &sh, &mut devs, &mut grab_warned);
        }
        for i in dead.into_iter().rev() {
            let mut d = devs.remove(i);
            seen.remove(&d.path);
            d.held.release_all(&*sink);
        }

        if last_scan.elapsed() >= RESCAN_EVERY {
            last_scan = Instant::now();
            for p in event_paths() {
                if seen.insert(p.clone()) {
                    match open_device(&p) {
                        Ok(Some(d)) => devs.push(d),
                        Ok(None) => {}
                        // Not ready yet (udev still applying permissions): retry later.
                        Err(_) => {
                            seen.remove(&p);
                        }
                    }
                }
            }
        }
    }
    devs.iter_mut().for_each(ungrab);
    sink.on_capture_lost();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons() {
        assert_eq!(evdev_button(0x110), Some(button::LEFT));
        assert_eq!(evdev_button(0x113), Some(button::BACK));
        assert_eq!(evdev_button(0x115), Some(button::FORWARD));
        assert_eq!(evdev_button(0x14A), None); // BTN_TOUCH
    }

    #[derive(Default)]
    struct Log(std::sync::Mutex<Vec<RawEvent>>);
    impl EventSink for Log {
        fn on_event(&self, ev: RawEvent) -> crate::Verdict {
            self.0.lock().unwrap().push(ev);
            crate::Verdict::Pass
        }
    }

    #[test]
    fn a_vanished_device_releases_what_it_held() {
        const KEY_A: u16 = 30;
        const KEY_LEFTSHIFT: u16 = 42;
        let mut h = Held::default();
        h.key(KEY_LEFTSHIFT, true);
        h.key(KEY_A, true);
        h.key(KEY_A, true); // autorepeat
        h.key(KEY_A, false);
        h.key(KEY_A, true);
        h.button(button::LEFT, true);
        h.button(button::RIGHT, true);
        h.button(button::RIGHT, false);
        let log = Log::default();
        h.release_all(&log);
        assert_eq!(
            *log.0.lock().unwrap(),
            vec![
                RawEvent::Key { code: OsKey::Evdev(KEY_A), down: false, repeat: false },
                RawEvent::Key { code: OsKey::Evdev(KEY_LEFTSHIFT), down: false, repeat: false },
                RawEvent::MouseButton { button: button::LEFT, down: false },
            ]
        );
        assert_eq!(h, Held::default());
        // Nothing held: nothing sent.
        h.release_all(&log);
        assert_eq!(log.0.lock().unwrap().len(), 3);
    }

    fn tally(tries: Vec<GrabTry>) -> Result<(), String> {
        let mut t = GrabTally::default();
        for (i, x) in tries.into_iter().enumerate() {
            t.add(Path::new(&format!("/dev/input/event{i}")), x);
        }
        t.verdict()
    }

    #[test]
    fn grab_is_all_or_nothing() {
        use GrabTry::*;
        assert_eq!(tally(vec![Grabbed, Grabbed]), Ok(()));
        // One device that can't be grabbed spoils it, wherever it is.
        let e = tally(vec![Grabbed, Failed("Operation not permitted".into()), Grabbed]).unwrap_err();
        assert_eq!(e, "could not grab /dev/input/event1: Operation not permitted");
        assert!(tally(vec![Failed("x".into()), Busy]).is_err());
        // Held by a remapper: its events reach neither us nor the desktop.
        assert_eq!(tally(vec![Busy, Grabbed]), Ok(()));
        // Unplugged in this very moment.
        assert_eq!(tally(vec![Gone, Grabbed]), Ok(()));
        // Everything held by someone else: nothing typed here would reach us.
        assert_eq!(tally(vec![Busy, Busy]).unwrap_err(), "every keyboard and mouse is held by another program");
        // No device left (the only keyboard fell asleep): nothing to leak.
        assert_eq!(tally(vec![Gone]), Ok(()));
        assert_eq!(tally(vec![]), Ok(()));
    }

    #[test]
    fn grab_errors_by_kind() {
        assert_eq!(classify_grab(Ok(())), GrabTry::Grabbed);
        assert_eq!(classify_grab(Err(io::Error::from_raw_os_error(libc::EBUSY))), GrabTry::Busy);
        assert_eq!(classify_grab(Err(io::Error::from_raw_os_error(libc::ENODEV))), GrabTry::Gone);
        assert!(matches!(classify_grab(Err(io::Error::from_raw_os_error(libc::EPERM))), GrabTry::Failed(_)));
        assert!(matches!(classify_grab(Err(io::Error::other("odd"))), GrabTry::Failed(_)));
    }
}
