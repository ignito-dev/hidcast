//! [`CachingConnector`]: which peripheral a connect attempt goes to, and when
//! a peripheral that worked before is given up.
//!
//! The policy is kept apart from the Bluetooth stack ([`Peripherals`]) so
//! that it runs in tests exactly as it runs over btleplug
//! ([`BleConnector`](crate::ble::BleConnector)).
//!
//! A receiver has no fixed identity on the air. It takes a new random
//! address at every start and every 15 minutes while it advertises without
//! a connection, and to the host each address is a different peripheral. So
//! a remembered peripheral is only a shortcut for the reconnect after a
//! short dropout, and anything else than a connection that opens discards
//! it.

use std::time::Duration;

use async_trait::async_trait;
use futures::future::BoxFuture;
use tokio::time::{Instant, timeout};

use crate::transport::{Connection, Connector};
use crate::{LinkError, Result};

/// The Bluetooth side of a [`CachingConnector`]: finding the peripherals
/// that claim to be one receiver, and opening a connection to one of them.
#[async_trait]
pub trait Peripherals: Send + 'static {
    /// The stack's handle for a peripheral.
    type Id: Clone + PartialEq + Send + Sync + 'static;

    /// Scan for the receiver: every peripheral that claims to be it, the
    /// most promising first.
    async fn scan(&mut self) -> Result<Vec<Self::Id>>;

    /// Whether the stack still has `id`. A handle it has dropped is not
    /// worth a connect attempt.
    async fn knows(&mut self, id: &Self::Id) -> bool;

    /// Connect to `id` and set up the frame transport. It may take
    /// arbitrarily long (some stacks never give up on a connect); the
    /// caller limits it and may drop the future at any point.
    async fn open(&mut self, id: &Self::Id) -> Result<Connection>;

    /// What takes back an [`open`](Self::open) of `id` that failed or was
    /// given up part-way: cancel the pending connect, close a connection
    /// that is half set up. Without it the stack may complete the connect
    /// whenever the peripheral shows up, and hold the receiver's only
    /// connection with nobody using it.
    ///
    /// The future owns what it needs (it can outlive the attempt and the
    /// connector) and must finish in bounded time.
    fn abandon(&mut self, id: &Self::Id) -> BoxFuture<'static, ()>;
}

/// Connects to one receiver through [`Peripherals`]: to the peripheral of
/// the last connection while there is reason to trust it, after a scan
/// otherwise.
///
/// - The remembered peripheral is taken out for the duration of an attempt
///   and put back only when the connection opens. An attempt that fails,
///   runs out of time or is dropped by the link (its own timeout, a
///   shutdown) therefore leaves nothing behind, and the next one scans.
/// - Anyone can replay a receiver's advertisement (the tag proves nothing
///   until the handshake), so the peripheral is also forgotten after a
///   connection that didn't reach an active session
///   ([`Connector::session_failed`]).
/// - Of several candidates in a scan, the one that failed last is tried
///   last.
pub struct CachingConnector<P: Peripherals> {
    peripherals: P,
    cached: Option<P::Id>,
    /// Where the running or the last attempt went.
    last: Option<P::Id>,
    /// The last peripheral that failed: tried last.
    avoid: Option<P::Id>,
    /// Limit for one [`connect`](Connector::connect), scan included
    /// (default 16 s). Whatever the scan leaves of it is what opening the
    /// connection may take. Keep it a few seconds below
    /// [`LinkConfig::connect_timeout`](crate::LinkConfig::connect_timeout):
    /// an attempt that ends here cleans up after itself before the next
    /// one starts, one that the link cuts off can only do that on the side.
    pub connect_timeout: Duration,
    /// Limit for opening the remembered peripheral without a scan (default
    /// 6 s). A receiver that is still there answers well within it; one
    /// that restarted never does, and the sooner that attempt ends, the
    /// sooner the scan finds it under its new address.
    pub cached_timeout: Duration,
}

impl<P: Peripherals> CachingConnector<P> {
    pub fn over(peripherals: P) -> Self {
        Self {
            peripherals,
            cached: None,
            last: None,
            avoid: None,
            connect_timeout: Duration::from_secs(16),
            cached_timeout: Duration::from_secs(6),
        }
    }

    /// Skip the first scan: start with a peripheral that is already known.
    pub fn with_peripheral(mut self, id: P::Id) -> Self {
        self.cached = Some(id);
        self
    }

    pub fn peripherals(&self) -> &P {
        &self.peripherals
    }

    pub fn peripherals_mut(&mut self) -> &mut P {
        &mut self.peripherals
    }

    async fn pick(&mut self) -> Result<P::Id> {
        let mut found = self.peripherals.scan().await?;
        if found.len() > 1 {
            log::warn!(
                "{} peripherals advertise this receiver's tag (one may be an old address of it, or replaying it); \
                 trying the most likely one",
                found.len()
            );
        }
        // A stable sort: still best first, but the one that just failed
        // goes last.
        found.sort_by_key(|id| Some(id) == self.avoid.as_ref());
        found.into_iter().next().ok_or(LinkError::NotFound)
    }
}

#[async_trait]
impl<P: Peripherals> Connector for CachingConnector<P> {
    async fn connect(&mut self) -> Result<Connection> {
        let deadline = Instant::now() + self.connect_timeout;
        // Out of the cache before the first await: whatever ends this
        // attempt other than a success, a dropped future included, the
        // peripheral is not tried from memory again.
        let cached = self.cached.take();
        self.last = None;
        let (id, limit) = match cached {
            Some(id) if self.peripherals.knows(&id).await => (id, self.cached_timeout),
            _ => (self.pick().await?, self.connect_timeout),
        };
        self.last = Some(id.clone());

        let cleanup = Cleanup(Some(self.peripherals.abandon(&id)));
        let limit = limit.min(deadline.saturating_duration_since(Instant::now()));
        let opened = match timeout(limit, self.peripherals.open(&id)).await {
            Ok(r) => r,
            Err(_) => Err(LinkError::Timeout("connecting to the receiver")),
        };
        match opened {
            Ok(c) => {
                cleanup.disarm();
                self.cached = Some(id);
                Ok(c)
            }
            Err(e) => {
                cleanup.run().await;
                self.avoid = Some(id);
                Err(e)
            }
        }
    }

    fn session_failed(&mut self) {
        self.cached = None;
        if let Some(id) = self.last.take() {
            self.avoid = Some(id);
        }
    }
}

/// Takes back a connect attempt unless it succeeded. It runs as a task of
/// its own, so it completes also when the attempt's future is dropped:
/// part-way through opening, or while it waits for this cleanup.
struct Cleanup(Option<BoxFuture<'static, ()>>);

impl Cleanup {
    fn disarm(mut self) {
        self.0 = None;
    }

    async fn run(mut self) {
        if let Some(f) = self.0.take() {
            let _ = tokio::spawn(f).await;
        }
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(f) = self.0.take()
            && let Ok(rt) = tokio::runtime::Handle::try_current()
        {
            rt.spawn(f);
        }
    }
}
