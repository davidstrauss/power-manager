//! Outer ZX frame (§5.1).
//!
//! ```text
//! offset  size  value
//! 0       2     FF 09                magic
//! 2       2     total length, u16 LE (header + payload + checksum)
//! 4       1     03                   ("b4"; constant from the host)
//! 5       1     00                   ("b5"; devices send other values)
//! 6       1     function type        (1 = handshake/session, 15 = telemetry/OTA on A2687)
//! 7       2     opcode [group, id]   group carries flag bits 0x40/0x80/0x08
//! 9       n     payload
//! 9+n     1     XOR of bytes 0 .. 8+n
//! ```

use std::fmt;

/// Frame magic, `FF 09`.
pub const MAGIC: [u8; 2] = [0xFF, 0x09];
/// Bytes of a frame that are not payload: 9 header bytes and the checksum.
pub const OVERHEAD: usize = 10;
/// Header length (everything before the payload).
pub const HEADER_LEN: usize = 9;
/// Largest frame the assembler accepts before it assumes it lost sync.
pub const MAX_FRAME_LEN: usize = 4096;

/// Opcode group bit: the payload is encrypted.
pub const FLAG_ENCRYPTED: u8 = 0x40;
/// Opcode group bit: this frame is one fragment of a larger one.
pub const FLAG_FRAGMENT: u8 = 0x80;
/// Opcode group bit: this frame is a response/ack.
pub const FLAG_RESPONSE: u8 = 0x08;

/// Default `b4`/`b5` bytes the host sends.
pub const HOST_B4: u8 = 0x03;
pub const HOST_B5: u8 = 0x00;

/// Function type used by the handshake (and every A2345 command).
pub const FUNCTION_SESSION: u8 = 0x01;
/// Function type the A2687 uses for telemetry/settings (public captures) and
/// the A2345 for OTA.
pub const FUNCTION_TELEMETRY: u8 = 0x0F;

/// XOR of all bytes.
pub fn checksum(data: &[u8]) -> u8 {
    data.iter().fold(0, |acc, b| acc ^ b)
}

/// A decoded (or to-be-encoded) frame. `opcode` is kept raw, flag bits
/// included, so that a parsed frame re-encodes byte for byte.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub b4: u8,
    pub b5: u8,
    pub function_type: u8,
    pub opcode: [u8; 2],
    pub payload: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrameError {
    TooShort(usize),
    BadMagic([u8; 2]),
    LengthMismatch { declared: usize, actual: usize },
    BadChecksum { computed: u8, found: u8 },
    TooLong(usize),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FrameError::TooShort(n) => write!(f, "frame too short ({n} bytes, need >= {OVERHEAD})"),
            FrameError::BadMagic(m) => {
                write!(f, "bad magic {:02X} {:02X} (want FF 09)", m[0], m[1])
            }
            FrameError::LengthMismatch { declared, actual } => {
                write!(f, "length field says {declared} bytes, got {actual}")
            }
            FrameError::BadChecksum { computed, found } => {
                write!(
                    f,
                    "checksum mismatch: computed {computed:02X}, frame has {found:02X}"
                )
            }
            FrameError::TooLong(n) => write!(f, "frame too long ({n} bytes)"),
        }
    }
}

impl std::error::Error for FrameError {}

impl Frame {
    /// A host-to-device frame. `opcode` is the plain 16-bit opcode
    /// (`0x0001`, `0x0200`, ...); the encrypted flag is added when requested.
    pub fn request(function_type: u8, opcode: u16, payload: Vec<u8>, encrypted: bool) -> Self {
        let [mut hi, lo] = opcode.to_be_bytes();
        if encrypted {
            hi |= FLAG_ENCRYPTED;
        }
        Frame {
            b4: HOST_B4,
            b5: HOST_B5,
            function_type,
            opcode: [hi, lo],
            payload,
        }
    }

    /// Total encoded length.
    pub fn encoded_len(&self) -> usize {
        self.payload.len() + OVERHEAD
    }

    /// Serialize with length field and checksum.
    ///
    /// # Panics
    /// If the frame would exceed 65535 bytes (no real frame comes close).
    pub fn encode(&self) -> Vec<u8> {
        let len = self.encoded_len();
        assert!(len <= u16::MAX as usize, "frame too long: {len}");
        let mut out = Vec::with_capacity(len);
        out.extend_from_slice(&MAGIC);
        out.extend_from_slice(&(len as u16).to_le_bytes());
        out.extend_from_slice(&[
            self.b4,
            self.b5,
            self.function_type,
            self.opcode[0],
            self.opcode[1],
        ]);
        out.extend_from_slice(&self.payload);
        out.push(checksum(&out));
        out
    }

    /// Strict parse: magic, length field, and checksum must all match.
    pub fn parse(raw: &[u8]) -> Result<Frame, FrameError> {
        let (frame, ok) = Self::parse_ignoring_checksum(raw)?;
        if !ok {
            return Err(FrameError::BadChecksum {
                computed: checksum(&raw[..raw.len() - 1]),
                found: raw[raw.len() - 1],
            });
        }
        Ok(frame)
    }

    /// Parse, reporting the checksum result instead of failing on it. Magic and
    /// length are still enforced.
    pub fn parse_ignoring_checksum(raw: &[u8]) -> Result<(Frame, bool), FrameError> {
        if raw.len() < OVERHEAD {
            return Err(FrameError::TooShort(raw.len()));
        }
        if raw[0..2] != MAGIC {
            return Err(FrameError::BadMagic([raw[0], raw[1]]));
        }
        let declared = u16::from_le_bytes([raw[2], raw[3]]) as usize;
        if declared != raw.len() {
            return Err(FrameError::LengthMismatch {
                declared,
                actual: raw.len(),
            });
        }
        let ok = checksum(&raw[..raw.len() - 1]) == raw[raw.len() - 1];
        Ok((
            Frame {
                b4: raw[4],
                b5: raw[5],
                function_type: raw[6],
                opcode: [raw[7], raw[8]],
                payload: raw[HEADER_LEN..raw.len() - 1].to_vec(),
            },
            ok,
        ))
    }

    /// Opcode with the flag bits (encrypted, fragment, response) cleared, e.g.
    /// a response `48 01` gives `0x0001`.
    pub fn base_opcode(&self) -> u16 {
        let hi = self.opcode[0] & !(FLAG_ENCRYPTED | FLAG_FRAGMENT | FLAG_RESPONSE);
        u16::from_be_bytes([hi, self.opcode[1]])
    }

    /// Raw opcode with only the encrypted and fragment bits cleared (keeps the
    /// response bit), e.g. `0x0801`.
    pub fn opcode_without_crypto(&self) -> u16 {
        let hi = self.opcode[0] & !(FLAG_ENCRYPTED | FLAG_FRAGMENT);
        u16::from_be_bytes([hi, self.opcode[1]])
    }

    pub fn is_encrypted(&self) -> bool {
        self.opcode[0] & FLAG_ENCRYPTED != 0
    }

    pub fn is_fragment(&self) -> bool {
        self.opcode[0] & FLAG_FRAGMENT != 0
    }

    pub fn is_response(&self) -> bool {
        self.opcode[0] & FLAG_RESPONSE != 0
    }
}

/// Rebuilds frames from a byte stream of notifications, which may split one
/// frame or carry several. Cuts on the length field and resynchronizes on the
/// magic if garbage arrives.
#[derive(Default, Debug)]
pub struct FrameAssembler {
    buf: Vec<u8>,
    dropped: usize,
}

impl FrameAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add bytes; returns every complete raw frame now available.
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<Vec<u8>> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        loop {
            if self.buf.len() < 4 {
                break;
            }
            if self.buf[0..2] != MAGIC {
                self.buf.remove(0);
                self.dropped += 1;
                continue;
            }
            let n = u16::from_le_bytes([self.buf[2], self.buf[3]]) as usize;
            if !(OVERHEAD..=MAX_FRAME_LEN).contains(&n) {
                self.buf.remove(0);
                self.dropped += 1;
                continue;
            }
            if self.buf.len() < n {
                break;
            }
            out.push(self.buf.drain(..n).collect());
        }
        out
    }

    /// Bytes waiting for the rest of a frame.
    pub fn pending(&self) -> &[u8] {
        &self.buf
    }

    /// Bytes thrown away while resynchronizing.
    pub fn dropped(&self) -> usize {
        self.dropped
    }

    pub fn reset(&mut self) {
        self.buf.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(s: &str) -> Vec<u8> {
        hex::decode(s.replace(' ', "")).unwrap()
    }

    #[test]
    fn checksum_is_xor() {
        assert_eq!(checksum(&[]), 0);
        assert_eq!(checksum(&[0xFF, 0x09]), 0xF6);
        assert_eq!(checksum(&[0x12, 0x12]), 0);
    }

    #[test]
    fn round_trip() {
        let f = Frame::request(1, 0x0029, vec![0xA1, 0x04, 1, 2, 3, 4], false);
        let raw = f.encode();
        assert_eq!(&raw[..2], &MAGIC);
        assert_eq!(u16::from_le_bytes([raw[2], raw[3]]) as usize, raw.len());
        assert_eq!(raw.len(), 6 + OVERHEAD);
        assert_eq!(&raw[4..9], &[0x03, 0x00, 0x01, 0x00, 0x29]);
        assert_eq!(Frame::parse(&raw).unwrap(), f);
    }

    #[test]
    fn encrypted_flag_sets_bit_6_of_group() {
        let f = Frame::request(0x0F, 0x0200, vec![1, 2, 3], true);
        assert_eq!(f.opcode, [0x42, 0x00]);
        assert!(f.is_encrypted());
        assert_eq!(f.base_opcode(), 0x0200);
    }

    #[test]
    fn response_flags_strip() {
        let f = Frame {
            b4: 3,
            b5: 1,
            function_type: 1,
            opcode: [0x48, 0x21],
            payload: vec![],
        };
        assert!(f.is_response() && f.is_encrypted() && !f.is_fragment());
        assert_eq!(f.base_opcode(), 0x0021);
        assert_eq!(f.opcode_without_crypto(), 0x0821);
    }

    /// A real legacy-firmware A2687 negotiation frame (plaintext 0x0001), as
    /// published in djui/ankered (MIT) from the T-REX-XP/Anker-BLE PoC.
    #[test]
    fn parses_published_capture() {
        let raw = h("ff0936000300010001a10442ad8c69a22462326463306231372d623735642d346162662d626136652d656337633939376332336537b9");
        let f = Frame::parse(&raw).unwrap();
        assert_eq!(f.function_type, 1);
        assert_eq!(f.base_opcode(), 0x0001);
        assert!(!f.is_encrypted());
        assert_eq!(f.payload[0], 0xA1);
        assert_eq!(f.encode(), raw);
    }

    #[test]
    fn rejects_bad_frames() {
        let mut raw = Frame::request(1, 1, vec![9; 4], false).encode();
        assert!(matches!(
            Frame::parse(&raw[..5]),
            Err(FrameError::TooShort(5))
        ));
        let last = raw.len() - 1;
        raw[last] ^= 1;
        assert!(matches!(
            Frame::parse(&raw),
            Err(FrameError::BadChecksum { .. })
        ));
        let (_, ok) = Frame::parse_ignoring_checksum(&raw).unwrap();
        assert!(!ok);
        raw[last] ^= 1;
        raw[2] += 1;
        assert!(matches!(
            Frame::parse(&raw),
            Err(FrameError::LengthMismatch { .. })
        ));
        raw[2] -= 1;
        raw[0] = 0xFE;
        assert!(matches!(Frame::parse(&raw), Err(FrameError::BadMagic(_))));
    }

    #[test]
    fn assembler_splits_and_joins() {
        let a = Frame::request(1, 1, vec![1, 2, 3], false).encode();
        let b = Frame::request(1, 3, vec![4; 30], true).encode();
        let mut stream = vec![0x00, 0x13]; // garbage before
        stream.extend_from_slice(&a);
        stream.extend_from_slice(&b);
        let mut asm = FrameAssembler::new();
        let mut got = Vec::new();
        for chunk in stream.chunks(7) {
            got.extend(asm.feed(chunk));
        }
        assert_eq!(got, vec![a, b]);
        assert_eq!(asm.dropped(), 2);
        assert!(asm.pending().is_empty());
    }
}
