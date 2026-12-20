//! Payload TLVs.
//!
//! Two encodings exist (§4.1, §5.2):
//!
//! * **Handshake TLVs**: `tag, len, value`
//!   with a one-byte length and **no type byte**. Tags auto-increment from A1.
//! * **Command TLVs**: a header `A1 01 21`, then
//!   `tag, len, type, value` where `len = len(value) + 1` and `type` is 1 (u8),
//!   2 (u16), 3 (u32) or 4 (bytes), and a trailer timestamp `FE 05 03 <u32 LE>`.
//!   The A2687 is seen in public captures with a bare trailer `FE 04 <u32>` on
//!   status polls, so the trailer form is selectable.
//!
//! Responses are parsed with [`parse_tlvs`] into `(tag, value)` pairs; typed
//! values can be interpreted with [`TypedValue::decode`].

use std::fmt;

/// One `tag, value` element.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tlv {
    pub tag: u8,
    pub value: Vec<u8>,
}

impl Tlv {
    pub fn new(tag: u8, value: impl Into<Vec<u8>>) -> Self {
        Tlv {
            tag,
            value: value.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TlvError {
    /// A value too long for the length field.
    ValueTooLong { tag: u8, len: usize },
    /// The declared length runs past the end of the buffer.
    Truncated {
        offset: usize,
        tag: u8,
        declared: usize,
        available: usize,
    },
    /// A tag byte with nothing after it.
    DanglingTag { offset: usize, tag: u8 },
}

impl fmt::Display for TlvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TlvError::ValueTooLong { tag, len } => {
                write!(f, "TLV {tag:02X}: value of {len} bytes too long")
            }
            TlvError::Truncated {
                offset,
                tag,
                declared,
                available,
            } => write!(
                f,
                "TLV {tag:02X} at offset {offset}: declares {declared} bytes, only {available} left"
            ),
            TlvError::DanglingTag { offset, tag } => {
                write!(f, "TLV {tag:02X} at offset {offset} has no length byte")
            }
        }
    }
}

impl std::error::Error for TlvError {}

// ---------------------------------------------------------------------------
// Handshake TLVs (no type byte)

/// Encode handshake TLVs in the given order: `tag, len(u8), value`.
pub fn encode_handshake(items: &[Tlv]) -> Result<Vec<u8>, TlvError> {
    let mut out = Vec::new();
    for it in items {
        if it.value.len() > 0xFF {
            return Err(TlvError::ValueTooLong {
                tag: it.tag,
                len: it.value.len(),
            });
        }
        out.push(it.tag);
        out.push(it.value.len() as u8);
        out.extend_from_slice(&it.value);
    }
    Ok(out)
}

/// Parse `tag, len(u8), value` elements until the buffer ends. Strict: a
/// length that overruns the buffer is an error.
pub fn parse_tlvs(buf: &[u8]) -> Result<Vec<Tlv>, TlvError> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < buf.len() {
        let tag = buf[i];
        if i + 1 >= buf.len() {
            return Err(TlvError::DanglingTag { offset: i, tag });
        }
        let n = buf[i + 1] as usize;
        let start = i + 2;
        if start + n > buf.len() {
            return Err(TlvError::Truncated {
                offset: i,
                tag,
                declared: n,
                available: buf.len() - start,
            });
        }
        out.push(Tlv::new(tag, &buf[start..start + n]));
        i = start + n;
    }
    Ok(out)
}

/// Look up the first TLV with `tag`.
pub fn find(tlvs: &[Tlv], tag: u8) -> Option<&[u8]> {
    tlvs.iter()
        .find(|t| t.tag == tag)
        .map(|t| t.value.as_slice())
}

// ---------------------------------------------------------------------------
// Command TLVs (typed)

/// Type byte of a command TLV value (§5.2). `Text` (0) is seen in responses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueType {
    Text = 0,
    U8 = 1,
    U16 = 2,
    U32 = 3,
    Bytes = 4,
}

/// A typed value for command TLVs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    U8(u8),
    U16(u16),
    U32(u32),
    Bytes(Vec<u8>),
    /// Type 0, ASCII text (the A2687 screensaver select's `FD` field).
    Text(String),
}

impl Value {
    fn type_byte(&self) -> u8 {
        match self {
            Value::U8(_) => ValueType::U8 as u8,
            Value::U16(_) => ValueType::U16 as u8,
            Value::U32(_) => ValueType::U32 as u8,
            Value::Bytes(_) => ValueType::Bytes as u8,
            Value::Text(_) => ValueType::Text as u8,
        }
    }

    fn bytes(&self) -> Vec<u8> {
        match self {
            Value::U8(v) => vec![*v],
            Value::U16(v) => v.to_le_bytes().to_vec(),
            Value::U32(v) => v.to_le_bytes().to_vec(),
            Value::Bytes(b) => b.clone(),
            Value::Text(s) => s.as_bytes().to_vec(),
        }
    }
}

/// How the `len` of a command TLV is written when it exceeds 0x78
/// (§5.2). The exact long form is unverified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LengthMode {
    /// Always one byte; values longer than 254 bytes are an error.
    Short,
    /// One byte up to 0x78, otherwise two bytes little-endian.
    MoreLength,
}

/// The timestamp trailer of a command payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trailer {
    /// `FE 05 03 <u32 LE>`: typed u32, as the protocol doc describes.
    Typed(u32),
    /// `FE 04 <u32 LE>`: bare u32, as public A2687 status polls send (observed).
    Bare(u32),
    /// No trailer.
    None,
}

/// Command TLV header `A1 01 21`.
pub const COMMAND_HEADER: [u8; 3] = [0xA1, 0x01, 0x21];

/// Build a command payload: header, `items` sorted by tag, trailer.
pub fn encode_command(
    items: &[(u8, Value)],
    trailer: Trailer,
    mode: LengthMode,
) -> Result<Vec<u8>, TlvError> {
    let mut out = COMMAND_HEADER.to_vec();
    let mut sorted: Vec<&(u8, Value)> = items.iter().collect();
    sorted.sort_by_key(|(t, _)| *t);
    for (tag, v) in sorted {
        let body = v.bytes();
        let len = body.len() + 1;
        match mode {
            LengthMode::Short => {
                if len > 0xFF {
                    return Err(TlvError::ValueTooLong {
                        tag: *tag,
                        len: body.len(),
                    });
                }
                out.extend_from_slice(&[*tag, len as u8]);
            }
            LengthMode::MoreLength => {
                if len > 0xFFFF {
                    return Err(TlvError::ValueTooLong {
                        tag: *tag,
                        len: body.len(),
                    });
                }
                out.push(*tag);
                if len > 0x78 {
                    out.extend_from_slice(&(len as u16).to_le_bytes());
                } else {
                    out.push(len as u8);
                }
            }
        }
        out.push(v.type_byte());
        out.extend_from_slice(&body);
    }
    match trailer {
        Trailer::Typed(ts) => {
            out.extend_from_slice(&[0xFE, 0x05, 0x03]);
            out.extend_from_slice(&ts.to_le_bytes());
        }
        Trailer::Bare(ts) => {
            out.extend_from_slice(&[0xFE, 0x04]);
            out.extend_from_slice(&ts.to_le_bytes());
        }
        Trailer::None => {}
    }
    Ok(out)
}

/// Parse a command payload whose long-length tags are known to the caller
/// (`is_long(tag)` says the tag uses a two-byte LE length). With a predicate
/// that always returns false this is equivalent to [`parse_tlvs`].
pub fn parse_command_tlvs(buf: &[u8], is_long: impl Fn(u8) -> bool) -> Result<Vec<Tlv>, TlvError> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < buf.len() {
        let tag = buf[i];
        let (n, start) = if is_long(tag) {
            if i + 2 >= buf.len() {
                return Err(TlvError::DanglingTag { offset: i, tag });
            }
            (u16::from_le_bytes([buf[i + 1], buf[i + 2]]) as usize, i + 3)
        } else {
            if i + 1 >= buf.len() {
                return Err(TlvError::DanglingTag { offset: i, tag });
            }
            (buf[i + 1] as usize, i + 2)
        };
        if start + n > buf.len() {
            return Err(TlvError::Truncated {
                offset: i,
                tag,
                declared: n,
                available: buf.len() - start,
            });
        }
        out.push(Tlv::new(tag, &buf[start..start + n]));
        i = start + n;
    }
    Ok(out)
}

/// Interpretation of a TLV value whose first byte is a type tag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypedValue {
    Text(String),
    U8(u8),
    U16(u16),
    U32(u32),
    Bytes(Vec<u8>),
}

impl TypedValue {
    /// Decode `raw` as `type, data`. Returns `None` if the type byte is not
    /// one of 0..=4 or the data length does not fit the type.
    pub fn decode(raw: &[u8]) -> Option<TypedValue> {
        let (&t, d) = raw.split_first()?;
        match t {
            0 if d.iter().all(|&c| (0x20..0x7F).contains(&c) || c == 0) => Some(TypedValue::Text(
                String::from_utf8_lossy(d)
                    .trim_end_matches('\0')
                    .to_string(),
            )),
            1 if d.len() == 1 => Some(TypedValue::U8(d[0])),
            2 if d.len() == 2 => Some(TypedValue::U16(u16::from_le_bytes([d[0], d[1]]))),
            3 if d.len() == 4 => Some(TypedValue::U32(u32::from_le_bytes([
                d[0], d[1], d[2], d[3],
            ]))),
            4 => Some(TypedValue::Bytes(d.to_vec())),
            _ => None,
        }
    }
}

impl fmt::Display for TypedValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TypedValue::Text(s) => write!(f, "text {s:?}"),
            TypedValue::U8(v) => write!(f, "u8 {v} (0x{v:02X})"),
            TypedValue::U16(v) => write!(f, "u16 {v} (0x{v:04X})"),
            TypedValue::U32(v) => write!(f, "u32 {v} (0x{v:08X})"),
            TypedValue::Bytes(b) => {
                write!(f, "bytes[{}] ", b.len())?;
                for x in b {
                    write!(f, "{x:02X}")?;
                }
                Ok(())
            }
        }
    }
}

/// Find where a TLV list starts in a response payload: responses often carry
/// a leading status byte (`00 A1 01 31 ...` in public captures) and some A2687
/// identity replies a `03 00 ...` prefix of 6 bytes. Returns the first offset
/// among `[0, 1, 6]` whose remainder parses completely and starts with a tag
/// >= 0xA0, or `None`.
pub fn tlv_start(payload: &[u8]) -> Option<usize> {
    [0usize, 1, 6].into_iter().find(|&off| {
        off < payload.len() && payload[off] >= 0xA0 && parse_tlvs(&payload[off..]).is_ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handshake_round_trip() {
        let items = vec![
            Tlv::new(0xA1, 0x6789_ABCDu32.to_le_bytes()),
            Tlv::new(0xA2, b"user".to_vec()),
            Tlv::new(0xA3, vec![0x20]),
            Tlv::new(0xA4, vec![0x00, 0xF0]),
        ];
        let enc = encode_handshake(&items).unwrap();
        assert_eq!(
            enc,
            vec![
                0xA1, 4, 0xCD, 0xAB, 0x89, 0x67, 0xA2, 4, b'u', b's', b'e', b'r', 0xA3, 1, 0x20,
                0xA4, 2, 0x00, 0xF0
            ]
        );
        assert_eq!(parse_tlvs(&enc).unwrap(), items);
        assert_eq!(find(&items, 0xA3), Some(&[0x20][..]));
        assert_eq!(find(&items, 0xA9), None);
    }

    #[test]
    fn handshake_edges() {
        // empty value
        let enc = encode_handshake(&[Tlv::new(0xA2, vec![])]).unwrap();
        assert_eq!(enc, vec![0xA2, 0]);
        assert_eq!(parse_tlvs(&enc).unwrap(), vec![Tlv::new(0xA2, vec![])]);
        // exactly 255
        let enc = encode_handshake(&[Tlv::new(0xA1, vec![7; 255])]).unwrap();
        assert_eq!(enc.len(), 257);
        assert_eq!(parse_tlvs(&enc).unwrap()[0].value.len(), 255);
        // 256 too long
        assert!(matches!(
            encode_handshake(&[Tlv::new(0xA1, vec![7; 256])]),
            Err(TlvError::ValueTooLong {
                tag: 0xA1,
                len: 256
            })
        ));
        // truncated & dangling
        assert!(matches!(
            parse_tlvs(&[0xA1, 5, 1, 2]),
            Err(TlvError::Truncated { .. })
        ));
        assert!(matches!(
            parse_tlvs(&[0xA1, 1, 1, 0xA2]),
            Err(TlvError::DanglingTag { .. })
        ));
        assert_eq!(parse_tlvs(&[]).unwrap(), vec![]);
    }

    #[test]
    fn command_encoding_sorted_typed_with_trailer() {
        let ts = 0x0102_0304;
        let enc = encode_command(
            &[
                (0xA3, Value::U16(0x1234)),
                (0xA2, Value::U8(5)),
                (0xA4, Value::Bytes(b"US".to_vec())),
            ],
            Trailer::Typed(ts),
            LengthMode::Short,
        )
        .unwrap();
        assert_eq!(
            enc,
            vec![
                0xA1, 0x01, 0x21, // header
                0xA2, 2, 1, 5, // u8
                0xA3, 3, 2, 0x34, 0x12, // u16
                0xA4, 3, 4, b'U', b'S', // bytes
                0xFE, 5, 3, 4, 3, 2, 1, // trailer
            ]
        );
        let tlvs = parse_tlvs(&enc).unwrap();
        assert_eq!(tlvs[0], Tlv::new(0xA1, vec![0x21]));
        assert_eq!(
            TypedValue::decode(&tlvs[2].value),
            Some(TypedValue::U16(0x1234))
        );
        assert_eq!(
            TypedValue::decode(find(&tlvs, 0xFE).unwrap()),
            Some(TypedValue::U32(ts))
        );
    }

    #[test]
    fn bare_trailer_matches_public_status_poll() {
        // LYJW131/anker-prime-ble spec vector "status_probe" with epoch 1:
        // a1 01 21 fe 04 01 00 00 00
        let enc = encode_command(&[], Trailer::Bare(1), LengthMode::Short).unwrap();
        assert_eq!(enc, vec![0xA1, 0x01, 0x21, 0xFE, 0x04, 1, 0, 0, 0]);
    }

    #[test]
    fn command_long_length() {
        let long = vec![0xAB; 0x200];
        let enc = encode_command(
            &[(0xA2, Value::Bytes(long.clone()))],
            Trailer::None,
            LengthMode::MoreLength,
        )
        .unwrap();
        // header, tag, len u16 LE (0x201), type
        assert_eq!(&enc[3..7], &[0xA2, 0x01, 0x02, 4]);
        let tlvs = parse_command_tlvs(&enc, |t| t == 0xA2).unwrap();
        assert_eq!(tlvs[1].tag, 0xA2);
        assert_eq!(tlvs[1].value.len(), 0x201);
        assert_eq!(
            TypedValue::decode(&tlvs[1].value),
            Some(TypedValue::Bytes(long))
        );
        // 0x78 boundary: len = 0x78 stays one byte, 0x79 becomes two
        let enc = encode_command(
            &[(0xA2, Value::Bytes(vec![0; 0x77]))],
            Trailer::None,
            LengthMode::MoreLength,
        )
        .unwrap();
        assert_eq!(enc[4], 0x78);
        let enc = encode_command(
            &[(0xA2, Value::Bytes(vec![0; 0x78]))],
            Trailer::None,
            LengthMode::MoreLength,
        )
        .unwrap();
        assert_eq!(&enc[4..6], &[0x79, 0x00]);
        // Short mode refuses what does not fit
        assert!(encode_command(
            &[(0xA2, Value::Bytes(vec![0; 0xFF]))],
            Trailer::None,
            LengthMode::Short
        )
        .is_err());
        assert!(encode_command(
            &[(0xA2, Value::Bytes(vec![0; 0xFE]))],
            Trailer::None,
            LengthMode::Short
        )
        .is_ok());
    }

    #[test]
    fn typed_value_decoding() {
        assert_eq!(
            TypedValue::decode(&[0, b'v', b'1', 0]),
            Some(TypedValue::Text("v1".into()))
        );
        assert_eq!(TypedValue::decode(&[1, 9]), Some(TypedValue::U8(9)));
        assert_eq!(TypedValue::decode(&[1, 9, 9]), None);
        assert_eq!(
            TypedValue::decode(&[3, 1, 0, 0, 0]),
            Some(TypedValue::U32(1))
        );
        assert_eq!(TypedValue::decode(&[9, 1]), None);
        assert_eq!(TypedValue::decode(&[]), None);
    }

    #[test]
    fn finds_tlv_start() {
        assert_eq!(tlv_start(&[0xA1, 1, 0x31]), Some(0));
        assert_eq!(tlv_start(&[0x00, 0xA1, 1, 0x31]), Some(1));
        assert_eq!(tlv_start(&[0x03, 0x00, 1, 2, 3, 4, 0xA2, 1, 0]), Some(6));
        assert_eq!(tlv_start(&[0x05]), None);
    }
}
