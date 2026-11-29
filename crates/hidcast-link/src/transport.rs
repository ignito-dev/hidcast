//! Transport abstraction: one connected link that carries opaque frames.

use std::sync::Arc;

use async_trait::async_trait;
use futures::stream::BoxStream;

use crate::Result;

/// A connected link to one receiver.
#[async_trait]
pub trait Transport: Send + Sync + 'static {
    /// Send one frame (BLE: Write Without Response on the TX characteristic).
    /// Completion means the stack accepted the frame and has room for more;
    /// the link uses it as its pacing signal. An error means the link is gone.
    async fn send(&self, frame: &[u8]) -> Result<()>;

    /// Tear the connection down. Idempotent.
    async fn disconnect(&self);
}

/// What [`Connector::connect`] returns.
pub struct Connection {
    pub transport: Arc<dyn Transport>,
    /// Frames from the receiver (BLE: RX notifications). Ends when the link
    /// drops.
    pub notifications: BoxStream<'static, Vec<u8>>,
}

/// Establishes connections; called again by the link for every reconnect.
#[async_trait]
pub trait Connector: Send + 'static {
    async fn connect(&mut self) -> Result<Connection>;

    /// The last connection never reached an active session (handshake
    /// rejected, failed or timed out). A connector that caches which
    /// peripheral to use should forget it, so the next [`connect`] rescans
    /// and can pick a different one (e.g. the real receiver rather than an
    /// impostor replaying its advertisement). Wrappers must forward this.
    ///
    /// [`connect`]: Connector::connect
    fn session_failed(&mut self) {}
}
