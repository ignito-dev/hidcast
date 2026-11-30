//! Review f0323d0, finding F5: an explicit negative response to the final
//! Execute must fail the flash. The mock here is a copy of the in-crate one
//! (private to `dfu::tests`), with a switch to reject one Execute.

use std::io::{ErrorKind, Read, Write};

use hidcast_flash::dfu::{DfuConnection, DfuProgress, slip};

/// A tiny fake Open DFU bootloader. `reject_execute` = the 1-based Execute
/// (init packet = 1, then one per data object) to answer with
/// "extended error: verification failed" instead of success.
struct MockBootloader {
    dec: slip::Decoder,
    out: Vec<u8>,
    mtu: u16,
    max_data: u32,
    obj: Vec<u8>,
    data: Vec<u8>,
    cur_type: u8,
    executes: usize,
    reject_execute: Option<usize>,
}

impl MockBootloader {
    fn new(reject_execute: Option<usize>) -> Self {
        Self {
            dec: slip::Decoder::new(),
            out: vec![],
            mtu: 131,
            max_data: 4096,
            obj: vec![],
            data: vec![],
            cur_type: 0,
            executes: 0,
            reject_execute,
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
                if self.reject_execute == Some(self.executes) {
                    // Response, Execute, NRF_DFU_RES_CODE_EXT_ERROR,
                    // NRF_DFU_EXT_ERROR_VERIFICATION_FAILED: the bootloader
                    // is still there and says no.
                    slip::encode(&[0x60, 0x04, 0x0B, 0x0C], &mut self.out);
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
        if self.out.is_empty() {
            return Err(ErrorKind::TimedOut.into());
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

fn run(reject: Option<usize>) -> (hidcast_flash::Result<()>, Vec<DfuProgress>, usize) {
    let mut mock = MockBootloader::new(reject);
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
    r.unwrap();
    assert_eq!(executes, LAST_EXECUTE);
    assert!(matches!(steps.last(), Some(DfuProgress::Done)));
}

/// Control: the same rejection on an earlier Execute is reported today.
#[test]
fn control_rejected_earlier_execute_is_an_error() {
    let (r, _, _) = run(Some(LAST_EXECUTE - 1));
    let e = r.unwrap_err().to_string();
    assert!(e.contains("Execute failed") && e.contains("verification failed"), "{e}");
}

/// F5: the bootloader explicitly refuses to activate the image.
#[test]
fn rejected_final_execute_is_an_error() {
    let (r, steps, executes) = run(Some(LAST_EXECUTE));
    assert_eq!(executes, LAST_EXECUTE, "the mock must have seen the final Execute");
    assert!(
        r.is_err(),
        "flash() returned Ok although the bootloader answered the final Execute with \
         'extended error: verification failed'; progress events: {steps:?}"
    );
    assert!(!steps.iter().any(|p| matches!(p, DfuProgress::Done)), "Done reported for a rejected image");
}
