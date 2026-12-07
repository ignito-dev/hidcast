//! Nordic Secure DFU over serial (CDC ACM), for the PCA10059's stock Open USB
//! bootloader. A port of the essentials of `nrfdfu-rs`
//! (knurling-rs, MIT/Apache-2.0).
//!
//! Tested on a Holyiot-24031 (a PCA10059 clone) from macOS, and against the
//! in-crate mock bootloader.

pub mod init_packet;
pub mod slip;

use std::io::{ErrorKind, Read, Write};
use std::time::Duration;

use crate::error::{Error, Result};
use crate::flash::Activation;

const PROTOCOL_VERSION: u8 = 1;

/// How many read timeouts (a second each) the answer to the last step may
/// take.
const FINAL_EXECUTE_READS: u32 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum OpCode {
    ProtocolVersion = 0x00,
    Create = 0x01,
    SetPrn = 0x02,
    Crc = 0x03,
    Execute = 0x04,
    Select = 0x06,
    MtuGet = 0x07,
    Write = 0x08,
    Ping = 0x09,
    HwVersion = 0x0A,
    FwVersion = 0x0B,
    Abort = 0x0C,
    Response = 0x60,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ObjectType {
    Command = 0x01,
    Data = 0x02,
}

/// The extended error code (0x0B): one more byte says what went wrong.
const RES_EXT_ERROR: u8 = 0x0B;

pub(crate) fn result_text(code: u8, ext: Option<u8>) -> String {
    let base = match code {
        0x00 => "invalid opcode",
        0x02 => "opcode not supported",
        0x03 => "invalid parameter",
        0x04 => "insufficient resources",
        0x05 => "invalid object",
        0x07 => "unsupported object type",
        0x08 => "operation not permitted",
        0x0A => "operation failed",
        0x0B => "extended error",
        _ => "unknown result code",
    };
    let ext_s = ext.map(|e| match e {
        0x02 => "wrong command format",
        0x03 => "unknown command",
        0x04 => "init command invalid",
        0x05 => "firmware version failure",
        0x06 => "hardware version failure",
        0x07 => "SoftDevice version failure (sd_req)",
        0x08 => "signature missing",
        0x09 => "wrong hash type",
        0x0A => "hash failed",
        0x0B => "wrong signature type",
        0x0C => "verification failed",
        0x0D => "insufficient space",
        _ => "unknown extended error",
    });
    match ext_s {
        Some(e) => format!("{base} 0x{code:02x}: {e} (0x{:02x})", ext.unwrap_or(0)),
        None => format!("{base} (0x{code:02x})"),
    }
}

/// Progress of a DFU transfer.
#[derive(Clone, Copy, Debug)]
pub enum DfuProgress {
    InitPacket,
    Data { done: usize, total: usize },
    /// The bootloader accepted the whole image and is activating it. Not
    /// sent when its answer to the last step was lost
    /// ([`Activation::Unconfirmed`]).
    Done,
}

/// The reply never came, in a way that fits the bootloader having reset:
/// nothing arrived in time, or the port went away. A reply that did arrive
/// (an error code, garbage, the wrong opcode) is never this.
fn reply_lost(e: &Error) -> bool {
    matches!(e, Error::Timeout { .. } | Error::DfuLink(_))
}

/// A DFU session over any byte stream (a serial port in practice).
pub struct DfuConnection<T: Read + Write> {
    io: T,
    dec: slip::Decoder,
    rx: Vec<u8>,
    rx_pos: usize,
    mtu: u16,
}

impl DfuConnection<Box<dyn serialport::SerialPort>> {
    /// Open a serial port (115200 8N1; the CDC ACM ignores the baud rate).
    pub fn open_serial(port_name: &str) -> Result<Self> {
        let mut port = serialport::new(port_name, 115_200).timeout(Duration::from_millis(1000)).open()?;
        // Required on Windows, otherwise reads time out.
        port.write_data_terminal_ready(true)?;
        Self::new(port)
    }
}

impl<T: Read + Write> DfuConnection<T> {
    pub fn new(io: T) -> Result<Self> {
        let mut c = Self { io, dec: slip::Decoder::new(), rx: Vec::new(), rx_pos: 0, mtu: 0 };
        let v = c.request(OpCode::ProtocolVersion, &[])?;
        if v.first() != Some(&PROTOCOL_VERSION) {
            return Err(Error::Dfu(format!("unsupported DFU protocol version {v:?}, expected {PROTOCOL_VERSION}")));
        }
        let mtu = c.request(OpCode::MtuGet, &[])?;
        c.mtu = le_u16(&mtu, 0)?;
        if c.mtu < 8 {
            return Err(Error::Dfu(format!("bootloader reported tiny MTU {}", c.mtu)));
        }
        // Disable packet receipt notifications; USB is reliable.
        c.request(OpCode::SetPrn, &0u16.to_le_bytes())?;
        Ok(c)
    }

    fn send(&mut self, op: OpCode, payload: &[u8]) -> Result<()> {
        let mut raw = Vec::with_capacity(payload.len() + 1);
        raw.push(op as u8);
        raw.extend_from_slice(payload);
        let mut frame = Vec::with_capacity(raw.len() * 2 + 1);
        slip::encode(&raw, &mut frame);
        self.io.write_all(&frame).map_err(|e| Error::DfuLink(format!("serial write: {e}")))?;
        self.io.flush().map_err(|e| Error::DfuLink(format!("serial flush: {e}")))
    }

    fn read_frame(&mut self) -> Result<Vec<u8>> {
        let mut tmp = [0u8; 256];
        loop {
            while self.rx_pos < self.rx.len() {
                let b = self.rx[self.rx_pos];
                self.rx_pos += 1;
                match self.dec.push(b) {
                    Ok(Some(f)) => return Ok(f),
                    Ok(None) => {}
                    Err(e) => return Err(Error::Dfu(format!("SLIP framing error: {e:?}"))),
                }
            }
            self.rx.clear();
            self.rx_pos = 0;
            match self.io.read(&mut tmp) {
                Ok(0) => return Err(Error::DfuLink("serial port closed".into())),
                Ok(n) => self.rx.extend_from_slice(&tmp[..n]),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::TimedOut => {
                    return Err(Error::Timeout { what: "DFU bootloader response", secs: 1 });
                }
                Err(e) => return Err(Error::DfuLink(format!("serial read: {e}"))),
            }
        }
    }

    /// Send a request and return the response payload.
    fn request(&mut self, op: OpCode, payload: &[u8]) -> Result<Vec<u8>> {
        self.request_within(op, payload, 1)
    }

    /// [`Self::request`], waiting up to `reads` read timeouts (a second each
    /// on a serial port) for the response.
    fn request_within(&mut self, op: OpCode, payload: &[u8], reads: u32) -> Result<Vec<u8>> {
        self.send(op, payload)?;
        let mut left = reads;
        let r = loop {
            left -= 1;
            match self.read_frame() {
                Err(Error::Timeout { .. }) if left > 0 => {}
                r => break r?,
            }
        };
        if r.len() < 3 || r[0] != OpCode::Response as u8 {
            return Err(Error::Dfu(format!("malformed response {r:02x?}")));
        }
        if r[1] != op as u8 {
            return Err(Error::Dfu(format!("response for opcode 0x{:02x}, expected {op:?}", r[1])));
        }
        if r[2] != 0x01 {
            let ext = if r[2] == RES_EXT_ERROR { r.get(3).copied() } else { None };
            return Err(Error::DfuRejected { op, code: r[2], ext });
        }
        Ok(r[3..].to_vec())
    }

    fn select(&mut self, t: ObjectType) -> Result<(u32, u32, u32)> {
        let r = self.request(OpCode::Select, &[t as u8])?;
        Ok((le_u32(&r, 0)?, le_u32(&r, 4)?, le_u32(&r, 8)?))
    }

    fn create(&mut self, t: ObjectType, size: u32) -> Result<()> {
        let mut p = vec![t as u8];
        p.extend_from_slice(&size.to_le_bytes());
        self.request(OpCode::Create, &p).map(drop)
    }

    fn stream(&mut self, data: &[u8]) -> Result<()> {
        // Opcode byte + worst-case SLIP doubling + END must fit the MTU.
        let chunk = usize::from((self.mtu - 1) / 2 - 1).max(1);
        for c in data.chunks(chunk) {
            self.send(OpCode::Write, c)?;
        }
        Ok(())
    }

    fn check_crc(&mut self, expect_offset: usize, expect_crc: u32) -> Result<()> {
        let r = self.request(OpCode::Crc, &[])?;
        let (off, crc) = (le_u32(&r, 0)?, le_u32(&r, 4)?);
        if off as usize != expect_offset || crc != expect_crc {
            return Err(Error::Dfu(format!(
                "CRC mismatch: device offset {off} crc {crc:08x}, expected offset {expect_offset} crc {expect_crc:08x}"
            )));
        }
        Ok(())
    }

    /// Transfer the init packet and the image, then let the bootloader
    /// activate it (it resets into the application).
    ///
    /// The bootloader may reset before its answer to the last step is out,
    /// so a lost answer there is not an error: the result then says the
    /// activation is [`Activation::Unconfirmed`], and the caller finds out
    /// by waiting for the application to start. An answer that does arrive
    /// and is not a success fails the flash like at any other step.
    pub fn flash(&mut self, image: &[u8], progress: &mut dyn FnMut(DfuProgress)) -> Result<Activation> {
        if image.is_empty() || !image.len().is_multiple_of(4) {
            return Err(Error::Dfu("image must be non-empty and a multiple of 4 bytes".into()));
        }
        progress(DfuProgress::InitPacket);
        let init = init_packet::InitCommand::for_application(image).encode();
        let (max, _, _) = self.select(ObjectType::Command)?;
        if (max as usize) < init.len() {
            return Err(Error::Dfu(format!("init packet ({} B) exceeds command object max {max}", init.len())));
        }
        self.create(ObjectType::Command, init.len() as u32)?;
        self.stream(&init)?;
        self.check_crc(init.len(), crc32fast::hash(&init))?;
        self.request(OpCode::Execute, &[])?;

        let (max, _, _) = self.select(ObjectType::Data)?;
        if max == 0 {
            return Err(Error::Dfu("bootloader reported data object max size 0".into()));
        }
        let mut hasher = crc32fast::Hasher::new();
        let mut done = 0usize;
        let mut activation = Activation::Confirmed;
        for obj in image.chunks(max as usize) {
            self.create(ObjectType::Data, obj.len() as u32)?;
            self.stream(obj)?;
            hasher.update(obj);
            done += obj.len();
            self.check_crc(done, hasher.clone().finalize())?;
            // The last Execute triggers activation and a reset, so its
            // reply may never arrive. Only that is let through: a refusal
            // or a garbled reply means the bootloader is still there and
            // the image is not running.
            let last = done == image.len();
            // Before it answers the last one, the bootloader checks the
            // whole image and saves its settings: over a second for 256 KiB.
            match self.request_within(OpCode::Execute, &[], if last { FINAL_EXECUTE_READS } else { 1 }) {
                Ok(_) => {}
                Err(e) if last && reply_lost(&e) => {
                    log::debug!("final execute: {e} (device probably reset)");
                    activation = Activation::Unconfirmed;
                }
                Err(e) => return Err(e),
            }
            progress(DfuProgress::Data { done, total: image.len() });
        }
        if activation == Activation::Confirmed {
            progress(DfuProgress::Done);
        }
        Ok(activation)
    }
}

fn le_u16(b: &[u8], o: usize) -> Result<u16> {
    b.get(o..o + 2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
        .ok_or_else(|| Error::Dfu("truncated response".into()))
}

fn le_u32(b: &[u8], o: usize) -> Result<u32> {
    b.get(o..o + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| Error::Dfu("truncated response".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny fake Open DFU bootloader. Responses are queued when a request
    /// frame completes; reads drain them.
    struct MockBootloader {
        dec: slip::Decoder,
        out: Vec<u8>,
        mtu: u16,
        max_data: u32,
        obj: Vec<u8>,
        /// Committed data so far (for the data object CRC/offset).
        data: Vec<u8>,
        cur_type: u8,
        init: Option<Vec<u8>>,
        executes: usize,
    }

    impl MockBootloader {
        fn new() -> Self {
            Self { dec: slip::Decoder::new(), out: vec![], mtu: 131, max_data: 4096, obj: vec![], data: vec![], cur_type: 0, init: None, executes: 0 }
        }
        fn reply(&mut self, op: u8, payload: &[u8]) {
            let mut r = vec![0x60, op, 0x01];
            r.extend_from_slice(payload);
            slip::encode(&r, &mut self.out);
        }
        fn handle(&mut self, f: Vec<u8>) {
            let op = f[0];
            let p = &f[1..];
            match op {
                0x00 => self.reply(op, &[1]),
                0x07 => self.reply(op, &self.mtu.to_le_bytes()),
                0x02 => self.reply(op, &[]),
                0x06 => {
                    self.cur_type = p[0];
                    let max = if p[0] == 1 { 256u32 } else { self.max_data };
                    let mut r = max.to_le_bytes().to_vec();
                    r.extend_from_slice(&[0; 8]);
                    self.reply(op, &r);
                }
                0x01 => {
                    self.cur_type = p[0];
                    self.obj.clear();
                    self.reply(op, &[]);
                }
                0x08 => {
                    assert!(f.len() * 2 < self.mtu as usize + 2, "write exceeds MTU");
                    self.obj.extend_from_slice(p);
                }
                0x03 => {
                    let (off, crc) = if self.cur_type == 1 {
                        (self.obj.len(), crc32fast::hash(&self.obj))
                    } else {
                        let mut all = self.data.clone();
                        all.extend_from_slice(&self.obj);
                        (all.len(), crc32fast::hash(&all))
                    };
                    let mut r = (off as u32).to_le_bytes().to_vec();
                    r.extend_from_slice(&crc.to_le_bytes());
                    self.reply(op, &r);
                }
                0x04 => {
                    self.executes += 1;
                    if self.cur_type == 1 {
                        self.init = Some(std::mem::take(&mut self.obj));
                    } else {
                        let o = std::mem::take(&mut self.obj);
                        self.data.extend_from_slice(&o);
                    }
                    self.reply(op, &[]);
                }
                _ => {
                    slip::encode(&[0x60, op, 0x02], &mut self.out);
                }
            }
        }
    }

    impl Write for MockBootloader {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            for &b in buf {
                if let Some(f) = self.dec.push(b).unwrap() {
                    self.handle(f);
                }
            }
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Read for MockBootloader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.out.is_empty() {
                return Err(ErrorKind::TimedOut.into());
            }
            let n = buf.len().min(self.out.len()).min(7); // small reads to exercise buffering
            buf[..n].copy_from_slice(&self.out[..n]);
            self.out.drain(..n);
            Ok(n)
        }
    }

    #[test]
    fn full_transfer_against_mock() {
        let mut mock = MockBootloader::new();
        let image: Vec<u8> = (0..10_000u32).map(|i| (i * 7 + (i >> 8)) as u8).collect::<Vec<_>>();
        let mut image = image;
        image.extend_from_slice(&[0xC0, 0xDB, 0xC0, 0xDB]); // SLIP-special bytes
        let mut steps = vec![];
        {
            let mut c = DfuConnection::new(&mut mock).unwrap();
            assert_eq!(c.flash(&image, &mut |p| steps.push(p)).unwrap(), Activation::Confirmed);
        }
        assert_eq!(mock.data, image);
        assert_eq!(mock.init.as_deref(), Some(&init_packet::InitCommand::for_application(&image).encode()[..]));
        assert_eq!(mock.executes, 1 + 3); // init + 3 data objects of <=4096
        assert!(matches!(steps.last(), Some(DfuProgress::Done)));
    }

    #[test]
    fn rejects_unaligned_and_reports_errors() {
        let mut mock = MockBootloader::new();
        let mut c = DfuConnection::new(&mut mock).unwrap();
        assert!(c.flash(&[1, 2, 3], &mut |_| {}).is_err());
        // Unsupported opcode -> readable error, no panic.
        let e = c.request(OpCode::Ping, &[1]).unwrap_err();
        assert!(matches!(e, Error::DfuRejected { op: OpCode::Ping, code: 0x02, ext: None }), "{e:?}");
        assert_eq!(e.to_string(), "Nordic DFU: Ping failed: opcode not supported (0x02)");
        let e = Error::DfuRejected { op: OpCode::Execute, code: 0x0B, ext: Some(0x0C) };
        assert_eq!(e.to_string(), "Nordic DFU: Execute failed: extended error 0x0b: verification failed (0x0c)");
    }
}
