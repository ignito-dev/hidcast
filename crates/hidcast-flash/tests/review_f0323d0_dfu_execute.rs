//! Review f0323d0, finding F5: an explicit negative response to the final
//! Execute must fail the flash, and so must any other reply that is not a
//! success. Only a reply that never comes is taken for the bootloader
//! resetting, and then the result says the activation is unconfirmed. The
//! mock here is a copy of the in-crate one (private to `dfu::tests`), with
//! a switch for how it answers one Execute.

use std::io::{ErrorKind, Read, Write};

use hidcast_flash::dfu::{DfuConnection, DfuProgress, OpCode, slip};
use hidcast_flash::{Activation, Error};

/// How the mock answers the Execute picked by `MockBootloader::new`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    /// "Extended error: verification failed": the bootloader is still there
    /// and says no.
    Reject,
    /// Nothing, and reads time out: the bootloader reset first.
    Silent,
    /// Nothing, and the port closes (reads return 0 bytes).
    Closed,
    /// Nothing, and reads fail (the port went away).
    ReadError,
    /// A frame that is not a response.
    Garbage,
    /// A success, but for another opcode.
    WrongOpcode,
    /// A success that takes three read timeouts to come: a real bootloader
    /// checks the whole image and saves its settings before it answers the
    /// last Execute (over a second for 256 KiB on a Holyiot-24031).
    Slow,
}

/// A tiny fake Open DFU bootloader. `special` = the 1-based Execute (init
/// packet = 1, then one per data object) to answer differently, and how.
struct MockBootloader {
    dec: slip::Decoder,
    out: Vec<u8>,
    mtu: u16,
    max_data: u32,
    obj: Vec<u8>,
    data: Vec<u8>,
    cur_type: u8,
    executes: usize,
    special: Option<(usize, Answer)>,
    /// What reads return once nothing is queued.
    idle: Option<Answer>,
    /// A reply that is queued only after this many more reads timed out.
    late: Option<(u32, Vec<u8>)>,
}

impl MockBootloader {
    fn new(special: Option<(usize, Answer)>) -> Self {
        Self {
            dec: slip::Decoder::new(),
            out: vec![],
            mtu: 131,
            max_data: 4096,
            obj: vec![],
            data: vec![],
            cur_type: 0,
            executes: 0,
            special,
            idle: None,
            late: None,
        }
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
            0x08 => self.obj.extend_from_slice(p),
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
                if let Some((n, answer)) = self.special
                    && n == self.executes
                {
                    match answer {
                        // Response, Execute, NRF_DFU_RES_CODE_EXT_ERROR,
                        // NRF_DFU_EXT_ERROR_VERIFICATION_FAILED.
                        Answer::Reject => slip::encode(&[0x60, 0x04, 0x0B, 0x0C], &mut self.out),
                        Answer::Garbage => slip::encode(&[0x42, 0x04, 0x01], &mut self.out),
                        Answer::WrongOpcode => slip::encode(&[0x60, 0x03, 0x01], &mut self.out),
                        Answer::Silent | Answer::Closed | Answer::ReadError => self.idle = Some(answer),
                        Answer::Slow => {
                            if self.cur_type != 1 {
                                let o = std::mem::take(&mut self.obj);
                                self.data.extend_from_slice(&o);
                            }
                            let mut reply = vec![];
                            slip::encode(&[0x60, 0x04, 0x01], &mut reply);
                            self.late = Some((3, reply));
                        }
                    }
                    return;
                }
                if self.cur_type != 1 {
                    let o = std::mem::take(&mut self.obj);
                    self.data.extend_from_slice(&o);
                }
                self.reply(op, &[]);
            }
            _ => slip::encode(&[0x60, op, 0x02], &mut self.out),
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
        if self.out.is_empty()
            && let Some((left, reply)) = self.late.take()
        {
            if left > 0 {
                self.late = Some((left - 1, reply));
                return Err(ErrorKind::TimedOut.into());
            }
            self.out = reply;
        }
        if self.out.is_empty() {
            return match self.idle {
                Some(Answer::Closed) => Ok(0),
                Some(Answer::ReadError) => Err(ErrorKind::BrokenPipe.into()),
                _ => Err(ErrorKind::TimedOut.into()),
            };
        }
        let n = buf.len().min(self.out.len());
        buf[..n].copy_from_slice(&self.out[..n]);
        self.out.drain(..n);
        Ok(n)
    }
}

/// 10 000 bytes = 3 data objects of at most 4096, so 4 Executes in all.
fn image() -> Vec<u8> {
    (0..10_000u32).map(|i| (i * 7 + (i >> 8)) as u8).collect()
}

const LAST_EXECUTE: usize = 4;

fn run(special: Option<(usize, Answer)>) -> (hidcast_flash::Result<Activation>, Vec<DfuProgress>, usize) {
    let mut mock = MockBootloader::new(special);
    let mut steps = vec![];
    let r = {
        let mut c = DfuConnection::new(&mut mock).unwrap();
        c.flash(&image(), &mut |p| steps.push(p))
    };
    (r, steps, mock.executes)
}

/// Control: the mock accepts a normal transfer.
#[test]
fn control_transfer_without_rejection_succeeds() {
    let (r, steps, executes) = run(None);
    assert_eq!(r.unwrap(), Activation::Confirmed);
    assert_eq!(executes, LAST_EXECUTE);
    assert!(matches!(steps.last(), Some(DfuProgress::Done)));
}

/// Control: the same rejection on an earlier Execute is reported today.
#[test]
fn control_rejected_earlier_execute_is_an_error() {
    let (r, _, _) = run(Some((LAST_EXECUTE - 1, Answer::Reject)));
    let e = r.unwrap_err().to_string();
    assert!(e.contains("Execute failed") && e.contains("verification failed"), "{e}");
}

/// F5: the bootloader explicitly refuses to activate the image.
#[test]
fn rejected_final_execute_is_an_error() {
    let (r, steps, executes) = run(Some((LAST_EXECUTE, Answer::Reject)));
    assert_eq!(executes, LAST_EXECUTE, "the mock must have seen the final Execute");
    assert!(
        r.is_err(),
        "flash() returned Ok although the bootloader answered the final Execute with \
         'extended error: verification failed'; progress events: {steps:?}"
    );
    assert!(!steps.iter().any(|p| matches!(p, DfuProgress::Done)), "Done reported for a rejected image");
    // The caller can tell a refusal from a broken link, and gets the codes.
    let e = r.unwrap_err();
    assert!(matches!(e, Error::DfuRejected { op: OpCode::Execute, code: 0x0B, ext: Some(0x0C) }), "{e:?}");
    assert!(e.to_string().contains("Execute failed") && e.to_string().contains("verification failed"), "{e}");
}

/// The bootloader resets before its reply to the final Execute is out: the
/// transfer is not failed, but it is not reported as confirmed either.
#[test]
fn lost_final_reply_is_tolerated_as_unconfirmed() {
    for lost in [Answer::Silent, Answer::Closed, Answer::ReadError] {
        let (r, steps, executes) = run(Some((LAST_EXECUTE, lost)));
        assert_eq!(executes, LAST_EXECUTE, "{lost:?}");
        assert_eq!(r.unwrap(), Activation::Unconfirmed, "{lost:?}");
        assert!(!steps.iter().any(|p| matches!(p, DfuProgress::Done)), "{lost:?}: Done reported without a confirmation");
        assert!(matches!(steps.last(), Some(DfuProgress::Data { done: 10_000, total: 10_000 })), "{lost:?}: {steps:?}");
    }
}

/// The answer to the final Execute is waited for longer than any other, so
/// a bootloader that takes its time over it still confirms the image.
#[test]
fn slow_final_reply_is_confirmed() {
    let (r, steps, executes) = run(Some((LAST_EXECUTE, Answer::Slow)));
    assert_eq!(executes, LAST_EXECUTE);
    assert_eq!(r.unwrap(), Activation::Confirmed);
    assert!(matches!(steps.last(), Some(DfuProgress::Done)), "{steps:?}");
}

/// Only the final one: a reply that late to an earlier step is a timeout.
#[test]
fn slow_reply_before_the_end_is_an_error() {
    let (r, steps, _) = run(Some((LAST_EXECUTE - 1, Answer::Slow)));
    assert!(matches!(r, Err(Error::Timeout { .. })), "{r:?}");
    assert!(!steps.iter().any(|p| matches!(p, DfuProgress::Done)));
}

/// The same loss anywhere before the end is an error: only the final
/// Execute makes the bootloader reset.
#[test]
fn lost_reply_before_the_end_is_an_error() {
    for lost in [Answer::Silent, Answer::Closed, Answer::ReadError] {
        let (r, _, _) = run(Some((LAST_EXECUTE - 1, lost)));
        assert!(r.is_err(), "{lost:?}");
    }
}

/// A reply to the final Execute that arrives but is not a success response
/// for it is an error: the bootloader is still talking, so it did not reset
/// into the new image.
#[test]
fn malformed_final_reply_is_an_error() {
    for (bad, text) in [(Answer::Garbage, "malformed response"), (Answer::WrongOpcode, "response for opcode")] {
        let (r, steps, executes) = run(Some((LAST_EXECUTE, bad)));
        assert_eq!(executes, LAST_EXECUTE, "{bad:?}");
        let e = r.expect_err("a garbled final reply must fail the flash");
        assert!(matches!(e, Error::Dfu(_)), "{bad:?}: {e:?}");
        assert!(e.to_string().contains(text), "{bad:?}: {e}");
        assert!(!steps.iter().any(|p| matches!(p, DfuProgress::Done)), "{bad:?}");
    }
}
