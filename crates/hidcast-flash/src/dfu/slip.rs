//! SLIP framing (RFC 1055) as used by Nordic's serial DFU transport.

pub const END: u8 = 0xC0;
pub const ESC: u8 = 0xDB;
pub const ESC_END: u8 = 0xDC;
pub const ESC_ESC: u8 = 0xDD;

/// Encode one frame, terminated by END.
pub fn encode(buf: &[u8], out: &mut Vec<u8>) {
    for &b in buf {
        match b {
            END => out.extend_from_slice(&[ESC, ESC_END]),
            ESC => out.extend_from_slice(&[ESC, ESC_ESC]),
            _ => out.push(b),
        }
    }
    out.push(END);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlipError {
    /// ESC followed by something other than ESC_END / ESC_ESC.
    BadEscape(u8),
}

/// Incremental decoder: feed bytes, get complete frames out.
#[derive(Debug, Default)]
pub struct Decoder {
    buf: Vec<u8>,
    escaped: bool,
}

impl Decoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one byte. Returns a frame when END completes a non-empty one.
    pub fn push(&mut self, b: u8) -> Result<Option<Vec<u8>>, SlipError> {
        if self.escaped {
            self.escaped = false;
            match b {
                ESC_END => self.buf.push(END),
                ESC_ESC => self.buf.push(ESC),
                other => {
                    self.buf.clear();
                    return Err(SlipError::BadEscape(other));
                }
            }
            return Ok(None);
        }
        match b {
            END if self.buf.is_empty() => Ok(None), // leading/duplicate END: ignore
            END => Ok(Some(std::mem::take(&mut self.buf))),
            ESC => {
                self.escaped = true;
                Ok(None)
            }
            _ => {
                self.buf.push(b);
                Ok(None)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(b: &[u8]) -> Vec<u8> {
        let mut o = Vec::new();
        encode(b, &mut o);
        o
    }

    fn dec(b: &[u8]) -> Vec<Vec<u8>> {
        let mut d = Decoder::new();
        b.iter().filter_map(|&x| d.push(x).unwrap()).collect()
    }

    #[test]
    fn encode_vectors() {
        assert_eq!(enc(&[0]), vec![0, END]);
        assert_eq!(enc(&[END, 9]), vec![ESC, ESC_END, 9, END]);
        assert_eq!(enc(&[0, END, ESC, 1]), vec![0, ESC, ESC_END, ESC, ESC_ESC, 1, END]);
    }

    #[test]
    fn decode_vectors() {
        assert_eq!(dec(&[0, END]), vec![vec![0]]);
        assert_eq!(dec(&[END, ESC, ESC_END, 9, END]), vec![vec![END, 9]]);
        assert_eq!(dec(&[0, ESC, ESC_END, ESC, ESC_ESC, 1, END, 7, END]), vec![vec![0, END, ESC, 1], vec![7]]);
    }

    #[test]
    fn roundtrip_all_bytes() {
        let data: Vec<u8> = (0..=255).collect();
        assert_eq!(dec(&enc(&data)), vec![data]);
    }

    #[test]
    fn bad_escape() {
        let mut d = Decoder::new();
        d.push(ESC).unwrap();
        assert_eq!(d.push(0x01), Err(SlipError::BadEscape(0x01)));
        // Recovers afterwards.
        assert_eq!(d.push(5).unwrap(), None);
        assert_eq!(d.push(END).unwrap(), Some(vec![5]));
    }
}
