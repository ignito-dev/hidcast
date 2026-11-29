//! Handshake + session state machines for both ends of the link.
//!
//! Transport-agnostic: feed received frames in, get frames to send out. The
//! firmware uses [`DeviceEndpoint`]; the host app (and tests / mocks) use
//! [`HostEndpoint`].
//!
//! ```text
//! host                                  device
//! start()  ── Hello{dev_id, Nh} ───────▶ on_frame → derives keys
//!          ◀────── Challenge{Nd} ─────── (reply)
//! on_frame → derives keys
//!          ── sealed Confirm ──────────▶ on_frame → Active
//!          ◀───── sealed Confirm ─────── (reply)
//! on_frame → Active
//!          ══ sealed HostMsg … ════════▶ on_frame → Some(HostMsg)
//!          ◀═ sealed DeviceMsg … ═══════ seal()
//! ```
//! A `Hello` in any device state restarts the handshake (host reconnects).

use crate::crypto::{Psk, Session, derive_session};
use crate::frame::{
    FrameError, KIND_HANDSHAKE, KIND_SEALED, decode_handshake, decode_sealed, encode_handshake, encode_sealed, kind,
};
use crate::keypage::KeyPage;
use crate::msg::{DeviceMsg, HandshakeD2H, HandshakeH2D, HostMsg, NONCE_LEN, RejectReason};
use crate::PROTO_VERSION;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionError {
    Frame(FrameError),
    /// The peer refused the handshake.
    Rejected(RejectReason),
    /// A message arrived that is not valid in the current state.
    UnexpectedMessage,
    /// Tried to send before the session is active.
    NotActive,
}

impl From<FrameError> for SessionError {
    fn from(e: FrameError) -> Self {
        SessionError::Frame(e)
    }
}

/// What processing one incoming frame produced.
#[derive(Debug, PartialEq, Eq)]
pub struct Processed<M> {
    /// Bytes of a reply frame written to the caller's `out` buffer (0 = none).
    pub reply_len: usize,
    /// A decoded application message, if the frame carried one.
    pub msg: Option<M>,
    /// The session just became active with this frame.
    pub became_active: bool,
}

impl<M> Processed<M> {
    fn reply(n: usize) -> Self {
        Self { reply_len: n, msg: None, became_active: false }
    }
}

enum State {
    Idle,
    AwaitConfirm(Session),
    Active(Session),
}

impl State {
    fn session(&mut self) -> Option<&mut Session> {
        match self {
            State::Idle => None,
            State::AwaitConfirm(s) | State::Active(s) => Some(s),
        }
    }
}

// ---------------------------------------------------------------- device ---

pub struct DeviceEndpoint {
    key: Option<KeyPage>,
    state: State,
}

impl DeviceEndpoint {
    /// `key = None` for an unprovisioned receiver (every Hello is rejected).
    pub fn new(key: Option<KeyPage>) -> Self {
        Self { key, state: State::Idle }
    }

    /// Call on disconnect.
    pub fn reset(&mut self) {
        self.state = State::Idle;
    }

    pub fn is_active(&self) -> bool {
        matches!(self.state, State::Active(_))
    }

    /// Process one received frame (decrypted in place). `fresh_nonce` must be
    /// new random bytes on every call; it's only consumed when the frame is a
    /// Hello. Any reply is written to `out`.
    pub fn on_frame(
        &mut self,
        frame: &mut [u8],
        fresh_nonce: &[u8; NONCE_LEN],
        out: &mut [u8],
    ) -> Result<Processed<HostMsg>, SessionError> {
        match kind(frame)? {
            KIND_HANDSHAKE => {
                let HandshakeH2D::Hello { proto, dev_id, nonce } = decode_handshake(frame)?;
                self.state = State::Idle;
                let reject = |r: RejectReason, out: &mut [u8]| -> Result<Processed<HostMsg>, SessionError> {
                    let n = encode_handshake(&HandshakeD2H::Reject(r), out)?.len();
                    Ok(Processed::reply(n))
                };
                if proto != PROTO_VERSION {
                    return reject(RejectReason::Version(PROTO_VERSION), out);
                }
                let Some(key) = &self.key else {
                    return reject(RejectReason::NotProvisioned, out);
                };
                if key.dev_id != dev_id {
                    return reject(RejectReason::UnknownDevice, out);
                }
                let keys = derive_session(&key.psk, dev_id, &nonce, fresh_nonce);
                self.state = State::AwaitConfirm(Session::device(&keys));
                let n = encode_handshake(&HandshakeD2H::Challenge { proto: PROTO_VERSION, nonce: *fresh_nonce }, out)?
                    .len();
                Ok(Processed::reply(n))
            }
            KIND_SEALED => {
                let Some(session) = self.state.session() else {
                    return Err(SessionError::UnexpectedMessage);
                };
                let msg: HostMsg = decode_sealed(frame, &mut session.rx)?;
                match (&self.state, msg) {
                    (State::AwaitConfirm(_), HostMsg::Confirm) => {
                        let State::AwaitConfirm(mut s) = core::mem::replace(&mut self.state, State::Idle) else {
                            unreachable!()
                        };
                        let n = encode_sealed(&DeviceMsg::Confirm, &mut s.tx, out)?.len();
                        self.state = State::Active(s);
                        Ok(Processed { reply_len: n, msg: None, became_active: true })
                    }
                    (State::Active(_), HostMsg::Confirm) | (State::AwaitConfirm(_), _) => {
                        Err(SessionError::UnexpectedMessage)
                    }
                    (State::Active(_), m) => Ok(Processed { reply_len: 0, msg: Some(m), became_active: false }),
                    (State::Idle, _) => unreachable!(),
                }
            }
            k => Err(FrameError::UnexpectedKind(k).into()),
        }
    }

    pub fn seal<'a>(&mut self, msg: &DeviceMsg, out: &'a mut [u8]) -> Result<&'a [u8], SessionError> {
        match &mut self.state {
            State::Active(s) => Ok(encode_sealed(msg, &mut s.tx, out)?),
            _ => Err(SessionError::NotActive),
        }
    }
}

// ------------------------------------------------------------------ host ---

pub struct HostEndpoint {
    dev_id: u64,
    psk: Psk,
    host_nonce: [u8; NONCE_LEN],
    /// Exactly one Challenge (or Reject) is accepted per `start()`. Accepting
    /// a second one would re-derive the same keys (same Nh, replayed Nd) and
    /// restart the counter at 0, i.e. nonce reuse.
    awaiting_challenge: bool,
    state: State,
}

impl HostEndpoint {
    pub fn new(dev_id: u64, psk: Psk) -> Self {
        Self { dev_id, psk, host_nonce: [0; NONCE_LEN], awaiting_challenge: false, state: State::Idle }
    }

    pub fn is_active(&self) -> bool {
        matches!(self.state, State::Active(_))
    }

    /// Begin (or restart) a handshake. `nonce` must be fresh random bytes.
    pub fn start<'a>(&mut self, nonce: &[u8; NONCE_LEN], out: &'a mut [u8]) -> Result<&'a [u8], SessionError> {
        self.state = State::Idle;
        self.host_nonce = *nonce;
        self.awaiting_challenge = true;
        let hello = HandshakeH2D::Hello { proto: PROTO_VERSION, dev_id: self.dev_id, nonce: *nonce };
        Ok(encode_handshake(&hello, out)?)
    }

    pub fn on_frame(&mut self, frame: &mut [u8], out: &mut [u8]) -> Result<Processed<DeviceMsg>, SessionError> {
        match kind(frame)? {
            // Plaintext handshake frames are unauthenticated: only accept one
            // in reply to our own Hello, never mid-session (a forged Reject
            // must not tear down an active session either).
            KIND_HANDSHAKE if !self.awaiting_challenge => Err(SessionError::UnexpectedMessage),
            KIND_HANDSHAKE => match decode_handshake::<HandshakeD2H>(frame)? {
                HandshakeD2H::Reject(r) => {
                    self.awaiting_challenge = false;
                    self.state = State::Idle;
                    Err(SessionError::Rejected(r))
                }
                HandshakeD2H::Challenge { proto, nonce } => {
                    self.awaiting_challenge = false;
                    if proto != PROTO_VERSION {
                        return Err(SessionError::Rejected(RejectReason::Version(proto)));
                    }
                    let keys = derive_session(&self.psk, self.dev_id, &self.host_nonce, &nonce);
                    let mut s = Session::host(&keys);
                    let n = encode_sealed(&HostMsg::Confirm, &mut s.tx, out)?.len();
                    self.state = State::AwaitConfirm(s);
                    Ok(Processed::reply(n))
                }
            },
            KIND_SEALED => {
                let Some(session) = self.state.session() else {
                    return Err(SessionError::UnexpectedMessage);
                };
                let msg: DeviceMsg = decode_sealed(frame, &mut session.rx)?;
                match (&self.state, msg) {
                    (State::AwaitConfirm(_), DeviceMsg::Confirm) => {
                        let State::AwaitConfirm(s) = core::mem::replace(&mut self.state, State::Idle) else {
                            unreachable!()
                        };
                        self.state = State::Active(s);
                        Ok(Processed { reply_len: 0, msg: None, became_active: true })
                    }
                    (State::Active(_), DeviceMsg::Confirm) | (State::AwaitConfirm(_), _) => {
                        Err(SessionError::UnexpectedMessage)
                    }
                    (State::Active(_), m) => Ok(Processed { reply_len: 0, msg: Some(m), became_active: false }),
                    (State::Idle, _) => unreachable!(),
                }
            }
            k => Err(FrameError::UnexpectedKind(k).into()),
        }
    }

    pub fn seal<'a>(&mut self, msg: &HostMsg, out: &'a mut [u8]) -> Result<&'a [u8], SessionError> {
        match &mut self.state {
            State::Active(s) => Ok(encode_sealed(msg, &mut s.tx, out)?),
            _ => Err(SessionError::NotActive),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::MAX_FRAME_LEN;
    use crate::hid::KeyboardReport;
    use std::vec::Vec;

    const PSK: Psk = [0x42; 32];
    const ID: u64 = 0xABCD;

    fn handshake(host: &mut HostEndpoint, dev: &mut DeviceEndpoint) {
        let mut a = [0u8; MAX_FRAME_LEN];
        let mut b = [0u8; MAX_FRAME_LEN];
        let mut hello = host.start(&[1; 32], &mut a).unwrap().to_vec();
        let p = dev.on_frame(&mut hello, &[2; 32], &mut b).unwrap();
        let mut challenge = b[..p.reply_len].to_vec();
        let p = host.on_frame(&mut challenge, &mut a).unwrap();
        let mut confirm = a[..p.reply_len].to_vec();
        let p = dev.on_frame(&mut confirm, &[3; 32], &mut b).unwrap();
        assert!(p.became_active && dev.is_active());
        let mut dconfirm = b[..p.reply_len].to_vec();
        let p = host.on_frame(&mut dconfirm, &mut a).unwrap();
        assert!(p.became_active && host.is_active());
    }

    #[test]
    fn end_to_end() {
        let mut host = HostEndpoint::new(ID, PSK);
        let mut dev = DeviceEndpoint::new(Some(KeyPage { dev_id: ID, psk: PSK }));
        handshake(&mut host, &mut dev);

        let mut a = [0u8; MAX_FRAME_LEN];
        let mut b = [0u8; MAX_FRAME_LEN];
        let msg = HostMsg::Keyboard(KeyboardReport { modifiers: 1, keys: [4, 0, 0, 0, 0, 0] });
        let mut f = host.seal(&msg, &mut a).unwrap().to_vec();
        let p = dev.on_frame(&mut f, &[0; 32], &mut b).unwrap();
        assert_eq!(p.msg, Some(msg));

        let mut f = dev.seal(&DeviceMsg::Leds(2), &mut b).unwrap().to_vec();
        assert_eq!(host.on_frame(&mut f, &mut a).unwrap().msg, Some(DeviceMsg::Leds(2)));

        // Reconnect: a new Hello restarts cleanly.
        dev.reset();
        handshake(&mut host, &mut dev);
    }

    fn hello_reply(dev: &mut DeviceEndpoint, id: u64) -> Result<(), SessionError> {
        let mut host = HostEndpoint::new(id, PSK);
        let mut a = [0u8; MAX_FRAME_LEN];
        let mut b = [0u8; MAX_FRAME_LEN];
        let mut hello = host.start(&[1; 32], &mut a).unwrap().to_vec();
        let p = dev.on_frame(&mut hello, &[2; 32], &mut b).unwrap();
        let mut r = b[..p.reply_len].to_vec();
        host.on_frame(&mut r, &mut a).map(|_| ())
    }

    #[test]
    fn rejections() {
        let mut unprov = DeviceEndpoint::new(None);
        assert_eq!(hello_reply(&mut unprov, ID), Err(SessionError::Rejected(RejectReason::NotProvisioned)));
        let mut dev = DeviceEndpoint::new(Some(KeyPage { dev_id: ID, psk: PSK }));
        assert_eq!(hello_reply(&mut dev, ID + 1), Err(SessionError::Rejected(RejectReason::UnknownDevice)));
    }

    #[test]
    fn wrong_psk_never_activates() {
        let mut host = HostEndpoint::new(ID, [0x99; 32]);
        let mut dev = DeviceEndpoint::new(Some(KeyPage { dev_id: ID, psk: PSK }));
        let mut a = [0u8; MAX_FRAME_LEN];
        let mut b = [0u8; MAX_FRAME_LEN];
        let mut hello = host.start(&[1; 32], &mut a).unwrap().to_vec();
        let p = dev.on_frame(&mut hello, &[2; 32], &mut b).unwrap();
        let mut ch = b[..p.reply_len].to_vec();
        let p = host.on_frame(&mut ch, &mut a).unwrap();
        let mut confirm = a[..p.reply_len].to_vec();
        assert!(matches!(dev.on_frame(&mut confirm, &[3; 32], &mut b), Err(SessionError::Frame(_))));
        assert!(!dev.is_active());
    }

    #[test]
    fn replayed_challenge_cannot_reset_counters() {
        let mut host = HostEndpoint::new(ID, PSK);
        let mut dev = DeviceEndpoint::new(Some(KeyPage { dev_id: ID, psk: PSK }));
        let mut a = [0u8; MAX_FRAME_LEN];
        let mut b = [0u8; MAX_FRAME_LEN];
        let mut hello = host.start(&[1; 32], &mut a).unwrap().to_vec();
        let p = dev.on_frame(&mut hello, &[2; 32], &mut b).unwrap();
        let challenge = b[..p.reply_len].to_vec();
        let p = host.on_frame(&mut challenge.clone(), &mut a).unwrap();
        let mut confirm = a[..p.reply_len].to_vec();
        let p = dev.on_frame(&mut confirm, &[3; 32], &mut b).unwrap();
        let dconfirm = b[..p.reply_len].to_vec();
        host.on_frame(&mut dconfirm.clone(), &mut a).unwrap();
        assert!(host.is_active());
        let f1 = host.seal(&HostMsg::Heartbeat, &mut a).unwrap().to_vec();

        // Attacker replays the Challenge (and Confirm) mid-session.
        assert_eq!(host.on_frame(&mut challenge.clone(), &mut a), Err(SessionError::UnexpectedMessage));
        assert!(host.is_active());
        let f2 = host.seal(&HostMsg::Heartbeat, &mut a).unwrap().to_vec();
        assert_ne!(f1[1..5], f2[1..5], "counter must keep increasing");

        // A forged Reject mid-session is ignored too.
        let mut rej = [0u8; MAX_FRAME_LEN];
        let mut r = crate::frame::encode_handshake(&HandshakeD2H::Reject(RejectReason::UnknownDevice), &mut rej)
            .unwrap()
            .to_vec();
        assert_eq!(host.on_frame(&mut r, &mut a), Err(SessionError::UnexpectedMessage));
        assert!(host.is_active());
    }

    #[test]
    fn no_messages_before_confirm() {
        let mut host = HostEndpoint::new(ID, PSK);
        let mut dev = DeviceEndpoint::new(Some(KeyPage { dev_id: ID, psk: PSK }));
        let mut a = [0u8; MAX_FRAME_LEN];
        assert_eq!(host.seal(&HostMsg::Heartbeat, &mut a).unwrap_err(), SessionError::NotActive);
        let mut b = [0u8; MAX_FRAME_LEN];
        // A replayed sealed frame from an old session is rejected when idle.
        handshake(&mut host, &mut dev);
        let old: Vec<u8> = host.seal(&HostMsg::Heartbeat, &mut a).unwrap().to_vec();
        dev.reset();
        let mut f = old.clone();
        assert_eq!(dev.on_frame(&mut f, &[0; 32], &mut b).unwrap_err(), SessionError::UnexpectedMessage);
    }
}
