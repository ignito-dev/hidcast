//! Review of f0323d0, finding M3 (desktop half): after the receiver changes
//! its Bluetooth address (every boot and every 15 minutes of advertising,
//! `firmware/src/ble.rs:266` and `:299`), the link keeps connecting to the
//! cached, now dead, peripheral.
//!
//! `BleConnector` needs a real Bluetooth adapter, so it cannot be built here.
//! [`CachingConnector`] is a MODEL of it, following `ble.rs:251-349` step by
//! step: the peripheral is cached by `find`, reused without a scan while
//! cached, forgotten when `open` returns an error (`ble.rs:337-341`) and in
//! `session_failed` (`ble.rs:346-349`). The link actor under test is the
//! real one: what these tests exercise is that a connect attempt ended by
//! the actor's own `connect_timeout` (`link.rs:596-603`) drops the connect
//! future, so the connector's error branch never runs, and that the actor
//! does not call `session_failed` for `ConnectFailed` (`link.rs:541`).
//!
//! `stale_peripheral_whose_connect_hangs_is_forgotten` asserts the correct
//! behaviour and fails at f0323d0. A fix inside `BleConnector` alone (making
//! `connect` cancel-safe) would need the model updated to match.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use hidcast_link::mock::{MockConnector, MockReceiver};
use hidcast_link::{Connection, Connector, Link, LinkConfig, LinkError, LinkEvent};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::timeout;

const ID: u64 = 0x1122_3344_5566_7788;
const PSK: [u8; 32] = [0x42; 32];

#[derive(Default)]
struct Counters {
    /// The receiver's current Bluetooth address.
    address: AtomicU32,
    scans: AtomicU32,
    /// Connect attempts made to an address the receiver no longer uses.
    stale_connects: AtomicU32,
}

struct CachingConnector {
    inner: MockConnector,
    /// `BleConnector::peripheral`.
    cached: Option<u32>,
    /// What connecting to a dead address does: `false` = never completes
    /// (CoreBluetooth has no connect timeout; BlueZ answers after 20-30 s,
    /// no sooner than the link's own 20 s limit), `true` = the OS reports an
    /// error promptly.
    stale_connect_errors: bool,
    c: Arc<Counters>,
}

#[async_trait]
impl Connector for CachingConnector {
    async fn connect(&mut self) -> hidcast_link::Result<Connection> {
        // `BleConnector::find`: the cached peripheral, else scan and cache.
        let id = match self.cached {
            Some(id) => id,
            None => {
                self.c.scans.fetch_add(1, Ordering::SeqCst);
                let id = self.c.address.load(Ordering::SeqCst);
                self.cached = Some(id);
                id
            }
        };
        // `BleConnector::open`.
        let opened = if id == self.c.address.load(Ordering::SeqCst) {
            self.inner.connect().await
        } else {
            self.c.stale_connects.fetch_add(1, Ordering::SeqCst);
            if self.stale_connect_errors {
                Err(LinkError::Ble("connection failed".into()))
            } else {
                std::future::pending().await
            }
        };
        // `BleConnector::connect`, `ble.rs:335-343`.
        match opened {
            Ok(c) => Ok(c),
            Err(e) => {
                self.cached = None;
                Err(e)
            }
        }
    }

    fn session_failed(&mut self) {
        self.cached = None;
        self.inner.session_failed();
    }
}

async fn active_within(ev: &mut UnboundedReceiver<LinkEvent>, d: Duration) -> (bool, u32) {
    let mut attempts = 0;
    let r = timeout(d, async {
        loop {
            match ev.recv().await.expect("events closed") {
                LinkEvent::Active => return,
                LinkEvent::Connecting { .. } => attempts += 1,
                _ => {}
            }
        }
    })
    .await;
    (r.is_ok(), attempts)
}

/// Connect, then let the receiver reboot onto a new address. Returns
/// whether the link came back within ten minutes, the connect attempts it
/// made meanwhile, and the counters.
async fn receiver_changes_address(stale_connect_errors: bool) -> (bool, u32, Arc<Counters>) {
    let rx = MockReceiver::new(ID, PSK);
    let c = Arc::new(Counters::default());
    c.address.store(1, Ordering::SeqCst);
    let connector = CachingConnector { inner: rx.connector(), cached: None, stale_connect_errors, c: c.clone() };
    let (_link, mut ev) = Link::spawn(connector, LinkConfig::new(ID, PSK), None);
    assert!(active_within(&mut ev, Duration::from_secs(60)).await.0);
    assert_eq!(c.scans.load(Ordering::SeqCst), 1);

    // The dongle loses power and comes back: new random static address.
    c.address.store(2, Ordering::SeqCst);
    rx.drop_link();
    // The actor notices the drop on its next write (the 50 ms heartbeat).

    let (back, attempts) = active_within(&mut ev, Duration::from_secs(600)).await;
    (back, attempts, c)
}

#[tokio::test(start_paused = true)]
async fn stale_peripheral_whose_connect_hangs_is_forgotten() {
    let (back, attempts, c) = receiver_changes_address(false).await;
    eprintln!(
        "10 min after the address change: reconnected = {back}, connect attempts = {attempts}, \
         of which to the dead address = {}, scans = {}",
        c.stale_connects.load(Ordering::SeqCst),
        c.scans.load(Ordering::SeqCst)
    );
    assert!(back, "the link never rescanned: every attempt went to the cached, dead peripheral");
}

/// Control (passes at f0323d0): when the OS reports the failed connect
/// before the link's timeout, the connector's own cleanup runs and the next
/// attempt rescans.
#[tokio::test(start_paused = true)]
async fn control_stale_peripheral_whose_connect_errors_is_forgotten() {
    let (back, attempts, c) = receiver_changes_address(true).await;
    assert!(back);
    assert_eq!((attempts, c.stale_connects.load(Ordering::SeqCst), c.scans.load(Ordering::SeqCst)), (2, 1, 2));
}
