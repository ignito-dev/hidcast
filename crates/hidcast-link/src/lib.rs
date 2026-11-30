//! HIDCast host link: BLE central, session handshake, coalescing sender,
//! heartbeat and reconnect.
//!
//! - [`transport`]: the [`Transport`] / [`Connector`] abstraction the link
//!   runs on, so the same actor drives real BLE ([`ble`]) and the in-memory
//!   [`mock`] receiver used in tests.
//! - [`caching`]: [`CachingConnector`], the rules for which peripheral a
//!   connect attempt goes to, over any Bluetooth stack.
//! - [`ble`]: btleplug implementation and [`ble::scan`].
//! - [`link`]: the [`Link`] actor and its [`LinkHandle`].
//! - [`layout`]: character → key tables for `type_text` (re-exported from
//!   `hidcast-capture`, where mobile builds can reach them without BLE).
//!
//! ```no_run
//! # async fn demo(dev_id: u64, psk: [u8; 32]) -> Result<(), hidcast_link::LinkError> {
//! use hidcast_link::{ble, Link, LinkConfig, Layout};
//! let connector = ble::BleConnector::new(dev_id, psk).await?;
//! let (link, mut events) = Link::spawn(connector, LinkConfig::new(dev_id, psk), None);
//! link.wait_active(std::time::Duration::from_secs(10)).await?;
//! link.type_text("hello\n", Layout::EnUs).await?;
//! link.shutdown().await;
//! # Ok(()) }
//! ```

pub mod ble;
pub mod caching;
pub mod link;
pub mod mock;
pub mod transport;

pub use hidcast_capture::layout::{self, Layout, LayoutError};
pub use caching::{CachingConnector, Peripherals};
pub use link::{DisconnectReason, Link, LinkConfig, LinkEvent, LinkHandle, LinkJob, MouseSource};
pub use transport::{Connection, Connector, Transport};
/// Re-exported: carried by [`LinkEvent::TargetOs`].
pub use hidcast_proto::os_detect::TargetOs;

use hidcast_proto::msg::RejectReason;
use hidcast_proto::session::SessionError;

#[derive(Debug, Clone, thiserror::Error)]
pub enum LinkError {
    #[error("Bluetooth: {0}")]
    Ble(String),
    #[error("no Bluetooth adapter found")]
    NoAdapter,
    #[error("receiver not found (is it powered and advertising?)")]
    NotFound,
    #[error("receiver has no HIDCast service/characteristics: {0}")]
    MissingCharacteristic(String),
    #[error("transport closed")]
    Closed,
    #[error("timed out: {0}")]
    Timeout(&'static str),
    #[error("receiver rejected the handshake: {0:?}")]
    Rejected(RejectReason),
    #[error("session error: {0:?}")]
    Session(SessionError),
    #[error("link is not active")]
    NotActive,
    #[error("link stopped")]
    Stopped,
    #[error(transparent)]
    Layout(#[from] LayoutError),
    #[error("random number generator failed: {0}")]
    Rng(String),
}

impl From<btleplug::Error> for LinkError {
    fn from(e: btleplug::Error) -> Self {
        LinkError::Ble(e.to_string())
    }
}

pub type Result<T, E = LinkError> = std::result::Result<T, E>;
