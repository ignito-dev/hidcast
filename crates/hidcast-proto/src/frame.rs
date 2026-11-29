//! Link framing. One frame per GATT write / notification.
//!
//! ```text
//! plaintext: [KIND_HANDSHAKE][postcard(HandshakeH2D | HandshakeD2H)]
//! sealed:    [KIND_SEALED][ctr: u32 LE][ChaCha20-Poly1305(postcard(HostMsg | DeviceMsg))][tag: 16]
//! ```
//!
//! The largest frame is well under 64 bytes, so the link needs an ATT MTU of
//! at least [`MIN_ATT_MTU`] (all three desktop OSes negotiate more).

use serde::{Serialize, de::DeserializeOwned};

use crate::crypto::{CryptoError, Opener, Sealer, TAG_LEN};
use crate::msg::MAX_MSG_LEN;

pub const KIND_HANDSHAKE: u8 = 0x01;
pub const KIND_SEALED: u8 = 0x02;

pub const SEALED_HEADER: usize = 5;
pub const SEALED_OVERHEAD: usize = SEALED_HEADER + TAG_LEN;
pub const MAX_FRAME_LEN: usize = 1 + MAX_MSG_LEN + SEALED_OVERHEAD;
/// ATT payload = MTU - 3.
pub const MIN_ATT_MTU: u16 = (MAX_FRAME_LEN + 3) as u16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameError {
    Crypto(CryptoError),
    Encode,
    Decode,
    UnexpectedKind(u8),
    Empty,
}

impl From<CryptoError> for FrameError {
    fn from(e: CryptoError) -> Self {
        FrameError::Crypto(e)
    }
}

pub fn kind(frame: &[u8]) -> Result<u8, FrameError> {
    frame.first().copied().ok_or(FrameError::Empty)
}

pub fn encode_handshake<'a, T: Serialize>(msg: &T, out: &'a mut [u8]) -> Result<&'a [u8], FrameError> {
    if out.is_empty() {
        return Err(FrameError::Encode);
    }
    out[0] = KIND_HANDSHAKE;
    let n = postcard::to_slice(msg, &mut out[1..]).map_err(|_| FrameError::Encode)?.len();
    Ok(&out[..1 + n])
}

pub fn decode_handshake<T: DeserializeOwned>(frame: &[u8]) -> Result<T, FrameError> {
    match kind(frame)? {
        KIND_HANDSHAKE => postcard::from_bytes(&frame[1..]).map_err(|_| FrameError::Decode),
        k => Err(FrameError::UnexpectedKind(k)),
    }
}

pub fn encode_sealed<'a, T: Serialize>(
    msg: &T,
    sealer: &mut Sealer,
    out: &'a mut [u8],
) -> Result<&'a [u8], FrameError> {
    let mut plain = [0u8; MAX_MSG_LEN];
    let p = postcard::to_slice(msg, &mut plain).map_err(|_| FrameError::Encode)?;
    Ok(sealer.seal(p, out)?)
}

/// Opens in place (the frame buffer is overwritten with plaintext).
pub fn decode_sealed<T: DeserializeOwned>(frame: &mut [u8], opener: &mut Opener) -> Result<T, FrameError> {
    match kind(frame)? {
        KIND_SEALED => {
            let p = opener.open(frame)?;
            postcard::from_bytes(p).map_err(|_| FrameError::Decode)
        }
        k => Err(FrameError::UnexpectedKind(k)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{Session, derive_session};
    use crate::hid::KeyboardReport;
    use crate::msg::*;

    #[test]
    fn full_handshake_and_message() {
        let psk = [9u8; 32];
        let dev_id = 0x1234;
        let mut buf = [0u8; MAX_FRAME_LEN];

        let hello = HandshakeH2D::Hello { proto: 1, dev_id, nonce: [3; 32] };
        let f = encode_handshake(&hello, &mut buf).unwrap().to_vec();
        let HandshakeH2D::Hello { nonce: nh, .. } = decode_handshake(&f).unwrap();

        let ch = HandshakeD2H::Challenge { proto: 1, nonce: [4; 32] };
        let f = encode_handshake(&ch, &mut buf).unwrap().to_vec();
        let HandshakeD2H::Challenge { nonce: nd, .. } = decode_handshake(&f).unwrap() else { panic!() };

        let k = derive_session(&psk, dev_id, &nh, &nd);
        let mut host = Session::host(&k);
        let mut dev = Session::device(&k);

        let msg = HostMsg::Keyboard(KeyboardReport { modifiers: 2, keys: [4, 5, 0, 0, 0, 0] });
        let mut f = encode_sealed(&msg, &mut host.tx, &mut buf).unwrap().to_vec();
        assert!(f.len() <= MAX_FRAME_LEN);
        assert_eq!(decode_sealed::<HostMsg>(&mut f, &mut dev.rx).unwrap(), msg);

        let mut f = encode_sealed(&DeviceMsg::Leds(2), &mut dev.tx, &mut buf).unwrap().to_vec();
        assert_eq!(decode_sealed::<DeviceMsg>(&mut f, &mut host.rx).unwrap(), DeviceMsg::Leds(2));
    }
}
