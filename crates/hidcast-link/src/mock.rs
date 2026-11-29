//! In-memory receiver for tests: runs a real
//! [`DeviceEndpoint`](hidcast_proto::session::DeviceEndpoint) behind the
//! [`Transport`] trait, records every decrypted [`HostMsg`], and can inject
//! faults (write latency, dropped links, refused connects, rejected hellos).

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use hidcast_proto::crypto::Psk;
use hidcast_proto::frame::{KIND_HANDSHAKE, MAX_FRAME_LEN, encode_handshake};
use hidcast_proto::keypage::KeyPage;
use hidcast_proto::msg::{DeviceMsg, HandshakeD2H, HostMsg, RejectReason, TargetOs};
use hidcast_proto::session::DeviceEndpoint;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::transport::{Connection, Connector, Transport};
use crate::{LinkError, Result};

struct State {
    device: DeviceEndpoint,
    log: Vec<(Instant, HostMsg)>,
    conn: Option<(u64, mpsc::UnboundedSender<Vec<u8>>)>,
    next_gen: u64,
    nonce_ctr: u8,
    write_latency: Duration,
    auto_sync_ack: bool,
    reject_hellos: u32,
    reject_reason: RejectReason,
    fail_connects: u32,
    connects: u32,
    hellos: u32,
    bad_frames: u32,
    sessions: u32,
    bootloader_requests: u32,
    session_failures: u32,
    target_os: Option<TargetOs>,
}

/// A fake receiver. Clones share state.
#[derive(Clone)]
pub struct MockReceiver(Arc<Mutex<State>>);

impl MockReceiver {
    pub fn new(dev_id: u64, psk: Psk) -> Self {
        Self::with_key(Some(KeyPage { dev_id, psk }))
    }

    pub fn unprovisioned() -> Self {
        Self::with_key(None)
    }

    fn with_key(key: Option<KeyPage>) -> Self {
        Self(Arc::new(Mutex::new(State {
            device: DeviceEndpoint::new(key),
            log: Vec::new(),
            conn: None,
            next_gen: 1,
            nonce_ctr: 0,
            write_latency: Duration::ZERO,
            auto_sync_ack: true,
            reject_hellos: 0,
            reject_reason: RejectReason::RateLimited,
            fail_connects: 0,
            connects: 0,
            hellos: 0,
            bad_frames: 0,
            sessions: 0,
            bootloader_requests: 0,
            session_failures: 0,
            target_os: None,
        })))
    }

    fn st(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn connector(&self) -> MockConnector {
        MockConnector(self.clone())
    }

    /// Each write takes this long to "complete" (models the BLE connection
    /// interval / controller buffer).
    pub fn set_write_latency(&self, d: Duration) {
        self.st().write_latency = d;
    }

    /// Answer `Sync(n)` with `SyncAck(n)` (default true).
    pub fn set_auto_sync_ack(&self, on: bool) {
        self.st().auto_sync_ack = on;
    }

    /// Answer the next `n` Hellos with `Reject(reason)`.
    pub fn reject_next_hellos(&self, n: u32, reason: RejectReason) {
        let mut s = self.st();
        s.reject_hellos = n;
        s.reject_reason = reason;
    }

    /// Fail the next `n` connect attempts.
    pub fn fail_next_connects(&self, n: u32) {
        self.st().fail_connects = n;
    }

    /// Simulate the radio link dropping.
    pub fn drop_link(&self) {
        let mut s = self.st();
        s.conn = None;
        s.device.reset();
    }

    /// Behave like firmware with OS detection: report `os` right after each
    /// session becomes active, and now if one is (`None`: like older
    /// firmware, never report). Sends only on a change, like the receiver.
    pub fn set_target_os(&self, os: Option<TargetOs>) {
        let changed = {
            let mut s = self.st();
            let changed = s.target_os != os;
            s.target_os = os;
            changed
        };
        if let (true, Some(os)) = (changed, os) {
            self.notify(&DeviceMsg::TargetOs(os));
        }
    }

    /// Push a raw frame to the host as if the receiver (or an impostor in
    /// the connection) sent it, e.g. a forged plaintext Reject.
    pub fn inject_raw(&self, frame: &[u8]) -> bool {
        self.st().conn.as_ref().is_some_and(|(_, tx)| tx.send(frame.to_vec()).is_ok())
    }

    /// Send a device-originated message (Leds, Status) to the host.
    pub fn notify(&self, msg: &DeviceMsg) -> bool {
        let mut s = self.st();
        let mut out = [0u8; MAX_FRAME_LEN];
        let Ok(f) = s.device.seal(msg, &mut out) else { return false };
        let f = f.to_vec();
        s.conn.as_ref().is_some_and(|(_, tx)| tx.send(f).is_ok())
    }

    /// Every decrypted message so far, with receive time.
    pub fn received_timed(&self) -> Vec<(Instant, HostMsg)> {
        self.st().log.clone()
    }

    pub fn received(&self) -> Vec<HostMsg> {
        self.st().log.iter().map(|(_, m)| m.clone()).collect()
    }

    pub fn clear_log(&self) {
        self.st().log.clear();
    }

    pub fn is_active(&self) -> bool {
        self.st().device.is_active()
    }
    pub fn is_connected(&self) -> bool {
        self.st().conn.is_some()
    }
    pub fn connects(&self) -> u32 {
        self.st().connects
    }
    pub fn hellos(&self) -> u32 {
        self.st().hellos
    }
    /// Frames the device could not process (bad MAC, wrong key, …).
    pub fn bad_frames(&self) -> u32 {
        self.st().bad_frames
    }
    /// Handshakes that completed.
    pub fn sessions(&self) -> u32 {
        self.st().sessions
    }
    /// `EnterBootloader` messages received (each is acknowledged with
    /// `EnteringBootloader`, then the link drops, like the real receiver).
    pub fn bootloader_requests(&self) -> u32 {
        self.st().bootloader_requests
    }
    /// Times the link told the connector a session failed before becoming
    /// active ([`Connector::session_failed`]).
    pub fn session_failures(&self) -> u32 {
        self.st().session_failures
    }
}

pub struct MockConnector(MockReceiver);

#[async_trait]
impl Connector for MockConnector {
    async fn connect(&mut self) -> Result<Connection> {
        let (tx, rx) = mpsc::unbounded_channel();
        let gen_ = {
            let mut s = self.0.st();
            s.connects += 1;
            if s.fail_connects > 0 {
                s.fail_connects -= 1;
                return Err(LinkError::NotFound);
            }
            let g = s.next_gen;
            s.next_gen += 1;
            s.conn = Some((g, tx));
            s.device.reset();
            g
        };
        let mut rx = rx;
        let notifications = Box::pin(futures::stream::poll_fn(move |cx| rx.poll_recv(cx)));
        Ok(Connection { transport: Arc::new(MockTransport { rx: self.0.clone(), gen_ }), notifications })
    }

    fn session_failed(&mut self) {
        self.0.st().session_failures += 1;
    }
}

struct MockTransport {
    rx: MockReceiver,
    gen_: u64,
}

impl MockTransport {
    fn live(s: &State, g: u64) -> bool {
        matches!(s.conn, Some((cur, _)) if cur == g)
    }
}

#[async_trait]
impl Transport for MockTransport {
    async fn send(&self, frame: &[u8]) -> Result<()> {
        let latency = self.rx.st().write_latency;
        if !latency.is_zero() {
            tokio::time::sleep(latency).await;
        }
        let mut s = self.rx.st();
        if !Self::live(&s, self.gen_) {
            return Err(LinkError::Closed);
        }
        let mut f = frame.to_vec();
        let mut out = [0u8; MAX_FRAME_LEN];
        let mut replies: Vec<Vec<u8>> = Vec::new();
        if f.first() == Some(&KIND_HANDSHAKE) {
            s.hellos += 1;
            if s.reject_hellos > 0 {
                s.reject_hellos -= 1;
                s.device.reset();
                let r = HandshakeD2H::Reject(s.reject_reason);
                replies.push(encode_handshake(&r, &mut out).expect("fits").to_vec());
                f.clear();
            }
        }
        if !f.is_empty() {
            s.nonce_ctr = s.nonce_ctr.wrapping_add(1);
            let nonce = [s.nonce_ctr; 32];
            match s.device.on_frame(&mut f, &nonce, &mut out) {
                Ok(p) => {
                    if p.reply_len > 0 {
                        replies.push(out[..p.reply_len].to_vec());
                    }
                    if p.became_active {
                        s.sessions += 1;
                        if let Some(os) = s.target_os {
                            replies.push(s.device.seal(&DeviceMsg::TargetOs(os), &mut out).expect("active").to_vec());
                        }
                    }
                    let mut reset = false;
                    if let Some(m) = p.msg {
                        if let (HostMsg::Sync(n), true) = (&m, s.auto_sync_ack) {
                            let ack = s.device.seal(&DeviceMsg::SyncAck(*n), &mut out).expect("active").to_vec();
                            replies.push(ack);
                        }
                        if m == HostMsg::EnterBootloader {
                            s.bootloader_requests += 1;
                            let ack = s.device.seal(&DeviceMsg::EnteringBootloader, &mut out).expect("active").to_vec();
                            replies.push(ack);
                            reset = true;
                        }
                        s.log.push((Instant::now(), m));
                    }
                    if reset {
                        // Deliver the ack, then "reset": the link drops.
                        if let Some((_, tx)) = s.conn.take() {
                            for r in replies.drain(..) {
                                let _ = tx.send(r);
                            }
                        }
                        s.device.reset();
                    }
                }
                Err(_) => s.bad_frames += 1,
            }
        }
        if let Some((_, tx)) = &s.conn {
            for r in replies {
                let _ = tx.send(r);
            }
        }
        Ok(())
    }

    async fn disconnect(&self) {
        let mut s = self.rx.st();
        if Self::live(&s, self.gen_) {
            s.conn = None;
            s.device.reset();
        }
    }
}
