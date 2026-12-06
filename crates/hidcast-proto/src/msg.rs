//! Messages carried over the link. Serialized with `postcard`.
//!
//! Handshake messages travel in plaintext frames; everything else is sealed
//! (see [`crate::frame`]).

use serde::{Deserialize, Serialize};

use crate::hid::{KeyboardReport, MouseReport};
pub use crate::os_detect::TargetOs;

pub const NONCE_LEN: usize = 32;

/// Plaintext, host → device. Starts a session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HandshakeH2D {
    Hello { proto: u8, dev_id: u64, nonce: [u8; NONCE_LEN] },
}

/// Plaintext, device → host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HandshakeD2H {
    Challenge { proto: u8, nonce: [u8; NONCE_LEN] },
    Reject(RejectReason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RejectReason {
    /// Protocol version mismatch; the device's version is in `Challenge`-less reply.
    Version(u8),
    /// Hello names a different dev_id than this device holds.
    UnknownDevice,
    /// Device has no key page (not provisioned).
    NotProvisioned,
    /// Too many handshakes / auth failures; try again later.
    RateLimited,
}

/// Sealed, host → device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostMsg {
    /// First sealed message of a session; proves the host derived the keys.
    Confirm,
    Keyboard(KeyboardReport),
    Mouse(MouseReport),
    /// Consumer page usage currently held (0 = none), e.g. 0x00E9 Volume Up.
    Consumer(u16),
    /// System Control usage currently held (0 = none), see [`crate::hid::system`].
    System(u8),
    /// Release every key/button on every interface.
    ReleaseAll,
    /// Keep-alive. Device releases everything if no valid frame arrives
    /// within [`LINK_TIMEOUT_MS`].
    Heartbeat,
    /// Asks whether the reports sent before it have reached the target. The
    /// device answers [`DeviceMsg::SyncAck`] with the same number once they
    /// have, and does not answer at all if they will not: there is no
    /// negative reply. The host bounds the wait itself and, without an
    /// answer, should release everything, because it cannot know how far the
    /// reports got. Used to pace typing and macros.
    ///
    /// "Reached the target" means (receiver firmware 0.2.4 and later):
    ///
    /// - keyboard reports: the target has collected them over USB. A report
    ///   that leaves a key or modifier down only has to be in the USB
    ///   endpoint while it is the newest one; the report after it cannot go
    ///   out before the target has collected it. So a `Sync` after the
    ///   all-released report vouches for every keyboard report so far, and
    ///   an operation that ends with one cannot be acknowledged with a key
    ///   stuck down;
    /// - mouse and consumer/system reports: their USB endpoint has taken
    ///   them. An interface the target does not read at all (a BIOS usually
    ///   reads the boot keyboard and nothing else) is left out rather than
    ///   holding up the answer.
    ///
    /// There is no answer when a report before the `Sync` was thrown away
    /// instead: the target is suspended or has not configured the receiver,
    /// a release-all dropped the report while it was still pending (the link
    /// watchdog, a USB reset or suspend, or a [`ReleaseAll`](Self::ReleaseAll)
    /// sent after the `Sync`), or its queue overflowed. A `Sync` sent after
    /// a `ReleaseAll` asks about the release. One with no report before it
    /// is answered at once, with or without a target. The receiver stops
    /// waiting after about a second.
    ///
    /// Firmware before 0.2.4 answered within 100 ms whether or not the
    /// reports had gone out: from such a receiver a `SyncAck` only means
    /// that it received them.
    Sync(u32),
    /// Blink the LED so the user can find this receiver.
    Identify,
    /// Reboot into the board's bootloader (UF2 drive / Nordic DFU) for a
    /// firmware update. Only honoured inside an authenticated session, so
    /// the target PC can't trigger it. The device answers
    /// [`DeviceMsg::EnteringBootloader`], releases everything and resets.
    /// The bootloader then mounts on whatever the dongle is plugged into, so
    /// hosts only send this when the dongle is on their own USB port.
    EnterBootloader,
    /// The host's keyboard and mouse are controlling the target now
    /// (`true`), or stopped (`false`). Only for the receiver's light. Sent
    /// only to a receiver that announced [`feature::CONTROLLING`]: older
    /// firmware can't decode it and would end the session.
    Controlling(bool),
    /// Wake the target if it is asleep, as a key on a USB keyboard does
    /// (USB remote wake-up). Nothing is typed. Sent only to a receiver that
    /// said [`DeviceMsg::CanWake`]`(true)`: firmware before 0.2.9 can't
    /// decode it and would end the session.
    Wake,
}

/// What a receiver's firmware understands beyond the first protocol
/// ([`DeviceMsg::Features`]).
pub mod feature {
    /// [`super::HostMsg::Controlling`] (firmware 0.2.8 and later).
    pub const CONTROLLING: u8 = 1 << 0;
}

/// Sealed, device → host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeviceMsg {
    Confirm,
    /// Keyboard LED state set by the target PC (see [`crate::hid::led`]).
    Leds(u8),
    /// The reports before [`HostMsg::Sync`] with this number have reached
    /// the target (see there for what that means, and for when no answer
    /// comes). Sent in the order of the `Sync`s.
    SyncAck(u32),
    Status(DeviceStatus),
    /// Reply to [`HostMsg::EnterBootloader`]: the device resets into its
    /// bootloader right after sending this.
    EnteringBootloader,
    /// Smoothed RSSI (dBm) the receiver measures on the host's packets for
    /// this connection. Sent once the session is active, then whenever it
    /// moves by at least [`LINK_QUALITY_DELTA_DB`], and at least every
    /// [`LINK_QUALITY_REFRESH_MS`].
    LinkQuality { rssi: i8 },
    /// The receiver's guess at the target PC's OS from USB enumeration
    /// ([`crate::os_detect`]). Sent once the session is active (also when
    /// still `Unknown`, so the host knows the firmware supports detection),
    /// then whenever the settled guess changes, e.g. after a re-enumeration
    /// (reboot into BIOS, KVM switch). A separate variant rather than a
    /// field in [`DeviceStatus`] so `Status` keeps its encoding.
    TargetOs(TargetOs),
    /// [`feature`] bits: the newer host messages this firmware understands.
    /// Sent once the session is active (firmware 0.2.8 and later). A host
    /// that doesn't know this message drops it.
    Features(u8),
    /// Whether the receiver can wake the target from sleep: the target has
    /// told it that it may (USB remote wake-up), which a computer does
    /// shortly before it suspends the bus. While it is `true` and the
    /// target is asleep, [`HostMsg::Wake`] wakes it, and so does any key or
    /// mouse button that goes down (that press itself is not typed, as
    /// with a USB keyboard). Sent once the session is active and with every
    /// [`Status`](Self::Status) after that (firmware 0.2.9 and later). A
    /// host that doesn't know this message drops it.
    CanWake(bool),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceStatus {
    /// Target PC has configured the USB device.
    pub usb_configured: bool,
    /// Target PC has put the keyboard into boot protocol (e.g. in BIOS).
    pub boot_protocol: bool,
    /// USB bus suspended (target PC asleep).
    pub usb_suspended: bool,
}

/// Host sends a heartbeat at least this often while connected.
pub const HEARTBEAT_INTERVAL_MS: u32 = 50;
/// Device releases everything after this long without a valid frame.
pub const LINK_TIMEOUT_MS: u32 = 150;

/// The receiver samples the connection RSSI this often.
pub const LINK_QUALITY_SAMPLE_MS: u32 = 2_000;
/// ...and reports a change of at least this many dB right away.
pub const LINK_QUALITY_DELTA_DB: u8 = 2;
/// ...and repeats an unchanged value at least this often.
pub const LINK_QUALITY_REFRESH_MS: u32 = 10_000;

/// Largest serialized message (generous). Frames add [`crate::frame::SEALED_OVERHEAD`].
pub const MAX_MSG_LEN: usize = 48;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_fit() {
        let mut buf = [0u8; 64];
        let hello = HandshakeH2D::Hello { proto: 1, dev_id: u64::MAX, nonce: [0xAA; 32] };
        let n = postcard::to_slice(&hello, &mut buf).unwrap().len();
        assert!(n <= MAX_MSG_LEN, "hello {n}");
        let kb = HostMsg::Keyboard(KeyboardReport { modifiers: 0xFF, keys: [0xFF; 6] });
        let n = postcard::to_slice(&kb, &mut buf).unwrap().len();
        assert!(n <= 16, "kb {n}");
        let m = HostMsg::Mouse(MouseReport { buttons: 0xFF, dx: i16::MIN, dy: i16::MIN, wheel: -1, pan: -1 });
        let n = postcard::to_slice(&m, &mut buf).unwrap().len();
        assert!(n <= 16, "mouse {n}");
    }

    #[test]
    fn roundtrip() {
        let mut buf = [0u8; 64];
        let m = HostMsg::Sync(77);
        let s = postcard::to_slice(&m, &mut buf).unwrap();
        assert_eq!(postcard::from_bytes::<HostMsg>(s).unwrap(), m);
    }

    /// New variants are appended, so the encodings of existing ones (and
    /// therefore older peers) are unchanged.
    #[test]
    fn appended_variants_keep_old_encodings() {
        let mut buf = [0u8; 8];
        assert_eq!(postcard::to_slice(&HostMsg::Identify, &mut buf).unwrap(), &[8]);
        assert_eq!(postcard::to_slice(&HostMsg::EnterBootloader, &mut buf).unwrap(), &[9]);
        assert_eq!(postcard::to_slice(&DeviceMsg::EnteringBootloader, &mut buf).unwrap(), &[4]);
        assert_eq!(postcard::to_slice(&DeviceMsg::LinkQuality { rssi: -58 }, &mut buf).unwrap(), &[5, (-58i8) as u8]);
        assert_eq!(postcard::to_slice(&DeviceMsg::TargetOs(TargetOs::MacOs), &mut buf).unwrap(), &[6, 2]);
        assert_eq!(postcard::to_slice(&DeviceMsg::Status(DeviceStatus::default()), &mut buf).unwrap(), &[3, 0, 0, 0]);
        for os in TargetOs::ALL {
            let m = DeviceMsg::TargetOs(os);
            assert_eq!(postcard::from_bytes::<DeviceMsg>(postcard::to_slice(&m, &mut buf).unwrap()).unwrap(), m);
        }
        let m = DeviceMsg::LinkQuality { rssi: -127 };
        assert_eq!(postcard::from_bytes::<DeviceMsg>(postcard::to_slice(&m, &mut buf).unwrap()).unwrap(), m);
        assert_eq!(postcard::to_slice(&HostMsg::Controlling(true), &mut buf).unwrap(), &[10, 1]);
        assert_eq!(postcard::to_slice(&DeviceMsg::Features(feature::CONTROLLING), &mut buf).unwrap(), &[7, 1]);
        // What firmware before 0.2.8 makes of the new host message: nothing
        // it can decode, which is why it is only sent when announced.
        #[derive(Debug, Deserialize)]
        #[allow(dead_code)]
        enum OldHostMsg {
            Confirm,
            Keyboard(KeyboardReport),
            Mouse(MouseReport),
            Consumer(u16),
            System(u8),
            ReleaseAll,
            Heartbeat,
            Sync(u32),
            Identify,
            EnterBootloader,
        }
        assert!(postcard::from_bytes::<OldHostMsg>(&[10, 1]).is_err());
        // The same goes for `Wake` and firmware before 0.2.9.
        assert_eq!(postcard::to_slice(&HostMsg::Wake, &mut buf).unwrap(), &[11]);
        assert_eq!(postcard::to_slice(&DeviceMsg::CanWake(true), &mut buf).unwrap(), &[8, 1]);
        assert!(postcard::from_bytes::<OldHostMsg>(&[11]).is_err());
        assert!(matches!(postcard::from_bytes::<OldHostMsg>(&[9]), Ok(OldHostMsg::EnterBootloader)));
    }
}
