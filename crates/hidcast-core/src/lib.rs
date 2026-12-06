//! Platform-neutral HIDCast controller core, for the iOS app (and later
//! Android) through `hidcast-ffi`.
//!
//! - [`driver`]: the sans-IO session driver. The platform owns Bluetooth and
//!   a timer; the driver does the handshake, encryption, pacing, heartbeats,
//!   reconnect backoff, and chord / typing / macro jobs.
//! - [`pairing`]: the QR code + short code that share a receiver's current
//!   key with a phone. Together they give that key to whoever has both,
//!   until the receiver is given a new key.
//! - [`target`]: the effective target OS, the Cmd↔Ctrl swap policy and the
//!   command layer's OS-aware chords.
//! - [`typing`]: planning "type text" (line endings, unsupported characters,
//!   size limits, chunks, time estimates).
//! - [`trackpad`]: touches on a phone screen → pointer motion, clicks,
//!   drags and scrolling.
//! - [`advert_matches`]: is this Bluetooth advertisement our receiver?
//!
//! No async runtime and no I/O: the same code runs under Swift, Kotlin and
//! the desktop's tests.

pub mod backup;
pub mod driver;
pub mod pairing;
pub mod target;
pub mod trackpad;
pub mod typing;

pub use driver::{Driver, DriverConfig, DriverError, EndReason, Event, JobId, JobOutcome};
pub use hidcast_capture::HidKey;
pub use hidcast_capture::layout::{Layout, LayoutError};
pub use hidcast_proto::crypto::Psk;
pub use hidcast_proto::msg::{DeviceStatus, RejectReason, TargetOs};

use hidcast_proto::adv;

/// Does this advertisement come from the receiver holding `psk`?
///
/// `manufacturer_data` is the raw manufacturer-specific field as CoreBluetooth
/// (`kCBAdvDataManufacturerData`) and Android (`ScanRecord.getBytes` field)
/// report it: the 2-byte company ID, little endian, then the payload.
pub fn advert_matches(manufacturer_data: &[u8], psk: &Psk) -> bool {
    manufacturer_data.len() > 2
        && manufacturer_data[..2] == adv::COMPANY_ID.to_le_bytes()
        && adv::matches(psk, &manufacturer_data[2..])
}

/// GATT identifiers, as UUID strings for the platform Bluetooth APIs.
pub mod gatt {
    pub fn service_uuid() -> String {
        uuid_string(hidcast_proto::adv::SERVICE_UUID)
    }
    /// Host → receiver frames. Write without response.
    pub fn tx_uuid() -> String {
        uuid_string(hidcast_proto::adv::TX_CHAR_UUID)
    }
    /// Receiver → host frames. Notify.
    pub fn rx_uuid() -> String {
        uuid_string(hidcast_proto::adv::RX_CHAR_UUID)
    }
    /// The smallest ATT MTU the link works with (the platform should check
    /// its negotiated write length is at least `MIN_ATT_MTU - 3`).
    pub const MIN_ATT_MTU: u16 = hidcast_proto::frame::MIN_ATT_MTU;

    fn uuid_string(u: u128) -> String {
        let h = format!("{u:032x}");
        format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advert_with_company_prefix() {
        let psk = [3u8; 32];
        let mut d = adv::COMPANY_ID.to_le_bytes().to_vec();
        d.extend_from_slice(&adv::encode_mfg_data(&psk, &[1, 2, 3, 4]));
        assert!(advert_matches(&d, &psk));
        assert!(!advert_matches(&d, &[4u8; 32]));
        assert!(!advert_matches(&d[2..], &psk), "company ID is required");
        assert!(!advert_matches(&[], &psk));
    }

    #[test]
    fn uuids() {
        assert_eq!(gatt::service_uuid(), "5ea37ca7-42f4-463a-b4bd-61ea41930cce");
    }
}
