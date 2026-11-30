//! Review of f0323d0, finding M3 (desktop half): after the receiver changes
//! its Bluetooth address (every boot and every 15 minutes of advertising,
//! `firmware/src/ble.rs:265` and `:298`), the link kept connecting to the
//! cached, now dead, peripheral.
//!
//! What is under test is the code the app runs: the link actor, and
//! [`CachingConnector`], which is `BleConnector` with btleplug swapped for
//! [`MockAir`] (the connector's scan / open / abandon calls, answered by a
//! [`MockReceiver`] behind an address that changes). Only the btleplug calls
//! themselves need hardware.
//!
//! Two things had to hold together for the bug: the link's own
//! `connect_timeout` dropped the connect future, so the connector's cleanup
//! after a failed open never ran; and the link didn't tell the connector
//! about a connect it had given up on. The first group of tests covers the
//! connector, the last test the link with a connector that has no time limit
//! of its own.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use hidcast_link::mock::{MockAir, MockConnector, MockPeripherals, MockReceiver};
use hidcast_link::{CachingConnector, Connection, Connector, Link, LinkConfig, LinkError, LinkEvent};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::{Instant, sleep, timeout};

const ID: u64 = 0x1122_3344_5566_7788;
const PSK: [u8; 32] = [0x42; 32];

/// The receiver under address 1, and the connector the app would use.
fn setup() -> (MockReceiver, MockAir, CachingConnector<MockPeripherals>) {
    let rx = MockReceiver::new(ID, PSK);
    let air = MockAir::new(&rx, 1);
    let connector = CachingConnector::over(air.peripherals());
    (rx, air, connector)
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
/// whether the link came back within ten minutes, how long that took, and
/// the connect attempts it made meanwhile.
async fn receiver_changes_address(dead_connects_fail: bool) -> (bool, Duration, u32, MockAir) {
    let (rx, air, connector) = setup();
    air.set_dead_connects_fail(dead_connects_fail);
    let (_link, mut ev) = Link::spawn(connector, LinkConfig::new(ID, PSK), None);
    assert!(active_within(&mut ev, Duration::from_secs(60)).await.0);
    assert_eq!(air.scans(), 1);

    // The dongle loses power and comes back: new random static address.
    air.set_address(2);
    rx.drop_link();
    // The actor notices the drop on its next write (the 50 ms heartbeat).

    let t0 = Instant::now();
    let (back, attempts) = active_within(&mut ev, Duration::from_secs(600)).await;
    (back, t0.elapsed(), attempts, air)
}

#[tokio::test(start_paused = true)]
async fn stale_peripheral_whose_connect_hangs_is_forgotten() {
    let (back, took, attempts, air) = receiver_changes_address(false).await;
    assert!(back, "the link never rescanned: every attempt went to the cached, dead peripheral");
    // One try from memory, cut short by the connector; then a scan.
    assert_eq!((attempts, air.opens(), air.scans()), (2, vec![1, 1, 2], 2));
    assert_eq!(air.abandoned(), [1], "the pending connect to the old address was cancelled");
    assert!(took < Duration::from_secs(10), "back after {took:?}");
}

/// When the OS reports the failed connect by itself, the next attempt
/// rescans just the same.
#[tokio::test(start_paused = true)]
async fn stale_peripheral_whose_connect_errors_is_forgotten() {
    let (back, took, attempts, air) = receiver_changes_address(true).await;
    assert!(back);
    assert_eq!((attempts, air.opens(), air.scans()), (2, vec![1, 1, 2], 2));
    assert_eq!(air.abandoned(), [1]);
    assert!(took < Duration::from_secs(2), "back after {took:?}");
}

/// The fast path the cache exists for: after a dropout with the receiver
/// still under its address, the reconnect needs no scan.
#[tokio::test(start_paused = true)]
async fn dropout_reconnects_from_memory() {
    let (rx, air, connector) = setup();
    let (_link, mut ev) = Link::spawn(connector, LinkConfig::new(ID, PSK), None);
    assert!(active_within(&mut ev, Duration::from_secs(60)).await.0);
    rx.drop_link();
    assert_eq!(active_within(&mut ev, Duration::from_secs(60)).await, (true, 1));
    assert_eq!((air.scans(), air.opens(), air.abandoned()), (1, vec![1, 1], vec![]));
}

/// The link's time limit (or a shutdown) drops `connect` in the middle of
/// an open. The peripheral must be out of the cache all the same, and the
/// connect the OS is still working on must be cancelled.
#[tokio::test(start_paused = true)]
async fn dropped_connect_forgets_the_peripheral_and_cancels_the_attempt() {
    let (_rx, air, mut connector) = setup();
    drop(connector.connect().await.expect("first connect"));
    air.set_address(2);

    // Cut off after 1 s, well inside the connector's own limits.
    assert!(timeout(Duration::from_secs(1), connector.connect()).await.is_err());
    sleep(Duration::from_millis(1)).await; // the cleanup runs as its own task
    assert_eq!(air.abandoned(), [1]);

    connector.connect().await.expect("a scan finds the new address");
    assert_eq!((air.scans(), air.opens()), (2, vec![1, 1, 2]));
}

/// A scan lists the address the OS remembers ahead of the one that answers
/// (or an impostor replays the advertisement, louder). Each failure moves
/// the peripheral that failed to the back, so the receiver gets its turn.
#[tokio::test(start_paused = true)]
async fn the_peripheral_that_failed_is_tried_last() {
    let (_rx, air, mut connector) = setup();
    air.set_ghosts(&[7]);

    let t0 = Instant::now();
    let e = connector.connect().await.err().expect("nobody answers on 7");
    assert!(matches!(e, LinkError::Timeout(_)), "{e}");
    assert_eq!(t0.elapsed(), connector.connect_timeout, "an attempt after a scan may use the whole limit");
    assert_eq!(air.abandoned(), [7]);

    connector.connect().await.expect("the receiver, now first");
    assert_eq!((air.scans(), air.opens()), (2, vec![7, 1]));
}

/// The same when the ghost does answer but fails the handshake (the link
/// reports that with `session_failed`).
#[tokio::test(start_paused = true)]
async fn a_failed_session_forgets_the_peripheral_and_tries_it_last() {
    let (_rx, air, mut connector) = setup();
    drop(connector.connect().await.expect("connect"));
    connector.session_failed();
    air.set_ghosts(&[1]); // listed twice now: only the order matters
    air.set_address(2);
    connector.connect().await.expect("rescanned, and went to 2 first");
    assert_eq!((air.scans(), air.opens()), (2, vec![1, 2]));
}

/// A handle the stack has dropped isn't tried at all.
#[tokio::test(start_paused = true)]
async fn a_peripheral_the_stack_forgot_is_not_tried() {
    let (_rx, air, mut connector) = setup();
    drop(connector.connect().await.expect("first connect"));
    air.forget(1);
    air.set_address(2);
    connector.connect().await.expect("straight to a scan");
    assert_eq!((air.scans(), air.opens()), (2, vec![1, 2]));
}

/// A connector without a time limit of its own, caching like the mobile
/// platforms do: it keeps the peripheral until told that the attempt failed.
struct TrustingConnector {
    inner: MockConnector,
    cached: bool,
    scans: Arc<AtomicU32>,
    /// The cached peripheral no longer answers.
    dead: bool,
}

#[async_trait]
impl Connector for TrustingConnector {
    async fn connect(&mut self) -> hidcast_link::Result<Connection> {
        if !self.cached {
            self.scans.fetch_add(1, Ordering::SeqCst);
            self.cached = true;
            self.dead = false;
        }
        if self.dead {
            std::future::pending::<()>().await;
        }
        self.inner.connect().await
    }

    fn session_failed(&mut self) {
        self.cached = false;
        self.inner.session_failed();
    }
}

/// The link tells the connector about a connect it stopped waiting for, so
/// that any connector can drop what it was waiting on.
#[tokio::test(start_paused = true)]
async fn link_reports_a_connect_it_gave_up_on() {
    let rx = MockReceiver::new(ID, PSK);
    let scans = Arc::new(AtomicU32::new(0));
    let connector = TrustingConnector { inner: rx.connector(), cached: true, scans: scans.clone(), dead: true };
    let cfg = LinkConfig::new(ID, PSK);
    let limit = cfg.connect_timeout;
    let (_link, mut ev) = Link::spawn(connector, cfg, None);

    let t0 = Instant::now();
    let (back, attempts) = active_within(&mut ev, Duration::from_secs(600)).await;
    assert!(back, "the link kept waiting on the dead peripheral");
    assert_eq!((attempts, scans.load(Ordering::SeqCst), rx.session_failures()), (2, 1, 1));
    // One timed-out attempt and the first backoff step.
    assert_eq!(t0.elapsed(), limit + Duration::from_millis(250));
}
