//! Firmware update over BLE for the A2345 / A2687 / A25X7 family (§7.4), as
//! a sans-I/O state machine.
//!
//! **Nothing in this module has run against a real charger.** Every byte
//! layout comes from protocol doc §7.4, which marks the whole section
//! Unverified. Each builder and parser repeats the confidence of the detail
//! it encodes; "guess" marks a choice the doc does not make at all.
//!
//! ```text
//! 00 89 condition check ─ 08 89 (A2 state, A3 condition, A4 reboot time)
//! [module image, if any]
//!   00 2E start (handshake TLVs: ts, userId, type, 01, 01, size, CRC-32/XZ, A8)
//!   08 2E (A1 = chunk size)
//!   00 2F data (A1 = u16 index, then the raw chunk), a window at a time, 2 ms apart
//!   08 2F (A0 = 16 complete / 17 error, else A1 = next index)
//! MCU image
//!   00 63 start (A2 size, A3 0A, A4 chunk size, A5 packet count)
//!   08 63
//!   00 64 data (A2 = u16 index, A3 = chunk), 120 ms apart on the A2687
//!   08 64 (A2 = next index)
//!   04 06 push (A3 progress %, A4 result); then the charger reboots
//! ```
//!
//! The driver loops on [`Transfer::poll`]: it writes every
//! [`Action::Send`] (encrypted, function byte 0x0F), listens until the
//! deadline of an [`Action::Wait`] and hands each decrypted frame that
//! arrives to [`Transfer::on_frame`], and stops at [`Action::Finished`].
//! Time is the caller's monotonic clock as a [`Duration`] since any fixed
//! start, so tests run on a virtual clock. Pacing is part of the machine: it
//! never yields two data packets closer together than the configured
//! interval, and [`Outgoing::pace`] repeats that as a hint.
//!
//! There is no documented abort or end command (§7.4, §7.6), so
//! [`Transfer::abort`] simply stops; nothing more is sent.

use crate::frame::{Frame, FUNCTION_TELEMETRY, OVERHEAD};
use crate::tlv::{
    encode_command, encode_handshake, parse_tlvs, tlv_start, LengthMode, Tlv, Trailer, TypedValue,
    Value,
};
use md5::{Digest, Md5};
use std::fmt;
use std::time::Duration;

/// `00 89` check conditions (§7.4 step 1). Unverified.
pub const CHECK_CONDITIONS: u16 = 0x0089;
/// `00 2E` module (Wi-Fi/BLE SoC) image start (§7.4 step 2). Unverified.
pub const MODULE_START: u16 = 0x002E;
/// `00 2F` module image data (§7.4 step 2). Unverified.
pub const MODULE_DATA: u16 = 0x002F;
/// `00 63` MCU image start (§7.4 step 3). Unverified; the doc calls
/// "0x63 = start, 0x64 = data" the likeliest reading, not certain.
pub const MCU_START: u16 = 0x0063;
/// `00 64` MCU image data (§7.4 step 3). Unverified.
pub const MCU_DATA: u16 = 0x0064;
/// Every request this module can produce. Only an OTA allowlist may contain
/// them; everything else must refuse them.
pub const REQUESTS: [u16; 5] = [
    CHECK_CONDITIONS,
    MODULE_START,
    MODULE_DATA,
    MCU_START,
    MCU_DATA,
];
/// The final-result push. §7.4 says `04 06`; §6.1 lists `03 06` as the
/// A2345's "OTA progress" push. Both are accepted. Unverified.
pub const RESULT_PUSHES: [u16; 2] = [0x0406, 0x0306];
/// Function byte of every OTA request: 15 (§5.1, §7.4: "function byte 15
/// (A2345)"; the A2687 uses 0x0F for all post-handshake commands, §11).
pub const FUNCTION_OTA: u8 = FUNCTION_TELEMETRY;

/// The A2687's gap between MCU data packets (§7.1, §7.4: 120 ms; the
/// A2345 uses 20 ms). Unverified.
pub const A2687_MCU_INTERVAL: Duration = Duration::from_millis(120);
/// Gap between module data packets (§7.4: 2 ms). Unverified.
pub const MODULE_INTERVAL: Duration = Duration::from_millis(2);
/// MCU chunk size the start request announces (§7.4: "default 120").
/// Unverified.
pub const DEFAULT_MCU_CHUNK: u16 = 120;
/// `A3` of the MCU start request (§7.4: `0A`; meaning unknown, possibly
/// the window). Unverified.
pub const MCU_START_A3: u8 = 0x0A;
/// GCM tag length the session cipher adds to every payload (§4.3).
pub const GCM_TAG_LEN: usize = 16;
/// Largest image accepted (the biggest Prime images seen are far smaller).
pub const MAX_IMAGE_LEN: usize = 16 << 20;
/// Transfer status `16` in `08 2F` / `08 64`: complete (§7.4, §7.6).
pub const TRANSFER_COMPLETE: u32 = 16;
/// Transfer status `17`: error (§7.4 "17 error?"). Unverified.
pub const TRANSFER_ERROR: u32 = 17;

// ---------------------------------------------------------------------------
// Integrity

/// CRC-32/XZ (§7.4): the standard reflected CRC-32, polynomial 0x04C11DB7,
/// init and final XOR 0xFFFFFFFF (identical to the zlib/PNG CRC-32).
pub fn crc32_xz(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Lowercase hex MD5 of `data`.
pub fn md5_hex(data: &[u8]) -> String {
    Md5::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Which chip an image is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageKind {
    /// The main microcontroller (`00 63` / `00 64`).
    Mcu,
    /// The Wi-Fi/BLE SoC (`00 2E` / `00 2F`). `module_type` is sent as
    /// `A3` of the start request (the cloud's `device_type`; a guess).
    Module { module_type: String },
}

impl fmt::Display for ImageKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ImageKind::Mcu => write!(f, "MCU image"),
            ImageKind::Module { module_type } => write!(f, "module image ({module_type})"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageError {
    Empty,
    TooLarge(usize),
    SizeMismatch { expected: u64, actual: usize },
    BadMd5(String),
    Md5Mismatch { expected: String, actual: String },
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ImageError::Empty => write!(f, "the image is empty"),
            ImageError::TooLarge(n) => {
                write!(
                    f,
                    "the image is {n} bytes, more than the {MAX_IMAGE_LEN} accepted"
                )
            }
            ImageError::SizeMismatch { expected, actual } => {
                write!(f, "the image is {actual} bytes, the cloud said {expected}")
            }
            ImageError::BadMd5(s) => write!(f, "{s:?} is not an MD5 (32 hex characters)"),
            ImageError::Md5Mismatch { expected, actual } => {
                write!(f, "MD5 {actual} does not match the cloud's {expected}")
            }
        }
    }
}

impl std::error::Error for ImageError {}

/// An image whose size and MD5 matched the cloud's metadata. The only way
/// to build one is [`VerifiedImage::verify`], and [`Transfer`] takes nothing
/// else.
#[derive(Clone, PartialEq, Eq)]
pub struct VerifiedImage {
    kind: ImageKind,
    bytes: Vec<u8>,
    md5: String,
    crc32: u32,
}

impl fmt::Debug for VerifiedImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VerifiedImage")
            .field("kind", &self.kind)
            .field("len", &self.bytes.len())
            .field("md5", &self.md5)
            .field("crc32", &format_args!("{:08X}", self.crc32))
            .finish()
    }
}

impl VerifiedImage {
    /// Check `bytes` against the cloud's size and MD5 (`file_size`,
    /// `file_md5`, §7.2–7.3).
    pub fn verify(
        kind: ImageKind,
        bytes: Vec<u8>,
        expected_md5: &str,
        expected_size: u64,
    ) -> Result<Self, ImageError> {
        let want = expected_md5.trim().to_ascii_lowercase();
        if want.len() != 32 || !want.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(ImageError::BadMd5(expected_md5.to_string()));
        }
        if bytes.is_empty() {
            return Err(ImageError::Empty);
        }
        if bytes.len() > MAX_IMAGE_LEN {
            return Err(ImageError::TooLarge(bytes.len()));
        }
        if bytes.len() as u64 != expected_size {
            return Err(ImageError::SizeMismatch {
                expected: expected_size,
                actual: bytes.len(),
            });
        }
        let md5 = md5_hex(&bytes);
        if md5 != want {
            return Err(ImageError::Md5Mismatch {
                expected: want,
                actual: md5,
            });
        }
        let crc32 = crc32_xz(&bytes);
        Ok(VerifiedImage {
            kind,
            bytes,
            md5,
            crc32,
        })
    }

    pub fn kind(&self) -> &ImageKind {
        &self.kind
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    pub fn md5_hex(&self) -> &str {
        &self.md5
    }

    pub fn crc32(&self) -> u32 {
        self.crc32
    }
}

// ---------------------------------------------------------------------------
// Request bodies

/// `00 89` body. §7.4 gives no request body; this sends the empty command
/// envelope `A1 01 21, FE 04 <ts>` that every other A2687 command uses
/// (§13, §16). Guess.
pub fn conditions_body(t: u32) -> Vec<u8> {
    encode_command(&[], Trailer::Bare(t), LengthMode::Short).expect("short")
}

/// `00 63` MCU start: `A2` = u32 size, `A3` = `0A`, `A4` = u16 chunk size,
/// `A5` = u16 packet count (§7.4, Unverified). Typed command TLVs behind
/// `A1 01 21` with the bare `FE 04` trailer, as every A2687 command (§16):
/// the doc names the tags from A2, which fits that envelope (guess).
pub fn mcu_start_body(size: u32, chunk: u16, packets: u16, t: u32) -> Vec<u8> {
    encode_command(
        &[
            (0xA2, Value::U32(size)),
            (0xA3, Value::U8(MCU_START_A3)),
            (0xA4, Value::U16(chunk)),
            (0xA5, Value::U16(packets)),
        ],
        Trailer::Bare(t),
        LengthMode::Short,
    )
    .expect("short")
}

/// `00 64` MCU data: `A2` = u16 packet index, `A3` = the chunk (§7.4,
/// Unverified). Same envelope as [`mcu_start_body`] (guess). Indexes start at
/// 0 (guess). `chunk` must be at most 254 bytes (one-byte TLV length).
pub fn mcu_data_body(index: u16, chunk: &[u8], t: u32) -> Vec<u8> {
    encode_command(
        &[
            (0xA2, Value::U16(index)),
            (0xA3, Value::Bytes(chunk.to_vec())),
        ],
        Trailer::Bare(t),
        LengthMode::Short,
    )
    .expect("chunk fits a one-byte length")
}

/// Plaintext length of an MCU data body with a `chunk`-byte chunk.
pub fn mcu_data_len(chunk: usize) -> usize {
    3 + 5 + (3 + chunk) + 6
}

/// `00 2E` module start (§7.4, Unverified): untyped TLVs counting from A1
/// like the handshake (the doc's table starts with `A1` = timestamp, so it
/// has no `A1 01 21` header): `A1` u32 timestamp, `A2` userId, `A3` module
/// type, `A4` = `01`, `A5` = `01`, `A6` u32 LE size, `A7` u32 LE CRC-32/XZ,
/// `A8` = a window/interval byte whose meaning the doc does not settle.
pub fn module_start_body(
    t: u32,
    user_id: &str,
    module_type: &str,
    size: u32,
    crc: u32,
    a8: u8,
) -> Vec<u8> {
    let uid = user_id.as_bytes();
    let ty = module_type.as_bytes();
    encode_handshake(&[
        Tlv::new(0xA1, t.to_le_bytes()),
        Tlv::new(0xA2, &uid[..uid.len().min(255)]),
        Tlv::new(0xA3, &ty[..ty.len().min(255)]),
        Tlv::new(0xA4, vec![0x01]),
        Tlv::new(0xA5, vec![0x01]),
        Tlv::new(0xA6, size.to_le_bytes()),
        Tlv::new(0xA7, crc.to_le_bytes()),
        Tlv::new(0xA8, vec![a8]),
    ])
    .expect("short values")
}

/// `00 2F` module data (§7.4, Unverified): TLV `A1 02 <u16 LE index>`
/// followed by the raw chunk with no TLV header.
pub fn module_data_body(index: u16, chunk: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + chunk.len());
    out.extend_from_slice(&[0xA1, 0x02]);
    out.extend_from_slice(&index.to_le_bytes());
    out.extend_from_slice(chunk);
    out
}

/// Plaintext length of a module data body with a `chunk`-byte chunk.
pub fn module_data_len(chunk: usize) -> usize {
    4 + chunk
}

// ---------------------------------------------------------------------------
// Replies

/// A small unsigned TLV value: typed (`01 v`, `02 lo hi`, `03 b0..b3`, as
/// A2687 status TLVs are) or, failing that, raw 1, 2 or 4 bytes LE. Which
/// form OTA replies use is unknown, so both are read.
pub fn scalar(v: &[u8]) -> Option<u32> {
    match TypedValue::decode(v) {
        Some(TypedValue::U8(x)) => Some(x.into()),
        Some(TypedValue::U16(x)) => Some(x.into()),
        Some(TypedValue::U32(x)) => Some(x),
        _ => match v {
            [a] => Some((*a).into()),
            [a, b] => Some(u16::from_le_bytes([*a, *b]).into()),
            [a, b, c, d] => Some(u32::from_le_bytes([*a, *b, *c, *d])),
            _ => None,
        },
    }
}

/// A reply split into its leading status byte (§5.2: replies start with
/// one; **Verified** for A2687 settings replies) and its TLVs.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ReplyParts {
    pub status: Option<u8>,
    pub tlvs: Vec<Tlv>,
}

impl ReplyParts {
    pub fn parse(plain: &[u8]) -> Self {
        let start = tlv_start(plain);
        let status = match plain.first() {
            Some(&b) if b < 0xA0 && (plain.len() == 1 || start == Some(1)) => Some(b),
            _ => None,
        };
        let tlvs = start
            .and_then(|s| parse_tlvs(&plain[s..]).ok())
            .unwrap_or_default();
        ReplyParts { status, tlvs }
    }

    pub fn scalar(&self, tag: u8) -> Option<u32> {
        crate::tlv::find(&self.tlvs, tag).and_then(scalar)
    }
}

/// The `08 89` condition-check reply (§7.4, Unverified): `A2` = status,
/// `A3` = condition code, `A4` = reboot time, `A5`/`A6` = Wi-Fi/BLE
/// upgrade times. Units are not given; seconds is a guess.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Conditions {
    /// Leading status byte of the reply.
    pub status: Option<u8>,
    pub state: Option<u32>,
    pub condition: Option<u32>,
    pub reboot_secs: Option<u32>,
    pub wifi_secs: Option<u32>,
    pub ble_secs: Option<u32>,
    pub tlvs: Vec<Tlv>,
}

impl Conditions {
    pub fn parse(plain: &[u8]) -> Self {
        let r = ReplyParts::parse(plain);
        Conditions {
            status: r.status,
            state: r.scalar(0xA2),
            condition: r.scalar(0xA3),
            reboot_secs: r.scalar(0xA4),
            wifi_secs: r.scalar(0xA5),
            ble_secs: r.scalar(0xA6),
            tlvs: r.tlvs,
        }
    }

    /// Whether the charger said it is ready. Strict on purpose: only
    /// `A2` = 1 counts, the "ok" value the A1340's `08 89` uses (§7.5); the
    /// A2687's values are unknown, so anything else stops before any image
    /// byte is sent.
    pub fn verdict(&self) -> Result<(), String> {
        if let Some(s) = self.status.filter(|s| *s != 0) {
            return Err(format!(
                "the charger answered the condition check with status 0x{s:02X} ({})",
                crate::status::BleStatus::from_wire(s)
            ));
        }
        match self.state {
            Some(1) => Ok(()),
            Some(v) => Err(format!(
                "the condition check reported state {v} (condition code {}); only 1 is taken as ready",
                self.condition
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "-".into())
            )),
            None => Err("the condition check reply has no state (A2)".into()),
        }
    }
}

/// An `08 2F` / `08 64` acknowledgement (§7.4, Unverified).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Ack {
    /// Leading status byte (a §4.4 code such as 0x71 CRC error).
    pub status: Option<u8>,
    /// `A0` transfer status: 16 complete, 17 error.
    pub transfer: Option<u32>,
    /// The next packet index the charger wants (cumulative).
    pub next: Option<u32>,
}

impl Ack {
    /// `next_tag` is `A1` for `08 2F` and `A2` for `08 64`.
    pub fn parse(plain: &[u8], next_tag: u8) -> Self {
        let r = ReplyParts::parse(plain);
        Ack {
            status: r.status,
            transfer: r.scalar(0xA0),
            next: r.scalar(next_tag),
        }
    }
}

/// The final-result push (§7.4: `A3` progress %, `A4` result; Unverified).
/// Which result value means success is unknown (the A1340 uses 1, §7.5).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ResultPush {
    pub progress: Option<u32>,
    pub result: Option<u32>,
}

impl ResultPush {
    pub fn parse(plain: &[u8]) -> Self {
        let r = ReplyParts::parse(plain);
        ResultPush {
            progress: r.scalar(0xA3),
            result: r.scalar(0xA4),
        }
    }
}

// ---------------------------------------------------------------------------
// The transfer

/// Tunables. [`OtaConfig::a2687`] gives the doc's values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OtaConfig {
    /// The link's ATT MTU; a write carries at most `att_mtu - 3` bytes. OTA
    /// frames are never fragmented (§5.4 is Unverified), so each must fit.
    pub att_mtu: usize,
    /// Bytes the session cipher adds (the GCM tag).
    pub cipher_overhead: usize,
    pub mcu_chunk: u16,
    pub mcu_interval: Duration,
    /// MCU packets sent before waiting for an `08 64`. The doc says "windows"
    /// without a size; 10 matches the start request's `A3 = 0A` and still
    /// works if the charger acks every packet. Guess.
    pub mcu_window: u16,
    pub module_interval: Duration,
    /// Module packets per window, also sent as `A8` of `00 2E`. Guess (the
    /// A1340's default window is 5, §7.5).
    pub module_window: u8,
    /// How long to wait for the condition-check and start replies.
    pub reply_timeout: Duration,
    /// How long to wait for an ack once a window is out.
    pub ack_timeout: Duration,
    /// Resends of a start request, and rewinds at one position, before
    /// giving up. The A1340 resends its start up to 3 times (§7.5).
    pub max_retries: u8,
    /// How long to wait for the result push after the last ack.
    pub result_timeout: Duration,
}

impl OtaConfig {
    pub fn a2687(att_mtu: usize) -> Self {
        OtaConfig {
            att_mtu,
            cipher_overhead: GCM_TAG_LEN,
            mcu_chunk: DEFAULT_MCU_CHUNK,
            mcu_interval: A2687_MCU_INTERVAL,
            mcu_window: 10,
            module_interval: MODULE_INTERVAL,
            module_window: 5,
            reply_timeout: Duration::from_secs(10),
            ack_timeout: Duration::from_secs(3),
            max_retries: 3,
            result_timeout: Duration::from_secs(60),
        }
    }

    /// Largest plaintext that fits one write once framed and encrypted.
    pub fn max_plain(&self) -> usize {
        self.att_mtu
            .saturating_sub(3 + OVERHEAD + self.cipher_overhead)
    }

    /// Largest module chunk that fits one write.
    pub fn max_module_chunk(&self) -> usize {
        self.max_plain().saturating_sub(module_data_len(0))
    }

    /// Largest MCU chunk that fits one write (and a one-byte TLV length).
    pub fn max_mcu_chunk(&self) -> usize {
        self.max_plain().saturating_sub(mcu_data_len(0)).min(254)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OtaError {
    /// The plan breaks a limit before anything is sent.
    Plan(String),
    /// The charger said it is not ready (`08 89`).
    NotReady(String),
    /// A request went unanswered after every retry.
    NoReply { what: String },
    /// The charger answered a start request with a failure status.
    Refused { what: String, status: u8 },
    /// The charger reported an error during or after a transfer.
    DeviceError { what: String, code: u32 },
    /// No progress at one packet after every retry.
    Stalled { what: String, at: u16, total: u16 },
    /// A reply that makes no sense.
    Protocol(String),
}

impl fmt::Display for OtaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OtaError::Plan(s) => write!(f, "cannot plan the update: {s}"),
            OtaError::NotReady(s) => write!(f, "the charger is not ready: {s}"),
            OtaError::NoReply { what } => write!(f, "no reply to {what}"),
            OtaError::Refused { what, status } => write!(
                f,
                "the charger refused {what} with status 0x{status:02X} ({})",
                crate::status::BleStatus::from_wire(*status)
            ),
            OtaError::DeviceError { what, code } => {
                write!(
                    f,
                    "the charger reported error {code} (0x{code:02X}) during {what}"
                )
            }
            OtaError::Stalled { what, at, total } => write!(
                f,
                "{what} stalled at packet {at} of {total}: no acknowledgement after every retry"
            ),
            OtaError::Protocol(s) => write!(f, "unexpected reply: {s}"),
        }
    }
}

impl std::error::Error for OtaError {}

/// One request to encrypt and write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outgoing {
    pub function: u8,
    pub opcode: u16,
    pub plain: Vec<u8>,
    pub what: Packet,
    /// Minimum gap before the next write (the machine enforces it too).
    pub pace: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Packet {
    Conditions,
    Start { image: usize },
    Data { image: usize, index: u16 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Write this now, then poll again.
    Send(Outgoing),
    /// Listen until `until`, pass every frame to [`Transfer::on_frame`], and
    /// poll again after each frame or at `until`.
    Wait {
        until: Duration,
    },
    Finished(Outcome),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Every packet was acknowledged. `result` is the result push, if one
    /// came. Success is only proven by the version the charger reports after
    /// it reboots.
    Transferred {
        conditions: Conditions,
        result: Option<ResultPush>,
    },
    Failed(OtaError),
    /// [`Transfer::abort`] was called.
    Aborted,
}

/// Things worth telling the user, drained with [`Transfer::take_events`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Conditions(Conditions),
    StartAccepted {
        image: usize,
        chunk: usize,
        packets: u16,
    },
    Acked {
        image: usize,
        next: u16,
        total: u16,
    },
    /// An ack older than one already seen; ignored.
    StaleAck {
        image: usize,
        next: u32,
    },
    /// Sending again from `from`.
    Rewind {
        image: usize,
        from: u16,
        reason: &'static str,
    },
    ImageDone {
        image: usize,
    },
    DevicePush(ResultPush),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DataState {
    chunk: usize,
    total: u16,
    /// Packets the charger confirmed (its "next index").
    acked: u16,
    /// Next packet to send.
    next: u16,
    /// Highest index sent so far, plus one.
    high: u16,
    next_send_at: Duration,
    ack_deadline: Option<Duration>,
    retries: u8,
    /// Set after a rewind to `acked`, so that duplicates of the same ack
    /// (from packets already in flight) do not rewind again.
    rewound: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Stage {
    Conditions {
        deadline: Option<Duration>,
        tries: u8,
    },
    Start {
        image: usize,
        deadline: Option<Duration>,
        tries: u8,
    },
    Data {
        image: usize,
        d: DataState,
    },
    Result {
        deadline: Duration,
    },
    Done(Outcome),
}

/// Progress for display.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Progress {
    /// Index into [`Transfer::images`] of the image being sent.
    pub image: usize,
    pub acked: u16,
    pub total: u16,
    /// Whether any image byte (start or data request) has been written.
    pub started: bool,
}

/// The device side of the update, driven by [`Transfer::poll`].
#[derive(Debug)]
pub struct Transfer {
    images: Vec<VerifiedImage>,
    cfg: OtaConfig,
    user_id: String,
    unix_base: u32,
    stage: Stage,
    conditions: Conditions,
    events: Vec<Event>,
    started: bool,
    last_progress: Progress,
}

/// Split `len` bytes into `chunk`-byte packets.
fn packet_count(len: usize, chunk: usize) -> usize {
    len.div_ceil(chunk)
}

impl Transfer {
    /// `images`: at most one module and at most one MCU image; the module
    /// goes first (§7.4). `user_id` is the account ID (module start `A2`).
    /// `unix_base` is the Unix time at `now = 0`, for the timestamps in the
    /// bodies.
    pub fn new(
        mut images: Vec<VerifiedImage>,
        user_id: &str,
        unix_base: u32,
        cfg: OtaConfig,
    ) -> Result<Self, OtaError> {
        let modules = images
            .iter()
            .filter(|i| matches!(i.kind, ImageKind::Module { .. }))
            .count();
        if images.is_empty() {
            return Err(OtaError::Plan("no image to send".into()));
        }
        if modules > 1 || images.len() - modules > 1 {
            return Err(OtaError::Plan(
                "at most one module and one MCU image per update".into(),
            ));
        }
        images.sort_by_key(|i| matches!(i.kind, ImageKind::Mcu));
        for img in &images {
            if u32::try_from(img.len()).is_err() {
                return Err(OtaError::Plan(format!("{} is too large", img.kind)));
            }
            if let ImageKind::Mcu = img.kind {
                let chunk = usize::from(cfg.mcu_chunk);
                if chunk == 0 || chunk > cfg.max_mcu_chunk() {
                    return Err(OtaError::Plan(format!(
                        "an MCU chunk of {chunk} bytes does not fit one write at ATT MTU {} (at most {})",
                        cfg.att_mtu,
                        cfg.max_mcu_chunk()
                    )));
                }
                if packet_count(img.len(), chunk) > usize::from(u16::MAX) {
                    return Err(OtaError::Plan(format!(
                        "{} needs more than 65535 packets of {chunk} bytes",
                        img.kind
                    )));
                }
            }
        }
        if cfg.max_module_chunk() == 0 || cfg.mcu_window == 0 || cfg.module_window == 0 {
            return Err(OtaError::Plan("MTU or window too small".into()));
        }
        Ok(Transfer {
            images,
            cfg,
            user_id: user_id.to_string(),
            unix_base,
            stage: Stage::Conditions {
                deadline: None,
                tries: 0,
            },
            conditions: Conditions::default(),
            events: Vec::new(),
            started: false,
            last_progress: Progress::default(),
        })
    }

    /// The images in transfer order.
    pub fn images(&self) -> &[VerifiedImage] {
        &self.images
    }

    pub fn config(&self) -> &OtaConfig {
        &self.cfg
    }

    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    pub fn progress(&self) -> Progress {
        match &self.stage {
            Stage::Data { image, d } => Progress {
                image: *image,
                acked: d.acked,
                total: d.total,
                started: self.started,
            },
            _ => Progress {
                started: self.started,
                ..self.last_progress
            },
        }
    }

    pub fn is_finished(&self) -> bool {
        matches!(self.stage, Stage::Done(_))
    }

    /// Stop now. There is no documented abort command, so nothing is sent;
    /// the next [`Transfer::poll`] returns [`Outcome::Aborted`].
    pub fn abort(&mut self) {
        if !self.is_finished() {
            self.finish(Outcome::Aborted);
        }
    }

    fn finish(&mut self, o: Outcome) {
        self.last_progress = self.progress();
        self.stage = Stage::Done(o);
    }

    fn fail(&mut self, e: OtaError) {
        self.finish(Outcome::Failed(e));
    }

    fn ts(&self, now: Duration) -> u32 {
        self.unix_base.wrapping_add(now.as_secs() as u32)
    }

    fn what(&self, image: usize) -> String {
        format!("the {}", self.images[image].kind)
    }

    fn start_request(&self, image: usize, now: Duration) -> Outgoing {
        let img = &self.images[image];
        let (opcode, plain) = match &img.kind {
            ImageKind::Mcu => {
                let chunk = usize::from(self.cfg.mcu_chunk);
                (
                    MCU_START,
                    mcu_start_body(
                        img.len() as u32,
                        self.cfg.mcu_chunk,
                        packet_count(img.len(), chunk) as u16,
                        self.ts(now),
                    ),
                )
            }
            ImageKind::Module { module_type } => (
                MODULE_START,
                module_start_body(
                    self.ts(now),
                    &self.user_id,
                    module_type,
                    img.len() as u32,
                    img.crc32,
                    self.cfg.module_window,
                ),
            ),
        };
        Outgoing {
            function: FUNCTION_OTA,
            opcode,
            plain,
            what: Packet::Start { image },
            pace: Duration::ZERO,
        }
    }

    /// What to do next at time `now`.
    pub fn poll(&mut self, now: Duration) -> Action {
        // Every branch either returns or changes the stage, so this ends.
        loop {
            match self.stage.clone() {
                Stage::Done(o) => return Action::Finished(o),
                Stage::Conditions { deadline, tries } => match deadline {
                    Some(d) if now < d => return Action::Wait { until: d },
                    Some(_) if tries > self.cfg.max_retries => {
                        self.fail(OtaError::NoReply {
                            what: "the condition check (00 89)".into(),
                        });
                    }
                    _ => {
                        self.stage = Stage::Conditions {
                            deadline: Some(now + self.cfg.reply_timeout),
                            tries: tries + 1,
                        };
                        return Action::Send(Outgoing {
                            function: FUNCTION_OTA,
                            opcode: CHECK_CONDITIONS,
                            plain: conditions_body(self.ts(now)),
                            what: Packet::Conditions,
                            pace: Duration::ZERO,
                        });
                    }
                },
                Stage::Start {
                    image,
                    deadline,
                    tries,
                } => match deadline {
                    Some(d) if now < d => return Action::Wait { until: d },
                    Some(_) if tries > self.cfg.max_retries => {
                        let what = format!("the start of {}", self.what(image));
                        self.fail(OtaError::NoReply { what });
                    }
                    _ => {
                        self.stage = Stage::Start {
                            image,
                            deadline: Some(now + self.cfg.reply_timeout),
                            tries: tries + 1,
                        };
                        self.started = true;
                        return Action::Send(self.start_request(image, now));
                    }
                },
                Stage::Data { image, mut d } => {
                    let window = match self.images[image].kind {
                        ImageKind::Mcu => self.cfg.mcu_window,
                        ImageKind::Module { .. } => u16::from(self.cfg.module_window),
                    };
                    let can_send = d.next < d.total && d.next - d.acked < window;
                    if can_send {
                        if now < d.next_send_at {
                            let until = match d.ack_deadline {
                                Some(a) => a.min(d.next_send_at),
                                None => d.next_send_at,
                            };
                            if now < until {
                                return Action::Wait { until };
                            }
                        } else {
                            return Action::Send(self.data_packet(image, &mut d, now));
                        }
                    }
                    // Waiting for an acknowledgement.
                    let deadline = *d.ack_deadline.get_or_insert(now + self.cfg.ack_timeout);
                    if now < deadline {
                        self.stage = Stage::Data { image, d };
                        return Action::Wait { until: deadline };
                    }
                    self.rewind(image, d, now, "no acknowledgement in time");
                }
                Stage::Result { deadline } => {
                    if now < deadline {
                        return Action::Wait { until: deadline };
                    }
                    let conditions = self.conditions.clone();
                    self.finish(Outcome::Transferred {
                        conditions,
                        result: None,
                    });
                }
            }
        }
    }

    fn data_packet(&mut self, image: usize, d: &mut DataState, now: Duration) -> Outgoing {
        let img = &self.images[image];
        let index = d.next;
        let start = usize::from(index) * d.chunk;
        let end = (start + d.chunk).min(img.len());
        let chunk = &img.bytes[start..end];
        let (opcode, plain, pace) = match img.kind {
            ImageKind::Mcu => (
                MCU_DATA,
                mcu_data_body(index, chunk, self.ts(now)),
                self.cfg.mcu_interval,
            ),
            ImageKind::Module { .. } => (
                MODULE_DATA,
                module_data_body(index, chunk),
                self.cfg.module_interval,
            ),
        };
        d.next += 1;
        d.high = d.high.max(d.next);
        d.next_send_at = now + pace;
        self.stage = Stage::Data {
            image,
            d: d.clone(),
        };
        Outgoing {
            function: FUNCTION_OTA,
            opcode,
            plain,
            what: Packet::Data { image, index },
            pace,
        }
    }

    /// Send again from the last acknowledged packet, or give up.
    fn rewind(&mut self, image: usize, mut d: DataState, now: Duration, reason: &'static str) {
        d.retries += 1;
        if d.retries > self.cfg.max_retries {
            let what = self.what(image);
            self.fail(OtaError::Stalled {
                what,
                at: d.acked,
                total: d.total,
            });
            return;
        }
        d.next = d.acked;
        d.ack_deadline = None;
        d.rewound = true;
        d.next_send_at = d.next_send_at.max(now);
        self.events.push(Event::Rewind {
            image,
            from: d.acked,
            reason,
        });
        self.stage = Stage::Data { image, d };
    }

    /// Hand over one decrypted frame from the charger. Frames that are not
    /// part of the update (status pushes and the like) are ignored.
    pub fn on_frame(&mut self, now: Duration, frame: &Frame, plain: &[u8]) {
        let base = frame.base_opcode();
        let reply = frame.is_response();
        match self.stage.clone() {
            Stage::Done(_) => {}
            Stage::Conditions { .. } if reply && base == CHECK_CONDITIONS => {
                let c = Conditions::parse(plain);
                self.events.push(Event::Conditions(c.clone()));
                let verdict = c.verdict();
                self.conditions = c;
                match verdict {
                    Ok(()) => {
                        self.stage = Stage::Start {
                            image: 0,
                            deadline: None,
                            tries: 0,
                        }
                    }
                    Err(e) => self.fail(OtaError::NotReady(e)),
                }
            }
            Stage::Start { image, .. } if reply && base == self.start_opcode(image) => {
                self.on_start_reply(image, now, plain)
            }
            Stage::Data { image, d } if reply && base == self.data_opcode(image) => {
                self.on_ack(image, d, now, plain)
            }
            Stage::Data { .. } | Stage::Result { .. }
                if !reply && RESULT_PUSHES.contains(&base) =>
            {
                let p = ResultPush::parse(plain);
                self.events.push(Event::DevicePush(p.clone()));
                if let Stage::Result { .. } = self.stage {
                    if p.result.is_some() {
                        let conditions = self.conditions.clone();
                        self.finish(Outcome::Transferred {
                            conditions,
                            result: Some(p),
                        });
                    } else {
                        // Still installing: give it the full time again.
                        self.stage = Stage::Result {
                            deadline: now + self.cfg.result_timeout,
                        };
                    }
                }
            }
            _ => {}
        }
    }

    fn start_opcode(&self, image: usize) -> u16 {
        match self.images[image].kind {
            ImageKind::Mcu => MCU_START,
            ImageKind::Module { .. } => MODULE_START,
        }
    }

    fn data_opcode(&self, image: usize) -> u16 {
        match self.images[image].kind {
            ImageKind::Mcu => MCU_DATA,
            ImageKind::Module { .. } => MODULE_DATA,
        }
    }

    fn on_start_reply(&mut self, image: usize, now: Duration, plain: &[u8]) {
        let r = ReplyParts::parse(plain);
        let what = format!("the start of {}", self.what(image));
        if let Some(s) = r.status.filter(|s| *s != 0) {
            self.fail(OtaError::Refused { what, status: s });
            return;
        }
        let img = &self.images[image];
        let chunk = match img.kind {
            ImageKind::Mcu => usize::from(self.cfg.mcu_chunk),
            // `08 2E`: A1 = chunk size, chosen by the charger (§7.4).
            ImageKind::Module { .. } => match r.scalar(0xA1) {
                Some(c) if c > 0 && (c as usize) <= self.cfg.max_module_chunk() => c as usize,
                Some(c) => {
                    self.fail(OtaError::Protocol(format!(
                        "the charger asked for {c}-byte module chunks; at most {} fit one write \
                         (fragmented OTA frames are not supported)",
                        self.cfg.max_module_chunk()
                    )));
                    return;
                }
                None => {
                    self.fail(OtaError::Protocol(
                        "the module start reply (08 2E) has no chunk size (A1)".into(),
                    ));
                    return;
                }
            },
        };
        let packets = packet_count(img.len(), chunk);
        let Ok(total) = u16::try_from(packets) else {
            self.fail(OtaError::Protocol(format!(
                "{chunk}-byte chunks need {packets} packets, more than a u16 index holds"
            )));
            return;
        };
        self.events.push(Event::StartAccepted {
            image,
            chunk,
            packets: total,
        });
        self.stage = Stage::Data {
            image,
            d: DataState {
                chunk,
                total,
                acked: 0,
                next: 0,
                high: 0,
                next_send_at: now,
                ack_deadline: None,
                retries: 0,
                rewound: false,
            },
        };
    }

    fn on_ack(&mut self, image: usize, mut d: DataState, now: Duration, plain: &[u8]) {
        let next_tag = match self.images[image].kind {
            ImageKind::Mcu => 0xA2,
            ImageKind::Module { .. } => 0xA1,
        };
        let ack = Ack::parse(plain, next_tag);
        let what = self.what(image);
        if let Some(s) = ack.status.filter(|s| *s != 0) {
            self.fail(OtaError::DeviceError {
                what,
                code: s.into(),
            });
            return;
        }
        match ack.transfer {
            None | Some(0) => {}
            Some(TRANSFER_COMPLETE) => {
                if d.high < d.total {
                    self.fail(OtaError::Protocol(format!(
                        "the charger reported {what} complete after {} of {} packets",
                        d.high, d.total
                    )));
                    return;
                }
                d.acked = d.total;
                d.next = d.total;
                return self.image_done(image, d, now);
            }
            Some(code) => {
                self.fail(OtaError::DeviceError { what, code });
                return;
            }
        }
        let Some(n) = ack.next else {
            // Neither an index nor a status: nothing to act on.
            self.stage = Stage::Data { image, d };
            return;
        };
        if n > u32::from(d.high) {
            self.fail(OtaError::Protocol(format!(
                "the charger acknowledged {n} packets of {what}, but only {} were sent",
                d.high
            )));
            return;
        }
        let n = n as u16;
        if n > d.acked {
            d.acked = n;
            d.next = d.next.max(n);
            d.retries = 0;
            d.rewound = false;
            d.ack_deadline = None;
            self.events.push(Event::Acked {
                image,
                next: n,
                total: d.total,
            });
            if d.acked == d.total {
                return self.image_done(image, d, now);
            }
            self.stage = Stage::Data { image, d };
        } else if n == d.acked && d.next > d.acked && !d.rewound {
            // The charger repeats its position while later packets are out:
            // it lost one. Go back now instead of waiting for the timeout.
            self.rewind(
                image,
                d,
                now,
                "the charger repeated its last acknowledgement",
            );
        } else {
            self.events.push(Event::StaleAck {
                image,
                next: n.into(),
            });
            self.stage = Stage::Data { image, d };
        }
    }

    fn image_done(&mut self, image: usize, d: DataState, now: Duration) {
        self.events.push(Event::ImageDone { image });
        self.last_progress = Progress {
            image,
            acked: d.acked,
            total: d.total,
            started: true,
        };
        if image + 1 < self.images.len() {
            self.stage = Stage::Start {
                image: image + 1,
                deadline: None,
                tries: 0,
            };
        } else {
            self.stage = Stage::Result {
                deadline: now + self.cfg.result_timeout,
            };
        }
    }
}

/// What the transfer of one image will look like, for a dry run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImagePlan {
    pub kind: ImageKind,
    pub size: usize,
    pub md5: String,
    pub crc32: u32,
    pub chunk: usize,
    /// False when the charger picks the chunk size (module image): `chunk`
    /// is then the largest that fits one write, an assumption.
    pub chunk_known: bool,
    pub packets: usize,
    pub interval: Duration,
    /// Time spent on pacing alone; acks and the reboot come on top.
    pub min_time: Duration,
}

/// Plan every image with `cfg` without sending anything. Fails exactly when
/// [`Transfer::new`] would.
pub fn plan(images: &[VerifiedImage], cfg: &OtaConfig) -> Result<Vec<ImagePlan>, OtaError> {
    let t = Transfer::new(images.to_vec(), "", 0, cfg.clone())?;
    Ok(t.images
        .iter()
        .map(|img| {
            let (chunk, chunk_known, interval) = match img.kind {
                ImageKind::Mcu => (usize::from(cfg.mcu_chunk), true, cfg.mcu_interval),
                ImageKind::Module { .. } => (cfg.max_module_chunk(), false, cfg.module_interval),
            };
            let packets = packet_count(img.len(), chunk);
            ImagePlan {
                kind: img.kind.clone(),
                size: img.len(),
                md5: img.md5.clone(),
                crc32: img.crc32,
                chunk,
                chunk_known,
                packets,
                interval,
                min_time: interval * packets as u32,
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{Cipher, GcmLayout};
    use crate::tlv::find;
    use std::collections::VecDeque;

    const UID: &str = "a6dca82e8b11f1671352becfa2c20b1085f47671";

    fn image(len: usize, seed: u8) -> Vec<u8> {
        (0..len)
            .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
            .collect()
    }

    fn verified(kind: ImageKind, bytes: Vec<u8>) -> VerifiedImage {
        let md5 = md5_hex(&bytes);
        let n = bytes.len() as u64;
        VerifiedImage::verify(kind, bytes, &md5, n).unwrap()
    }

    fn module() -> ImageKind {
        ImageKind::Module {
            module_type: "A2687_module".into(),
        }
    }

    fn h(s: &str) -> Vec<u8> {
        hex::decode(s.replace(' ', "")).unwrap()
    }

    // -- integrity --------------------------------------------------------

    #[test]
    fn crc32_xz_check_value() {
        // The catalogue check value of CRC-32/XZ (and CRC-32/ISO-HDLC).
        assert_eq!(crc32_xz(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32_xz(b""), 0);
    }

    #[test]
    fn verified_image_checks_size_and_md5() {
        let bytes = b"firmware".to_vec();
        let md5 = md5_hex(&bytes);
        assert_eq!(md5, "74b5b5e9570efc5c0553bb327cd41940");
        let ok = VerifiedImage::verify(ImageKind::Mcu, bytes.clone(), &md5.to_uppercase(), 8);
        assert_eq!(ok.as_ref().unwrap().len(), 8);
        assert_eq!(ok.unwrap().crc32(), crc32_xz(b"firmware"));
        assert!(matches!(
            VerifiedImage::verify(ImageKind::Mcu, bytes.clone(), &md5, 9),
            Err(ImageError::SizeMismatch {
                expected: 9,
                actual: 8
            })
        ));
        let mut bad = bytes.clone();
        bad[0] ^= 1;
        assert!(matches!(
            VerifiedImage::verify(ImageKind::Mcu, bad, &md5, 8),
            Err(ImageError::Md5Mismatch { .. })
        ));
        assert!(matches!(
            VerifiedImage::verify(ImageKind::Mcu, bytes, "xyz", 8),
            Err(ImageError::BadMd5(_))
        ));
        assert_eq!(
            VerifiedImage::verify(ImageKind::Mcu, vec![], &md5_hex(&[]), 0),
            Err(ImageError::Empty)
        );
    }

    // -- bodies -----------------------------------------------------------

    #[test]
    fn request_bodies() {
        assert_eq!(conditions_body(1), h("a10121 fe0401000000"));
        assert_eq!(
            mcu_start_body(0x0003_0000, 120, 1639, 1),
            h("a10121 a20503 00000300 a302010a a40302 7800 a50302 6706 fe0401000000")
        );
        assert_eq!(
            mcu_data_body(0x0102, &[9, 8, 7], 1),
            h("a10121 a203020201 a30404090807 fe0401000000")
        );
        assert_eq!(mcu_data_body(0, &[0; 120], 0).len(), mcu_data_len(120));
        let m = module_start_body(1, "ab", "M", 0x100, 0xDEAD_BEEF, 5);
        assert_eq!(
            m,
            h("a10401000000 a2026162 a3014d a40101 a50101 a60400010000 a704efbeadde a80105")
        );
        assert_eq!(module_data_body(0x0201, &[1, 2]), h("a1020102 0102"));
        assert_eq!(module_data_body(3, &[0; 50]).len(), module_data_len(50));
    }

    #[test]
    fn reply_parsing() {
        // Typed TLVs behind a status byte.
        let c = Conditions::parse(&h("00 a20201 01 a30201 00 a4030278 00"));
        assert_eq!(c.status, Some(0));
        assert_eq!(c.state, Some(1));
        assert_eq!(c.reboot_secs, Some(120));
        assert!(c.verdict().is_ok());
        // Raw values, no status byte.
        let c = Conditions::parse(&h("a20102 a30115"));
        assert_eq!(
            (c.status, c.state, c.condition),
            (None, Some(2), Some(0x15))
        );
        assert!(c.verdict().unwrap_err().contains("state 2"));
        assert!(Conditions::parse(&h("06"))
            .verdict()
            .unwrap_err()
            .contains("0x06"));
        assert!(Conditions::parse(&h("00 a30100")).verdict().is_err());
        let a = Ack::parse(&h("00 a203020a00"), 0xA2);
        assert_eq!((a.status, a.transfer, a.next), (Some(0), None, Some(10)));
        let a = Ack::parse(&h("a00110"), 0xA1);
        assert_eq!(a.transfer, Some(16));
        let a = Ack::parse(&h("71"), 0xA2);
        assert_eq!(a.status, Some(0x71));
        let p = ResultPush::parse(&h("a3020164 a4020101"));
        assert_eq!((p.progress, p.result), (Some(100), Some(1)));
    }

    #[test]
    fn config_limits() {
        let c = OtaConfig::a2687(295);
        assert_eq!(c.max_plain(), 295 - 3 - 10 - 16);
        assert_eq!(c.max_mcu_chunk(), 249);
        assert_eq!(c.max_module_chunk(), 262);
        // At the default 23-byte MTU nothing fits.
        let img = verified(ImageKind::Mcu, image(1000, 1));
        assert!(matches!(
            Transfer::new(vec![img.clone()], UID, 0, OtaConfig::a2687(23)),
            Err(OtaError::Plan(_))
        ));
        assert!(Transfer::new(vec![], UID, 0, OtaConfig::a2687(295)).is_err());
        assert!(Transfer::new(vec![img.clone(), img], UID, 0, OtaConfig::a2687(295)).is_err());
    }

    #[test]
    fn plan_estimates() {
        let imgs = vec![
            verified(ImageKind::Mcu, image(196_608, 1)),
            verified(module(), image(10_000, 2)),
        ];
        let p = plan(&imgs, &OtaConfig::a2687(295)).unwrap();
        assert!(matches!(p[0].kind, ImageKind::Module { .. }));
        assert!(!p[0].chunk_known);
        assert_eq!(p[0].packets, 10_000usize.div_ceil(262));
        assert_eq!(p[1].packets, 1639);
        assert_eq!(p[1].min_time, Duration::from_millis(1639 * 120));
        assert_eq!(p[1].crc32, crc32_xz(imgs[0].bytes()));
    }

    // -- a fake charger -----------------------------------------------------

    /// What the fake charger should get wrong.
    #[derive(Default, Clone)]
    struct Faults {
        /// `08 89` A2 value (1 = ready).
        conditions_state: Option<u8>,
        /// Never answer start requests.
        silent_start: bool,
        /// Never acknowledge data.
        silent_data: bool,
        /// Answer this MCU packet index with this leading status byte.
        error_at: Option<(u16, u8)>,
        /// After acknowledging this count, also send an older ack (late).
        stale_ack_after: Option<u16>,
        /// Ack every n packets (and on the last one).
        ack_every: u16,
        /// Answer the module start with this chunk size.
        module_chunk: u16,
    }

    /// The device side of §7.4, written from the doc independently of the
    /// state machine: it parses our bodies with the generic TLV parser and
    /// keeps what it receives.
    struct FakeCharger {
        f: Faults,
        mcu_size: usize,
        mcu_chunk: usize,
        mcu_count: u16,
        mcu: Vec<u8>,
        mcu_next: u16,
        module_size: usize,
        module_crc: u32,
        module_window: u16,
        module: Vec<u8>,
        module_next: u16,
        module_type: String,
        user: String,
        /// Replies as `(opcode with flags, plain)`.
        out: Vec<(u16, Vec<u8>)>,
        /// Late frames: delivered after this many further requests.
        late: Vec<(usize, u16, Vec<u8>)>,
        starts_seen: usize,
    }

    fn typed(tlvs: &[Tlv], tag: u8) -> u32 {
        scalar(find(tlvs, tag).unwrap_or_else(|| panic!("tag {tag:02X} missing"))).unwrap()
    }

    impl FakeCharger {
        fn new(f: Faults) -> Self {
            FakeCharger {
                f,
                mcu_size: 0,
                mcu_chunk: 0,
                mcu_count: 0,
                mcu: Vec::new(),
                mcu_next: 0,
                module_size: 0,
                module_crc: 0,
                module_window: 0,
                module: Vec::new(),
                module_next: 0,
                module_type: String::new(),
                user: String::new(),
                out: Vec::new(),
                late: Vec::new(),
                starts_seen: 0,
            }
        }

        fn reply(&mut self, op: u16, plain: Vec<u8>) {
            self.out.push((op | 0x0800, plain));
        }

        fn handle(&mut self, op: u16, plain: &[u8]) {
            // Late frames whose time has come.
            for l in &mut self.late {
                l.0 = l.0.saturating_sub(1);
            }
            let (due, keep): (Vec<_>, Vec<_>) = self.late.drain(..).partition(|l| l.0 == 0);
            self.late = keep;
            for (_, o, p) in due {
                self.out.push((o, p));
            }
            match op {
                CHECK_CONDITIONS => {
                    assert_eq!(plain[..3], [0xA1, 0x01, 0x21]);
                    let state = self.f.conditions_state.unwrap_or(1);
                    self.reply(
                        op,
                        vec![0x00, 0xA2, 2, 1, state, 0xA3, 2, 1, 0, 0xA4, 3, 2, 30, 0],
                    );
                }
                MCU_START => {
                    self.starts_seen += 1;
                    if self.f.silent_start {
                        return;
                    }
                    let t = parse_tlvs(plain).unwrap();
                    assert_eq!(find(&t, 0xA1), Some(&[0x21][..]));
                    self.mcu_size = typed(&t, 0xA2) as usize;
                    assert_eq!(typed(&t, 0xA3), 0x0A);
                    self.mcu_chunk = typed(&t, 0xA4) as usize;
                    self.mcu_count = typed(&t, 0xA5) as u16;
                    assert_eq!(
                        usize::from(self.mcu_count),
                        self.mcu_size.div_ceil(self.mcu_chunk)
                    );
                    self.mcu.clear();
                    self.mcu_next = 0;
                    self.reply(op, vec![0x00]);
                }
                MCU_DATA => {
                    let t = parse_tlvs(plain).unwrap();
                    let index = typed(&t, 0xA2) as u16;
                    let chunk = &find(&t, 0xA3).unwrap()[1..];
                    if let Some((at, code)) = self.f.error_at {
                        if index == at {
                            self.reply(op, vec![code]);
                            return;
                        }
                    }
                    let fresh = index == self.mcu_next;
                    if fresh {
                        assert!(chunk.len() <= self.mcu_chunk);
                        self.mcu.extend_from_slice(chunk);
                        self.mcu_next += 1;
                    }
                    if self.f.silent_data {
                        return;
                    }
                    let n = self.mcu_next;
                    let every = self.f.ack_every.max(1);
                    if !fresh || n.is_multiple_of(every) || n == self.mcu_count {
                        let mut p = vec![0x00, 0xA2, 3, 2];
                        p.extend_from_slice(&n.to_le_bytes());
                        self.reply(op, p);
                        if fresh && Some(n) == self.f.stale_ack_after {
                            let mut old = vec![0x00, 0xA2, 3, 2];
                            old.extend_from_slice(&(n - every).to_le_bytes());
                            self.late.push((3, op | 0x0800, old));
                        }
                    }
                    if fresh && n == self.mcu_count {
                        assert_eq!(self.mcu.len(), self.mcu_size);
                        // Installing, then the result.
                        self.out.push((0x0406, vec![0xA3, 2, 1, 50]));
                        self.out
                            .push((0x0406, vec![0xA3, 2, 1, 100, 0xA4, 2, 1, 1]));
                    }
                }
                MODULE_START => {
                    self.starts_seen += 1;
                    let t = parse_tlvs(plain).unwrap();
                    assert_eq!(find(&t, 0xA1).unwrap().len(), 4);
                    self.user = String::from_utf8(find(&t, 0xA2).unwrap().to_vec()).unwrap();
                    self.module_type = String::from_utf8(find(&t, 0xA3).unwrap().to_vec()).unwrap();
                    assert_eq!(find(&t, 0xA4), Some(&[1][..]));
                    assert_eq!(find(&t, 0xA5), Some(&[1][..]));
                    self.module_size = typed(&t, 0xA6) as usize;
                    self.module_crc = typed(&t, 0xA7);
                    self.module_window = typed(&t, 0xA8) as u16;
                    self.module.clear();
                    self.module_next = 0;
                    let mut p = vec![0x00, 0xA1, 3, 2];
                    p.extend_from_slice(&self.f.module_chunk.to_le_bytes());
                    self.reply(op, p);
                }
                MODULE_DATA => {
                    assert_eq!(plain[..2], [0xA1, 0x02]);
                    let index = u16::from_le_bytes([plain[2], plain[3]]);
                    let chunk = &plain[4..];
                    let fresh = index == self.module_next;
                    if fresh {
                        self.module.extend_from_slice(chunk);
                        self.module_next += 1;
                    }
                    let count = self.module_size.div_ceil(usize::from(self.f.module_chunk)) as u16;
                    let n = self.module_next;
                    if fresh && n == count {
                        let status = if crc32_xz(&self.module) == self.module_crc {
                            16
                        } else {
                            17
                        };
                        self.reply(op, vec![0xA0, 2, 1, status]);
                    } else if !fresh || n.is_multiple_of(self.module_window) {
                        let mut p = vec![0xA1, 3, 2];
                        p.extend_from_slice(&n.to_le_bytes());
                        self.reply(op, p);
                    }
                }
                other => panic!("the charger got an unknown request {other:04X}"),
            }
        }
    }

    /// Drives a transfer against the fake charger on a virtual clock, through
    /// real framing and GCM, with a 1 Hz status push alongside.
    struct Harness {
        t: Transfer,
        dev: FakeCharger,
        cipher: Cipher,
        now: Duration,
        /// `(delivery time, raw frame)`.
        inbox: VecDeque<(Duration, Vec<u8>)>,
        sent: Vec<(Duration, Packet)>,
        next_push: Duration,
        /// Flip a ciphertext byte of this MCU packet's first transmission
        /// (the charger's GCM check then drops it).
        corrupt_wire: Option<u16>,
        /// Flip a plaintext byte of this module packet (survives GCM).
        corrupt_plain: Option<u16>,
        abort_after_data: Option<usize>,
        latency: Duration,
    }

    impl Harness {
        fn new(images: Vec<VerifiedImage>, f: Faults) -> Self {
            Harness {
                t: Transfer::new(images, UID, 1_700_000_000, OtaConfig::a2687(295)).unwrap(),
                dev: FakeCharger::new(f),
                cipher: Cipher::gcm_from_shared(&[7; 32], GcmLayout::NonceAad),
                now: Duration::ZERO,
                inbox: VecDeque::new(),
                sent: Vec::new(),
                next_push: Duration::from_millis(500),
                corrupt_wire: None,
                corrupt_plain: None,
                abort_after_data: None,
                latency: Duration::from_millis(15),
            }
        }

        fn data_sent(&self) -> usize {
            self.sent
                .iter()
                .filter(|(_, p)| matches!(p, Packet::Data { .. }))
                .count()
        }

        fn deliver_from_device(&mut self) {
            for (op, plain) in self.dev.out.drain(..) {
                let f = Frame {
                    b4: 3,
                    b5: 1,
                    function_type: 0x11,
                    opcode: [((op >> 8) as u8) | 0x40, op as u8],
                    payload: self.cipher.encrypt(&plain),
                };
                self.inbox.push_back((self.now + self.latency, f.encode()));
            }
        }

        fn run(&mut self) -> Outcome {
            for _ in 0..2_000_000 {
                match self.t.poll(self.now) {
                    Action::Send(o) => {
                        assert_eq!(o.function, 0x0F);
                        if let Packet::Data { .. } = o.what {
                            if Some(self.data_sent()) == self.abort_after_data {
                                self.t.abort();
                                continue;
                            }
                        }
                        self.sent.push((self.now, o.what));
                        let mut plain = o.plain.clone();
                        if let Packet::Data { index, .. } = o.what {
                            if o.opcode == MODULE_DATA && self.corrupt_plain == Some(index) {
                                plain[10] ^= 0xFF;
                            }
                        }
                        let mut frame =
                            Frame::request(o.function, o.opcode, self.cipher.encrypt(&plain), true);
                        let raw_len = frame.encode().len();
                        assert!(raw_len <= 295 - 3, "{raw_len}-byte write");
                        if let Packet::Data { index, .. } = o.what {
                            if o.opcode == MCU_DATA && self.corrupt_wire == Some(index) {
                                frame.payload[20] ^= 0x01;
                                self.corrupt_wire = None;
                            }
                        }
                        // The charger's side: parse, authenticate, handle.
                        let wire = Frame::parse(&frame.encode()).unwrap();
                        if let Ok(p) = self.cipher.decrypt(&wire.payload) {
                            self.dev.handle(wire.base_opcode(), &p);
                        }
                        self.deliver_from_device();
                    }
                    Action::Wait { until } => {
                        assert!(until > self.now, "wait into the past");
                        let frame_at = self.inbox.front().map(|f| f.0);
                        match frame_at {
                            Some(at) if at <= until && at <= self.next_push => {
                                let (at, raw) = self.inbox.pop_front().unwrap();
                                self.now = self.now.max(at);
                                let f = Frame::parse(&raw).unwrap();
                                let plain = self.cipher.decrypt(&f.payload).unwrap();
                                self.t.on_frame(self.now, &f, &plain);
                            }
                            _ if self.next_push <= until => {
                                self.now = self.now.max(self.next_push);
                                self.next_push += Duration::from_secs(1);
                                let push = Frame::request(
                                    0x11,
                                    0x0300,
                                    vec![0xA2, 3, 2, 0x4A, 0x06],
                                    false,
                                );
                                self.t.on_frame(self.now, &push, &push.payload.clone());
                            }
                            _ => self.now = until,
                        }
                    }
                    Action::Finished(o) => return o,
                }
            }
            panic!("the transfer never finished");
        }
    }

    fn mcu_only(len: usize) -> Vec<VerifiedImage> {
        vec![verified(ImageKind::Mcu, image(len, 3))]
    }

    fn transferred(o: &Outcome) -> bool {
        matches!(o, Outcome::Transferred { .. })
    }

    #[test]
    fn full_update_module_then_mcu() {
        let mcu = image(5_000, 1);
        let modimg = image(3_000, 2);
        let mut hns = Harness::new(
            vec![
                verified(ImageKind::Mcu, mcu.clone()),
                verified(module(), modimg.clone()),
            ],
            Faults {
                ack_every: 10,
                module_chunk: 200,
                ..Default::default()
            },
        );
        let o = hns.run();
        match &o {
            Outcome::Transferred { conditions, result } => {
                assert_eq!(conditions.reboot_secs, Some(30));
                assert_eq!(result.as_ref().unwrap().result, Some(1));
            }
            other => panic!("{other:?}"),
        }
        // What the charger holds is exactly the images.
        assert_eq!(hns.dev.module, modimg);
        assert_eq!(hns.dev.mcu, mcu);
        assert_eq!(hns.dev.user, UID);
        assert_eq!(hns.dev.module_type, "A2687_module");
        assert_eq!(hns.dev.module_window, 5);
        // Condition check first, module before MCU.
        assert_eq!(hns.sent[0].1, Packet::Conditions);
        assert_eq!(hns.sent[1].1, Packet::Start { image: 0 });
        let mcu_start = hns
            .sent
            .iter()
            .position(|s| s.1 == Packet::Start { image: 1 })
            .unwrap();
        assert!(hns.sent[..mcu_start]
            .iter()
            .all(|s| !matches!(s.1, Packet::Data { image: 1, .. })));
        // 120 ms between MCU packets, 2 ms between module packets.
        let gaps = |img: usize| -> Vec<Duration> {
            let times: Vec<Duration> = hns
                .sent
                .iter()
                .filter(|s| matches!(s.1, Packet::Data { image, .. } if image == img))
                .map(|s| s.0)
                .collect();
            times.windows(2).map(|w| w[1] - w[0]).collect()
        };
        assert!(gaps(1).iter().all(|g| *g >= Duration::from_millis(120)));
        assert!(gaps(0).iter().all(|g| *g >= Duration::from_millis(2)));
        assert_eq!(gaps(1).len(), 5_000usize.div_ceil(120) - 1);
        let ev = hns.t.take_events();
        assert!(ev.iter().any(|e| matches!(
            e,
            Event::StartAccepted {
                image: 0,
                chunk: 200,
                ..
            }
        )));
        assert!(ev.iter().all(|e| !matches!(e, Event::Rewind { .. })));
    }

    #[test]
    fn acks_every_packet() {
        let mut hns = Harness::new(
            mcu_only(1_000),
            Faults {
                ack_every: 1,
                ..Default::default()
            },
        );
        assert!(transferred(&hns.run()));
        assert_eq!(hns.data_sent(), 9);
    }

    #[test]
    fn corrupted_chunk_is_sent_again() {
        let mut hns = Harness::new(
            mcu_only(3_000),
            Faults {
                ack_every: 1,
                ..Default::default()
            },
        );
        hns.corrupt_wire = Some(7);
        let o = hns.run();
        assert!(transferred(&o), "{o:?}");
        assert_eq!(hns.dev.mcu, image(3_000, 3));
        let ev = hns.t.take_events();
        assert!(ev
            .iter()
            .any(|e| matches!(e, Event::Rewind { from: 7, .. })));
        // Packet 7 went out twice.
        let sevens = hns
            .sent
            .iter()
            .filter(|s| s.1 == Packet::Data { image: 0, index: 7 })
            .count();
        assert_eq!(sevens, 2);
    }

    #[test]
    fn corrupted_chunk_with_window_acks_recovers_after_timeout() {
        let mut hns = Harness::new(
            mcu_only(3_000),
            Faults {
                ack_every: 10,
                ..Default::default()
            },
        );
        hns.corrupt_wire = Some(13);
        assert!(transferred(&hns.run()));
        assert_eq!(hns.dev.mcu, image(3_000, 3));
    }

    #[test]
    fn module_crc_failure_is_a_device_error() {
        let mut hns = Harness::new(
            vec![verified(module(), image(2_000, 2))],
            Faults {
                module_chunk: 100,
                ..Default::default()
            },
        );
        hns.corrupt_plain = Some(4);
        match hns.run() {
            Outcome::Failed(OtaError::DeviceError { code: 17, .. }) => {}
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn out_of_order_ack_is_ignored() {
        let mut hns = Harness::new(
            mcu_only(4_000),
            Faults {
                ack_every: 5,
                stale_ack_after: Some(10),
                ..Default::default()
            },
        );
        let o = hns.run();
        assert!(transferred(&o), "{o:?}");
        let ev = hns.t.take_events();
        assert!(ev
            .iter()
            .any(|e| matches!(e, Event::StaleAck { next: 5, .. })));
        assert!(ev.iter().all(|e| !matches!(e, Event::Rewind { .. })));
        assert_eq!(hns.data_sent(), 4_000usize.div_ceil(120));
    }

    #[test]
    fn device_error_stops_at_once() {
        let mut hns = Harness::new(
            mcu_only(4_000),
            Faults {
                ack_every: 1,
                error_at: Some((12, 0x72)),
                ..Default::default()
            },
        );
        match hns.run() {
            Outcome::Failed(OtaError::DeviceError { code: 0x72, .. }) => {}
            other => panic!("{other:?}"),
        }
        let last = hns.sent.last().unwrap().1;
        assert_eq!(
            last,
            Packet::Data {
                image: 0,
                index: 12
            }
        );
    }

    #[test]
    fn abort_midway_sends_nothing_more() {
        let mut hns = Harness::new(
            mcu_only(10_000),
            Faults {
                ack_every: 10,
                ..Default::default()
            },
        );
        hns.abort_after_data = Some(30);
        assert_eq!(hns.run(), Outcome::Aborted);
        assert_eq!(hns.data_sent(), 30);
        let p = hns.t.progress();
        assert!(p.started);
        assert_eq!(p.total, 10_000u16.div_ceil(120));
        assert_eq!(
            hns.t.poll(Duration::from_secs(9999)),
            Action::Finished(Outcome::Aborted)
        );
    }

    #[test]
    fn not_ready_sends_no_image() {
        let mut hns = Harness::new(
            mcu_only(1_000),
            Faults {
                conditions_state: Some(2),
                ..Default::default()
            },
        );
        match hns.run() {
            Outcome::Failed(OtaError::NotReady(s)) => assert!(s.contains("state 2")),
            other => panic!("{other:?}"),
        }
        assert_eq!(hns.sent.len(), 1);
        assert!(!hns.t.progress().started);
    }

    #[test]
    fn unanswered_start_is_retried_then_given_up() {
        let mut hns = Harness::new(
            mcu_only(1_000),
            Faults {
                silent_start: true,
                ..Default::default()
            },
        );
        match hns.run() {
            Outcome::Failed(OtaError::NoReply { what }) => assert!(what.contains("MCU")),
            other => panic!("{other:?}"),
        }
        assert_eq!(hns.dev.starts_seen, 4);
        assert_eq!(hns.data_sent(), 0);
    }

    #[test]
    fn silent_charger_stalls() {
        let mut hns = Harness::new(
            mcu_only(5_000),
            Faults {
                silent_data: true,
                ..Default::default()
            },
        );
        match hns.run() {
            Outcome::Failed(OtaError::Stalled { at: 0, .. }) => {}
            other => panic!("{other:?}"),
        }
        // The first window, then three rewinds of it.
        assert_eq!(hns.data_sent(), 40);
    }

    #[test]
    fn ack_beyond_what_was_sent_is_refused() {
        let mut t = Transfer::new(mcu_only(1_000), UID, 0, OtaConfig::a2687(295)).unwrap();
        let reply = |op: u16| Frame::request(1, op | 0x0800, vec![], false);
        assert!(matches!(t.poll(Duration::ZERO), Action::Send(_)));
        t.on_frame(Duration::ZERO, &reply(CHECK_CONDITIONS), &h("00 a2020101"));
        assert!(matches!(t.poll(Duration::ZERO), Action::Send(_)));
        t.on_frame(Duration::ZERO, &reply(MCU_START), &[0]);
        assert!(matches!(t.poll(Duration::ZERO), Action::Send(_)));
        t.on_frame(Duration::ZERO, &reply(MCU_DATA), &h("00 a203020500"));
        assert!(matches!(
            t.poll(Duration::ZERO),
            Action::Finished(Outcome::Failed(OtaError::Protocol(_)))
        ));
    }

    #[test]
    fn missing_result_push_still_counts_as_transferred() {
        let mut t = Transfer::new(mcu_only(100), UID, 0, OtaConfig::a2687(295)).unwrap();
        let reply = |op: u16| Frame::request(1, op | 0x0800, vec![], false);
        t.poll(Duration::ZERO);
        t.on_frame(Duration::ZERO, &reply(CHECK_CONDITIONS), &h("00 a2020101"));
        t.poll(Duration::ZERO);
        t.on_frame(Duration::ZERO, &reply(MCU_START), &[0]);
        t.poll(Duration::ZERO);
        t.on_frame(Duration::ZERO, &reply(MCU_DATA), &h("00 a203020100"));
        assert_eq!(
            t.poll(Duration::ZERO),
            Action::Wait {
                until: Duration::from_secs(60)
            }
        );
        assert!(matches!(
            t.poll(Duration::from_secs(60)),
            Action::Finished(Outcome::Transferred { result: None, .. })
        ));
    }
}
