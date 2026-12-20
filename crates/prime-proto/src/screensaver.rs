//! Custom screensaver pictures for the A2687 (protocol doc §17): the request
//! builders, the reply parsers, and the upload as a sans-I/O state machine.
//!
//! **Nothing in this module has run against our charger.** The layouts come
//! from three public implementations that agree byte for byte
//! (LYJW131/anker-prime-ble, which recovered them from captures and tested
//! them on an A2687 with module firmware v0.0.5.2; djui/ankered;
//! silviot/anker-bt-charger-webui). Each item says where it comes from;
//! "guess" marks a choice none of them makes.
//!
//! The picture is a **240×240 baseline JPEG** (not raw pixels). The charger
//! knows it by a 16-bit id the uploader picks and by the IEEE CRC-32 of the
//! JPEG bytes. It keeps four pictures; a new one overwrites the oldest.
//!
//! ```text
//! 02 1F select (id, CRC)    ─ 0A 1F: 11 = no such picture yet (expected), 00 = already there
//! 02 20 start (id, CRC, size, ack every 10, chunk 156, count)
//!                           ─ 0A 20: 00
//! 02 21 data × count (u16 index from 0, 156 bytes, the last zero-padded)
//!       every 10th chunk    ─ 0A 21: 00, A2 = next index
//!       the last chunk      ─ 0A 21: 10 (stored), A2 = count
//! then status E1 bytes 2–3 show the id: the picture is on the screen
//! ```
//!
//! The driver loops on [`Upload::poll`] the same way as [`crate::ota`]: it
//! writes every [`Action::Send`] (encrypted, function byte 0x0F), listens
//! until the deadline of an [`Action::Wait`], hands each decrypted frame to
//! [`Upload::on_frame`], and stops at [`Action::Finished`]. Time is the
//! caller's monotonic clock as a [`Duration`], so the tests run on a virtual
//! clock. Pacing is part of the machine.
//!
//! No abort command is known; [`Upload::abort`] simply stops sending. The
//! charger is left with a partial picture in one slot, which a later upload
//! overwrites.
//!
//! With the `image` feature, [`picture`] turns any picture the `image` crate
//! can read into the JPEG the charger wants.

use crate::frame::{Frame, FUNCTION_TELEMETRY, OVERHEAD};
use crate::tlv::{encode_command, find, parse_tlvs, tlv_start, LengthMode, Tlv, Trailer, Value};
use std::fmt;
use std::time::Duration;

/// `02 1F` select the picture to show, by id and CRC. Public (LYJW131,
/// djui, silviot); LYJW131 tested it on hardware.
pub const SELECT: u16 = 0x021F;
/// `02 20` start a picture transfer. Public, tested by LYJW131.
pub const TRANSFER_START: u16 = 0x0220;
/// `02 21` one 156-byte slice of the JPEG. Public, tested by LYJW131.
pub const TRANSFER_DATA: u16 = 0x0221;
/// `02 22` "custom screensaver switch" with `A2` = on/off. Listed only in
/// the A2345's command table (§6.1); **no public A2687 source uses it**, so
/// whether the A2687 knows it, and what it does, is unknown.
pub const SWITCH: u16 = 0x0222;
/// The requests of an upload.
pub const UPLOAD_REQUESTS: [u16; 3] = [SELECT, TRANSFER_START, TRANSFER_DATA];
/// Every request this module can build. Only the screensaver allowlists may
/// contain them; everything else must refuse them.
pub const REQUESTS: [u16; 4] = [SELECT, TRANSFER_START, TRANSFER_DATA, SWITCH];
/// Function byte of every screensaver request (as every post-handshake
/// A2687 command, §11).
pub const FUNCTION: u8 = FUNCTION_TELEMETRY;

/// Width and height of the picture in pixels. Public: every picture the
/// official app uploaded was 240×240 (LYJW131), and djui, silviot and
/// LYJW131 all send 240×240.
pub const SIDE: u32 = 240;
/// JPEG quality the public uploaders use (LYJW131, djui, silviot: 85).
pub const JPEG_QUALITY: u8 = 85;
/// JPEG bytes per `02 21` packet; the last packet is zero-padded to this.
/// Public (the official app's `A7 = 9C 00`, LYJW131).
pub const CHUNK: usize = 156;
/// The charger acknowledges every 10th chunk and the last; `A6` of the
/// start request says so. Public (LYJW131: chunks sent without waiting for
/// these acks overrun the charger).
pub const ACK_EVERY: u16 = 10;
/// `A3` of `02 1F`: screensaver type 3 = custom picture. Public.
pub const CUSTOM_TYPE: u8 = 3;
/// `A2` of `02 20`: a typed u8 1 whose meaning is unknown. Public.
pub const START_A2: u8 = 1;
/// The text the official app sends in `FD` of `02 1F`. Public.
pub const URL_PLACEHOLDER: &str = "SmallChargingUrl";
/// Status TLV with the picture on screen (10 bytes; bytes 2–3 the id).
/// Public (LYJW131, djui, silviot).
pub const TAG_CURRENT: u8 = 0xE1;
/// Pictures the charger keeps. Public (LYJW131: a fifth upload overwrites
/// the oldest).
pub const SLOTS: usize = 4;
/// Largest JPEG this module sends. The largest upload seen in public is
/// 25 397 bytes (an official one); nothing says what the charger's limit
/// is, so this stays well under the 16-bit packet count. Guess.
pub const MAX_JPEG: usize = 60_000;
/// GCM tag the session cipher adds to every payload (§4.3).
pub const GCM_TAG_LEN: usize = 16;

/// Plaintext lengths of the three upload requests (LYJW131: frames of 73,
/// 75, and 193 bytes on the wire).
pub const SELECT_LEN: usize = 47;
pub const START_LEN: usize = 49;
pub const DATA_LEN: usize = 167;

/// Result codes: the first plaintext byte of a `0A 1F` / `0A 20` / `0A 21`
/// reply. Public (LYJW131, djui, silviot).
pub mod result {
    pub const OK: u8 = 0x00;
    /// Empty or malformed body.
    pub const BAD_BODY: u8 = 0x04;
    /// On the last chunk's ack: the picture is stored.
    pub const STORED: u8 = 0x10;
    /// `02 1F`: the charger has no picture under that id (yet).
    pub const NOT_ON_DEVICE: u8 = 0x11;
    /// Chunks arrived without waiting for the acks.
    pub const OVERRUN: u8 = 0x12;

    pub fn name(code: u8) -> &'static str {
        match code {
            OK => "ok",
            BAD_BODY => "bad body",
            STORED => "stored",
            NOT_ON_DEVICE => "no picture under this id",
            OVERRUN => "overrun: chunks came too fast",
            _ => "unknown",
        }
    }
}

// ---------------------------------------------------------------------------
// The picture

/// IEEE CRC-32 of the JPEG bytes (zlib's `crc32`), the `hash_code` the
/// charger stores with a picture. Public (LYJW131 matched it on five
/// official pictures). The same function as [`crate::ota::crc32_xz`].
pub fn crc32(data: &[u8]) -> u32 {
    crate::ota::crc32_xz(data)
}

/// Packets for a JPEG of `len` bytes.
pub fn chunk_count(len: usize) -> usize {
    len.div_ceil(CHUNK)
}

/// The id used when the user names none: 1000–60999, derived from the CRC,
/// so the same picture gets the same id again. The charger accepts any id
/// below 65536 and reports only 16 bits in `E1` (LYJW131 tested 1001 and
/// 1002; silviot picks 1000 + random below 60000). The derivation is ours.
pub fn default_id(crc: u32) -> u16 {
    (1000 + crc % 60_000) as u16
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PictureError {
    Empty,
    NotJpeg,
    TooLarge { len: usize, max: usize },
}

impl fmt::Display for PictureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PictureError::Empty => write!(f, "the picture is empty"),
            PictureError::NotJpeg => write!(f, "the picture is not a JPEG (no FF D8 ... FF D9)"),
            PictureError::TooLarge { len, max } => {
                write!(f, "the JPEG is {len} bytes, more than the {max} allowed")
            }
        }
    }
}

impl std::error::Error for PictureError {}

/// A JPEG ready to send, with its CRC.
#[derive(Clone, PartialEq, Eq)]
pub struct Picture {
    jpeg: Vec<u8>,
    crc: u32,
}

impl fmt::Debug for Picture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Picture")
            .field("len", &self.jpeg.len())
            .field("crc", &format_args!("{:08x}", self.crc))
            .finish()
    }
}

impl Picture {
    /// Checks only the JPEG markers and the size; [`picture`] makes the
    /// 240×240 JPEG itself.
    pub fn new(jpeg: Vec<u8>) -> Result<Self, PictureError> {
        if jpeg.is_empty() {
            return Err(PictureError::Empty);
        }
        if !jpeg.starts_with(&[0xFF, 0xD8, 0xFF]) || !jpeg.ends_with(&[0xFF, 0xD9]) {
            return Err(PictureError::NotJpeg);
        }
        if jpeg.len() > MAX_JPEG {
            return Err(PictureError::TooLarge {
                len: jpeg.len(),
                max: MAX_JPEG,
            });
        }
        let crc = crc32(&jpeg);
        Ok(Picture { jpeg, crc })
    }

    pub fn jpeg(&self) -> &[u8] {
        &self.jpeg
    }

    pub fn crc(&self) -> u32 {
        self.crc
    }

    pub fn len(&self) -> usize {
        self.jpeg.len()
    }

    pub fn is_empty(&self) -> bool {
        self.jpeg.is_empty()
    }

    /// Number of `02 21` packets.
    pub fn chunks(&self) -> u16 {
        // MAX_JPEG keeps this far below u16::MAX.
        chunk_count(self.jpeg.len()) as u16
    }

    /// The JPEG bytes of packet `index` (the last may be short; the body
    /// builder pads it).
    pub fn chunk(&self, index: u16) -> &[u8] {
        let start = usize::from(index) * CHUNK;
        let end = (start + CHUNK).min(self.jpeg.len());
        &self.jpeg[start.min(end)..end]
    }

    /// Zero bytes added to the last packet.
    pub fn padding(&self) -> usize {
        usize::from(self.chunks()) * CHUNK - self.jpeg.len()
    }
}

// ---------------------------------------------------------------------------
// Request bodies

fn body(items: &[(u8, Value)], trailer: Trailer) -> Vec<u8> {
    encode_command(items, trailer, LengthMode::Short).expect("screensaver TLVs are short")
}

/// `02 1F` select, 47 bytes. Public (LYJW131, recovered from two official
/// captures and tested; djui and silviot send the same):
///
/// ```text
/// A1 01 21, A3 02 01 03 (custom), A4 05 04 <id u32>, A5 05 04 <CRC u32>,
/// FD 11 00 "SmallChargingUrl", FE 05 03 <time u32>
/// ```
///
/// Note the **typed** timestamp trailer, unlike the settings writes'
/// `FE 04` (LYJW131: the bare form is wrong here).
pub fn select_body(id: u32, crc: u32, t: u32) -> Vec<u8> {
    body(
        &[
            (0xA3, Value::U8(CUSTOM_TYPE)),
            (0xA4, Value::Bytes(id.to_le_bytes().to_vec())),
            (0xA5, Value::Bytes(crc.to_le_bytes().to_vec())),
            (0xFD, Value::Text(URL_PLACEHOLDER.into())),
        ],
        Trailer::Typed(t),
    )
}

/// `02 20` start, 49 bytes. Public (LYJW131, from the official app's
/// capture and tested; djui and silviot send the same):
///
/// ```text
/// A1 01 21, A2 02 01 01, A3 05 04 <id u32>, A4 05 04 <CRC u32>,
/// A5 05 03 <size u32>, A6 02 01 0A, A7 03 02 9C 00, A8 03 02 <count u16>,
/// FE 05 03 <time u32>
/// ```
pub fn start_body(id: u32, crc: u32, size: u32, count: u16, t: u32) -> Vec<u8> {
    body(
        &[
            (0xA2, Value::U8(START_A2)),
            (0xA3, Value::Bytes(id.to_le_bytes().to_vec())),
            (0xA4, Value::Bytes(crc.to_le_bytes().to_vec())),
            (0xA5, Value::U32(size)),
            (0xA6, Value::U8(ACK_EVERY as u8)),
            (0xA7, Value::U16(CHUNK as u16)),
            (0xA8, Value::U16(count)),
        ],
        Trailer::Typed(t),
    )
}

/// `02 21` data, 167 bytes: `A1 01 21, A2 03 02 <index u16>, A3 9D 04
/// <156 bytes>`, the last chunk zero-padded, **no timestamp**. Public
/// (LYJW131: the first official packet's plaintext starts `FF D8 FF E0`).
///
/// # Panics
/// If `chunk` is longer than [`CHUNK`].
pub fn data_body(index: u16, chunk: &[u8]) -> Vec<u8> {
    assert!(chunk.len() <= CHUNK, "a chunk holds at most {CHUNK} bytes");
    let mut padded = chunk.to_vec();
    padded.resize(CHUNK, 0);
    body(
        &[(0xA2, Value::U16(index)), (0xA3, Value::Bytes(padded))],
        Trailer::None,
    )
}

/// `02 22` custom screensaver switch: `A1 01 21, A2 02 01 <0/1>, FE 04
/// <time u32>`. The opcode and `A2` come from the A2345 table (§6.1); the
/// envelope is the A2687 settings writes' (§16). For the A2687 all of it is
/// a guess.
pub fn switch_body(on: bool, t: u32) -> Vec<u8> {
    body(&[(0xA2, Value::U8(u8::from(on)))], Trailer::Bare(t))
}

// ---------------------------------------------------------------------------
// Replies and status

/// A small unsigned TLV value, typed (`01 v`, `02 lo hi`) or raw.
fn scalar(v: &[u8]) -> Option<u32> {
    crate::ota::scalar(v)
}

/// A `0A 1F` / `0A 20` / `0A 21` reply: the result code, then TLVs (`A1 01
/// 31`, and on `0A 21` `A2` = the next chunk index). Public.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Ack {
    pub result: Option<u8>,
    pub next: Option<u16>,
    pub tlvs: Vec<Tlv>,
}

impl Ack {
    pub fn parse(plain: &[u8]) -> Self {
        let start = tlv_start(plain);
        let result = match plain.first() {
            Some(&b) if b < 0xA0 && (plain.len() == 1 || start == Some(1)) => Some(b),
            _ => None,
        };
        let tlvs = start
            .and_then(|s| parse_tlvs(&plain[s..]).ok())
            .unwrap_or_default();
        let next = find(&tlvs, 0xA2)
            .and_then(scalar)
            .and_then(|v| u16::try_from(v).ok());
        Ack { result, next, tlvs }
    }
}

/// Status `E1`: the picture on screen. 10 bytes, sometimes behind a `04`
/// type byte: a flag word (seen `00 03` and `80 03`), the id as u16 LE, six
/// zero bytes. Public (LYJW131, djui).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Current {
    pub flags: [u8; 2],
    pub id: u16,
    /// The 10 bytes as sent, without a type byte.
    pub raw: Vec<u8>,
}

impl Current {
    pub fn parse(v: &[u8]) -> Option<Current> {
        let b = match v {
            [0x04, rest @ ..] if rest.len() >= 10 => rest,
            _ if v.len() >= 10 => v,
            _ => return None,
        };
        Some(Current {
            flags: [b[0], b[1]],
            id: u16::from_le_bytes([b[2], b[3]]),
            raw: b.to_vec(),
        })
    }

    pub fn from_tlvs(tlvs: &[Tlv]) -> Option<Current> {
        find(tlvs, TAG_CURRENT).and_then(Current::parse)
    }
}

impl fmt::Display for Current {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "id {} (flags {:02X} {:02X})",
            self.id, self.flags[0], self.flags[1]
        )
    }
}

// ---------------------------------------------------------------------------
// The upload

/// Tunables. [`UploadConfig::a2687`] gives the public implementations'
/// values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadConfig {
    /// The link's ATT MTU; a write carries at most `att_mtu - 3` bytes. Each
    /// request must fit one write (193 bytes for a chunk).
    pub att_mtu: usize,
    pub cipher_overhead: usize,
    /// Send `02 1F` with the new id first, as the official app does
    /// (LYJW131's capture). It answers `11`, "not here yet".
    pub select_first: bool,
    /// Gap after the select (LYJW131: 150 ms).
    pub after_select: Duration,
    /// Gap between the start's ack and the first chunk (LYJW131, silviot:
    /// 200 ms).
    pub after_start: Duration,
    /// Gap after a chunk that gets no ack (LYJW131, silviot: 40 ms; djui
    /// uses 8 ms).
    pub chunk_interval: Duration,
    /// Wait for the select and start replies (LYJW131: 6 s).
    pub reply_timeout: Duration,
    /// Wait for a checkpoint ack (LYJW131, silviot: 5 s).
    pub ack_timeout: Duration,
    /// Wait for the last chunk's ack; the charger writes flash first
    /// (LYJW131, silviot: 10 s; 3.6 s was seen for 8.6 KB).
    pub last_ack_timeout: Duration,
    /// Resends of an unanswered select or start, and restarts of the whole
    /// transfer (from `02 20`) after a missing ack or an overrun. Guess:
    /// the public tools give up at once; whether the charger accepts a
    /// chunk index again within one transfer is unknown, so a retry starts
    /// over instead.
    pub max_retries: u8,
    /// Pause before such a restart. Guess.
    pub retry_pause: Duration,
}

impl UploadConfig {
    pub fn a2687(att_mtu: usize) -> Self {
        UploadConfig {
            att_mtu,
            cipher_overhead: GCM_TAG_LEN,
            select_first: true,
            after_select: Duration::from_millis(150),
            after_start: Duration::from_millis(200),
            chunk_interval: Duration::from_millis(40),
            reply_timeout: Duration::from_secs(6),
            ack_timeout: Duration::from_secs(5),
            last_ack_timeout: Duration::from_secs(10),
            max_retries: 2,
            retry_pause: Duration::from_secs(1),
        }
    }

    /// Largest plaintext that fits one write once framed and encrypted.
    pub fn max_plain(&self) -> usize {
        self.att_mtu
            .saturating_sub(3 + OVERHEAD + self.cipher_overhead)
    }

    /// The least time the pacing alone takes for `chunks` packets.
    pub fn min_time(&self, chunks: u16) -> Duration {
        let unacked = chunks - chunks / ACK_EVERY - u16::from(!chunks.is_multiple_of(ACK_EVERY));
        self.after_select + self.after_start + self.chunk_interval * u32::from(unacked)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UploadError {
    /// The upload cannot start (MTU too small, id out of range).
    Plan(String),
    /// A request went unanswered after every retry.
    NoReply { what: String },
    /// The charger answered with a failure code.
    Refused { what: String, code: u8 },
    /// Missing acks or overruns used up every restart.
    Stalled { at: u16, total: u16, why: String },
    /// A reply that makes no sense.
    Protocol(String),
}

impl fmt::Display for UploadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UploadError::Plan(s) => write!(f, "cannot upload: {s}"),
            UploadError::NoReply { what } => write!(f, "no reply to {what}"),
            UploadError::Refused { what, code } => write!(
                f,
                "the charger answered {what} with 0x{code:02X} ({})",
                result::name(*code)
            ),
            UploadError::Stalled { at, total, why } => write!(
                f,
                "the transfer stalled at chunk {at} of {total} after every retry ({why})"
            ),
            UploadError::Protocol(s) => write!(f, "unexpected reply: {s}"),
        }
    }
}

impl std::error::Error for UploadError {}

/// One request to encrypt and write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outgoing {
    pub function: u8,
    pub opcode: u16,
    pub plain: Vec<u8>,
    pub what: Packet,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Packet {
    Select,
    Start,
    Data { index: u16 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Write this now, then poll again.
    Send(Outgoing),
    /// Listen until `until`, pass every frame to [`Upload::on_frame`], and
    /// poll again after each frame or at `until`.
    Wait {
        until: Duration,
    },
    Finished(Outcome),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The last chunk was acknowledged with `final_result` (0x10 stored, or
    /// 0x00). Only `E1` showing the id proves the picture is on screen.
    Stored {
        select_result: Option<u8>,
        final_result: u8,
    },
    Failed(UploadError),
    /// [`Upload::abort`] was called.
    Aborted,
}

/// Things worth telling the user, drained with [`Upload::take_events`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    SelectAnswered {
        result: Option<u8>,
    },
    StartAccepted {
        chunks: u16,
    },
    Acked {
        next: u16,
        total: u16,
    },
    Restart {
        attempt: u8,
        at: u16,
        why: &'static str,
    },
    Stored {
        result: u8,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Waiting {
    /// The next index the ack should name.
    expect: u16,
    deadline: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Stage {
    Select {
        deadline: Option<Duration>,
        tries: u8,
    },
    Start {
        deadline: Option<Duration>,
        tries: u8,
    },
    Data {
        acked: u16,
        next: u16,
        waiting: Option<Waiting>,
    },
    Done(Outcome),
}

/// Progress for display.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Progress {
    pub acked: u16,
    pub total: u16,
    /// Whether any request has been written.
    pub started: bool,
}

/// The charger side of an upload, driven by [`Upload::poll`].
#[derive(Debug)]
pub struct Upload {
    picture: Picture,
    id: u16,
    cfg: UploadConfig,
    unix_base: u32,
    stage: Stage,
    not_before: Duration,
    restarts: u8,
    select_result: Option<u8>,
    events: Vec<Event>,
    started: bool,
    last: Progress,
}

impl Upload {
    /// `id`: the picture id (1–65535; [`default_id`] picks one).
    /// `unix_base`: the Unix time at `now = 0`, for the timestamps.
    pub fn new(
        picture: Picture,
        id: u16,
        unix_base: u32,
        cfg: UploadConfig,
    ) -> Result<Self, UploadError> {
        if id == 0 {
            return Err(UploadError::Plan("picture id 0 is not used".into()));
        }
        if cfg.max_plain() < DATA_LEN {
            return Err(UploadError::Plan(format!(
                "a {DATA_LEN}-byte chunk request does not fit one write at ATT MTU {} \
                 (at most {} bytes of plaintext)",
                cfg.att_mtu,
                cfg.max_plain()
            )));
        }
        let stage = if cfg.select_first {
            Stage::Select {
                deadline: None,
                tries: 0,
            }
        } else {
            Stage::Start {
                deadline: None,
                tries: 0,
            }
        };
        let total = picture.chunks();
        Ok(Upload {
            picture,
            id,
            cfg,
            unix_base,
            stage,
            not_before: Duration::ZERO,
            restarts: 0,
            select_result: None,
            events: Vec::new(),
            started: false,
            last: Progress {
                acked: 0,
                total,
                started: false,
            },
        })
    }

    pub fn picture(&self) -> &Picture {
        &self.picture
    }

    pub fn id(&self) -> u16 {
        self.id
    }

    pub fn config(&self) -> &UploadConfig {
        &self.cfg
    }

    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    pub fn progress(&self) -> Progress {
        match &self.stage {
            Stage::Data { acked, .. } => Progress {
                acked: *acked,
                total: self.picture.chunks(),
                started: self.started,
            },
            _ => Progress {
                started: self.started,
                ..self.last
            },
        }
    }

    pub fn is_finished(&self) -> bool {
        matches!(self.stage, Stage::Done(_))
    }

    /// Stop now; nothing more is sent (no abort command is known).
    pub fn abort(&mut self) {
        if !self.is_finished() {
            self.finish(Outcome::Aborted);
        }
    }

    fn finish(&mut self, o: Outcome) {
        self.last = self.progress();
        self.stage = Stage::Done(o);
    }

    fn fail(&mut self, e: UploadError) {
        self.finish(Outcome::Failed(e));
    }

    fn ts(&self, now: Duration) -> u32 {
        self.unix_base.wrapping_add(now.as_secs() as u32)
    }

    fn out(&mut self, opcode: u16, plain: Vec<u8>, what: Packet) -> Action {
        self.started = true;
        Action::Send(Outgoing {
            function: FUNCTION,
            opcode,
            plain,
            what,
        })
    }

    /// What to do next at time `now`.
    pub fn poll(&mut self, now: Duration) -> Action {
        // Every branch returns or changes the stage, so this ends.
        loop {
            if !matches!(self.stage, Stage::Done(_)) && now < self.not_before {
                let until = match &self.stage {
                    Stage::Select {
                        deadline: Some(d), ..
                    }
                    | Stage::Start {
                        deadline: Some(d), ..
                    } => self.not_before.min(*d),
                    _ => self.not_before,
                };
                if now < until {
                    return Action::Wait { until };
                }
            }
            match self.stage.clone() {
                Stage::Done(o) => return Action::Finished(o),
                Stage::Select { deadline, tries } => match deadline {
                    Some(d) if now < d => return Action::Wait { until: d },
                    Some(_) if tries > self.cfg.max_retries => self.fail(UploadError::NoReply {
                        what: "the picture select (02 1F)".into(),
                    }),
                    _ => {
                        self.stage = Stage::Select {
                            deadline: Some(now + self.cfg.reply_timeout),
                            tries: tries + 1,
                        };
                        let plain =
                            select_body(u32::from(self.id), self.picture.crc(), self.ts(now));
                        return self.out(SELECT, plain, Packet::Select);
                    }
                },
                Stage::Start { deadline, tries } => match deadline {
                    Some(d) if now < d => return Action::Wait { until: d },
                    Some(_) if tries > self.cfg.max_retries => self.fail(UploadError::NoReply {
                        what: "the transfer start (02 20)".into(),
                    }),
                    _ => {
                        self.stage = Stage::Start {
                            deadline: Some(now + self.cfg.reply_timeout),
                            tries: tries + 1,
                        };
                        let plain = start_body(
                            u32::from(self.id),
                            self.picture.crc(),
                            self.picture.len() as u32,
                            self.picture.chunks(),
                            self.ts(now),
                        );
                        return self.out(TRANSFER_START, plain, Packet::Start);
                    }
                },
                Stage::Data {
                    acked,
                    next,
                    waiting,
                } => {
                    if let Some(w) = waiting {
                        if now < w.deadline {
                            return Action::Wait { until: w.deadline };
                        }
                        self.restart(now, acked, "no acknowledgement in time");
                        continue;
                    }
                    let total = self.picture.chunks();
                    let index = next;
                    let needs_ack = (index + 1) % ACK_EVERY == 0 || index + 1 == total;
                    let waiting = needs_ack.then(|| Waiting {
                        expect: index + 1,
                        deadline: now
                            + if index + 1 == total {
                                self.cfg.last_ack_timeout
                            } else {
                                self.cfg.ack_timeout
                            },
                    });
                    self.stage = Stage::Data {
                        acked,
                        next: index + 1,
                        waiting,
                    };
                    if !needs_ack {
                        self.not_before = now + self.cfg.chunk_interval;
                    }
                    let plain = data_body(index, self.picture.chunk(index));
                    return self.out(TRANSFER_DATA, plain, Packet::Data { index });
                }
            }
        }
    }

    /// Start the transfer over from `02 20`, or give up.
    fn restart(&mut self, now: Duration, at: u16, why: &'static str) {
        if self.restarts >= self.cfg.max_retries {
            self.fail(UploadError::Stalled {
                at,
                total: self.picture.chunks(),
                why: why.into(),
            });
            return;
        }
        self.restarts += 1;
        self.events.push(Event::Restart {
            attempt: self.restarts,
            at,
            why,
        });
        self.last = Progress {
            acked: 0,
            total: self.picture.chunks(),
            started: true,
        };
        self.not_before = now + self.cfg.retry_pause;
        self.stage = Stage::Start {
            deadline: None,
            tries: 0,
        };
    }

    /// Hand over one decrypted frame from the charger. Frames that are not
    /// replies to the current step (status pushes and the like) are
    /// ignored.
    pub fn on_frame(&mut self, now: Duration, frame: &Frame, plain: &[u8]) {
        if !frame.is_response() {
            return;
        }
        let base = frame.base_opcode();
        match self.stage.clone() {
            Stage::Select { .. } if base == SELECT => {
                let ack = Ack::parse(plain);
                self.events
                    .push(Event::SelectAnswered { result: ack.result });
                match ack.result {
                    None | Some(result::OK) | Some(result::NOT_ON_DEVICE) => {
                        self.select_result = ack.result;
                        self.not_before = now + self.cfg.after_select;
                        self.stage = Stage::Start {
                            deadline: None,
                            tries: 0,
                        };
                    }
                    Some(code) => self.fail(UploadError::Refused {
                        what: "the picture select (02 1F)".into(),
                        code,
                    }),
                }
            }
            Stage::Start { .. } if base == TRANSFER_START => {
                let ack = Ack::parse(plain);
                match ack.result {
                    None | Some(result::OK) => {
                        let chunks = self.picture.chunks();
                        self.events.push(Event::StartAccepted { chunks });
                        self.not_before = now + self.cfg.after_start;
                        self.stage = Stage::Data {
                            acked: 0,
                            next: 0,
                            waiting: None,
                        };
                    }
                    Some(code) => self.fail(UploadError::Refused {
                        what: "the transfer start (02 20)".into(),
                        code,
                    }),
                }
            }
            Stage::Data {
                acked,
                next,
                waiting,
            } if base == TRANSFER_DATA => self.on_ack(now, acked, next, waiting, plain),
            _ => {}
        }
    }

    fn on_ack(
        &mut self,
        now: Duration,
        acked: u16,
        next: u16,
        waiting: Option<Waiting>,
        plain: &[u8],
    ) {
        let total = self.picture.chunks();
        let ack = Ack::parse(plain);
        let code = ack.result.unwrap_or(result::OK);
        match code {
            result::OK | result::STORED => {}
            result::OVERRUN => return self.restart(now, acked, "the charger reported an overrun"),
            code => {
                return self.fail(UploadError::Refused {
                    what: format!("chunk {} of {total} (02 21)", next.saturating_sub(1)),
                    code,
                })
            }
        }
        let Some(w) = waiting else {
            // An ack nobody asked for. Harmless unless it claims more.
            if ack.next.is_some_and(|n| n > next) {
                self.fail(UploadError::Protocol(format!(
                    "the charger acknowledged {} chunks, but only {next} were sent",
                    ack.next.unwrap_or(0)
                )));
            }
            return;
        };
        // A reply without A2 is taken as the index we expect.
        let n = ack.next.unwrap_or(w.expect);
        if n > w.expect {
            return self.fail(UploadError::Protocol(format!(
                "the charger acknowledged {n} chunks, but only {} were sent",
                w.expect
            )));
        }
        if n < w.expect {
            return self.restart(now, acked, "the charger is missing a chunk");
        }
        let last = n == total;
        if code == result::STORED && !last {
            return self.fail(UploadError::Protocol(format!(
                "the charger reported the picture stored after {n} of {total} chunks"
            )));
        }
        self.events.push(Event::Acked { next: n, total });
        if last {
            self.events.push(Event::Stored { result: code });
            self.stage = Stage::Data {
                acked: n,
                next,
                waiting: None,
            };
            let select_result = self.select_result;
            self.finish(Outcome::Stored {
                select_result,
                final_result: code,
            });
        } else {
            self.not_before = now;
            self.stage = Stage::Data {
                acked: n,
                next,
                waiting: None,
            };
        }
    }
}

// ---------------------------------------------------------------------------
// Picture conversion

/// Turning an arbitrary picture into the charger's 240×240 JPEG.
#[cfg(feature = "image")]
pub mod picture {
    use super::{Picture, JPEG_QUALITY, MAX_JPEG, SIDE};
    use image::codecs::jpeg::JpegEncoder;
    use image::imageops::{self, FilterType};
    use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Rgb, RgbImage, RgbaImage};
    use std::fmt;
    use std::io::Cursor;

    /// How a picture that is not square becomes square.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Fit {
        /// Cut the middle square out (what LYJW131, djui, and silviot do).
        Crop,
        /// Shrink the whole picture to fit and fill the rest with black.
        Letterbox,
    }

    impl fmt::Display for Fit {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(match self {
                Fit::Crop => "crop",
                Fit::Letterbox => "letterbox",
            })
        }
    }

    /// The result of [`convert`].
    #[derive(Debug, Clone)]
    pub struct Converted {
        /// Format the input was read as.
        pub format: Option<ImageFormat>,
        /// Size of the input as stored, and after its EXIF orientation.
        pub stored_size: (u32, u32),
        pub upright_size: (u32, u32),
        /// Whether an EXIF orientation turned or flipped the picture.
        pub reoriented: bool,
        pub fit: Fit,
        /// The 240×240 pixels that were encoded.
        pub pixels: RgbImage,
        pub quality: u8,
        pub picture: Picture,
    }

    /// A decoded picture, already upright.
    #[derive(Debug, Clone)]
    pub struct Decoded {
        pub image: DynamicImage,
        pub format: Option<ImageFormat>,
        /// Size as stored, before the EXIF orientation.
        pub stored_size: (u32, u32),
        /// Whether an EXIF orientation turned or flipped it.
        pub reoriented: bool,
    }

    /// Read `bytes` in any format the `image` crate is built with, and turn
    /// it upright per its EXIF orientation (photos from phones are often
    /// stored sideways).
    pub fn decode(bytes: &[u8]) -> Result<Decoded, String> {
        let reader = ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| format!("cannot read the picture: {e}"))?;
        let format = reader.format();
        if format.is_none() {
            return Err(
                "unknown picture format (PNG, JPEG, GIF, BMP, and WebP are supported)".into(),
            );
        }
        let mut decoder = reader
            .into_decoder()
            .map_err(|e| format!("cannot decode the picture: {e}"))?;
        let orientation = decoder
            .orientation()
            .unwrap_or(image::metadata::Orientation::NoTransforms);
        let mut img = DynamicImage::from_decoder(decoder)
            .map_err(|e| format!("cannot decode the picture: {e}"))?;
        let stored = (img.width(), img.height());
        if stored.0 == 0 || stored.1 == 0 {
            return Err("the picture has no pixels".into());
        }
        let reoriented = orientation != image::metadata::Orientation::NoTransforms;
        img.apply_orientation(orientation);
        Ok(Decoded {
            image: img,
            format,
            stored_size: stored,
            reoriented,
        })
    }

    /// Put `rgba` on black (the screen's background), dropping alpha.
    fn on_black(rgba: &RgbaImage) -> RgbImage {
        RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
            let p = rgba.get_pixel(x, y).0;
            let a = u16::from(p[3]);
            let mul = |c: u8| ((u16::from(c) * a + 127) / 255) as u8;
            Rgb([mul(p[0]), mul(p[1]), mul(p[2])])
        })
    }

    /// The 240×240 pixels for `img`.
    pub fn render(img: &DynamicImage, fit: Fit) -> RgbImage {
        let (w, h) = (img.width(), img.height());
        match fit {
            Fit::Crop => {
                let side = w.min(h);
                let square = img.crop_imm((w - side) / 2, (h - side) / 2, side, side);
                let scaled = imageops::resize(&square.to_rgba8(), SIDE, SIDE, FilterType::Lanczos3);
                on_black(&scaled)
            }
            Fit::Letterbox => {
                // Scale the longer side to SIDE, keeping the aspect ratio.
                let (sw, sh) = if w >= h {
                    (
                        SIDE,
                        ((u64::from(h) * u64::from(SIDE) + u64::from(w) / 2) / u64::from(w)).max(1)
                            as u32,
                    )
                } else {
                    (
                        ((u64::from(w) * u64::from(SIDE) + u64::from(h) / 2) / u64::from(h)).max(1)
                            as u32,
                        SIDE,
                    )
                };
                let scaled = on_black(&imageops::resize(
                    &img.to_rgba8(),
                    sw,
                    sh,
                    FilterType::Lanczos3,
                ));
                let mut canvas = RgbImage::from_pixel(SIDE, SIDE, Rgb([0, 0, 0]));
                imageops::replace(
                    &mut canvas,
                    &scaled,
                    i64::from((SIDE - sw) / 2),
                    i64::from((SIDE - sh) / 2),
                );
                canvas
            }
        }
    }

    /// Baseline JPEG of `pixels` at `quality`.
    pub fn encode_jpeg(pixels: &RgbImage, quality: u8) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        JpegEncoder::new_with_quality(&mut out, quality)
            .encode_image(pixels)
            .map_err(|e| format!("cannot encode the JPEG: {e}"))?;
        Ok(out)
    }

    /// Qualities tried in turn until the JPEG fits [`MAX_JPEG`].
    pub const QUALITIES: [u8; 5] = [JPEG_QUALITY, 75, 65, 55, 45];

    /// Decode, turn upright, fit to 240×240, and encode.
    pub fn convert(bytes: &[u8], fit: Fit) -> Result<Converted, String> {
        let Decoded {
            image: img,
            format,
            stored_size,
            reoriented,
        } = decode(bytes)?;
        let upright_size = (img.width(), img.height());
        let pixels = render(&img, fit);
        let (picture, quality) = encode_fitting(&pixels, &QUALITIES)?;
        Ok(Converted {
            format,
            stored_size,
            upright_size,
            reoriented,
            fit,
            pixels,
            quality,
            picture,
        })
    }

    /// Qualities tried in turn for pictures with sharp edges, such as a QR
    /// code: high ones first, so that compression does not blur the edges.
    pub const SHARP_QUALITIES: [u8; 4] = [95, 90, 85, 75];

    /// Encode `pixels` at the first of `qualities` whose JPEG fits
    /// [`MAX_JPEG`]; returns it with the quality used.
    pub fn encode_fitting(pixels: &RgbImage, qualities: &[u8]) -> Result<(Picture, u8), String> {
        for &quality in qualities {
            let jpeg = encode_jpeg(pixels, quality)?;
            if jpeg.len() <= MAX_JPEG {
                let picture = Picture::new(jpeg).map_err(|e| e.to_string())?;
                return Ok((picture, quality));
            }
        }
        Err(format!(
            "the JPEG stays above {MAX_JPEG} bytes even at quality {}",
            qualities.last().copied().unwrap_or_default()
        ))
    }

    /// Encode a picture drawn at 240×240 (`rgb`: rows from the top, 3 bytes
    /// per pixel) at the first of `qualities` that fits; returns it with
    /// the quality used.
    pub fn encode_rgb(rgb: Vec<u8>, qualities: &[u8]) -> Result<(Picture, u8), String> {
        let pixels = RgbImage::from_raw(SIDE, SIDE, rgb)
            .ok_or_else(|| format!("the picture is not {SIDE}×{SIDE} RGB pixels"))?;
        encode_fitting(&pixels, qualities)
    }

    /// A PNG of what the charger will decode: the JPEG that would be sent,
    /// decoded again, so compression artefacts show too.
    pub fn preview_png(picture: &Picture) -> Result<Vec<u8>, String> {
        let img = image::load_from_memory_with_format(picture.jpeg(), ImageFormat::Jpeg)
            .map_err(|e| format!("cannot decode the JPEG again: {e}"))?;
        let mut out = Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(img.to_rgb8())
            .write_to(&mut out, ImageFormat::Png)
            .map_err(|e| format!("cannot encode the preview: {e}"))?;
        Ok(out.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{Cipher, GcmLayout};
    use crate::tlv::TypedValue;
    use std::collections::VecDeque;

    fn h(s: &str) -> Vec<u8> {
        hex::decode(s.replace(' ', "")).unwrap()
    }

    /// A fake JPEG of `len` bytes: the markers right, the middle a pattern.
    fn jpeg(len: usize) -> Vec<u8> {
        assert!(len >= 6);
        let mut v: Vec<u8> = (0..len)
            .map(|i| (i as u8).wrapping_mul(29).wrapping_add(7))
            .collect();
        v[..4].copy_from_slice(&[0xFF, 0xD8, 0xFF, 0xE0]);
        v[len - 2..].copy_from_slice(&[0xFF, 0xD9]);
        v
    }

    // -- bodies -----------------------------------------------------------

    /// djui/ankered's test vectors (id 0x5FE7, CRC 0x1DA2DDCA, time
    /// 1 700 000 000), which match LYJW131's recovered layout.
    #[test]
    fn select_body_matches_the_public_layout() {
        let b = select_body(0x5FE7, 0x1DA2_DDCA, 1_700_000_000);
        assert_eq!(b.len(), SELECT_LEN);
        let mut want = h("a1 01 21  a3 02 01 03  a4 05 04 e75f0000  a5 05 04 cadda21d  fd 11 00");
        want.extend_from_slice(b"SmallChargingUrl");
        want.extend_from_slice(&h("fe 05 03 00f15365"));
        assert_eq!(b, want);
    }

    #[test]
    fn start_body_matches_the_public_layout() {
        // LYJW131's official capture: 25 397 bytes in 163 chunks.
        let b = start_body(1, 2, 25_397, 163, 1_700_000_000);
        assert_eq!(b.len(), START_LEN);
        assert_eq!(
            b,
            h(
                "a1 01 21  a2 02 01 01  a3 05 04 01000000  a4 05 04 02000000  \
               a5 05 03 35630000  a6 02 01 0a  a7 03 02 9c00  a8 03 02 a300  fe 05 03 00f15365"
            )
        );
        assert_eq!(chunk_count(25_397), 163);
        assert_eq!(163 * CHUNK - 25_397, 31);
    }

    #[test]
    fn data_body_pads_and_has_no_timestamp() {
        let b = data_body(0x0102, &[0xFF, 0xD8]);
        assert_eq!(b.len(), DATA_LEN);
        assert_eq!(b[..10], h("a1 01 21 a2 03 02 02 01 a3 9d")[..]);
        assert_eq!(b[10], 0x04);
        assert_eq!(b[11..13], [0xFF, 0xD8]);
        assert!(b[13..].iter().all(|&x| x == 0));
        let full = data_body(7, &[0xAB; CHUNK]);
        assert_eq!(full.len(), DATA_LEN);
        assert!(full[11..].iter().all(|&x| x == 0xAB));
    }

    #[test]
    #[should_panic]
    fn data_body_refuses_an_oversized_chunk() {
        data_body(0, &[0; CHUNK + 1]);
    }

    #[test]
    fn switch_body_is_a_single_value_write() {
        assert_eq!(
            switch_body(true, 1),
            h("a1 01 21 a2 02 01 01 fe 04 01000000")
        );
        assert_eq!(
            switch_body(false, 1),
            h("a1 01 21 a2 02 01 00 fe 04 01000000")
        );
    }

    #[test]
    fn frames_fit_one_write_and_match_the_public_sizes() {
        // LYJW131: 73, 75, and 193 bytes on the wire.
        for (len, wire) in [(SELECT_LEN, 73), (START_LEN, 75), (DATA_LEN, 193)] {
            assert_eq!(len + GCM_TAG_LEN + OVERHEAD, wire);
        }
        let cfg = UploadConfig::a2687(295);
        assert!(cfg.max_plain() >= DATA_LEN);
        assert!(UploadConfig::a2687(23).max_plain() < DATA_LEN);
    }

    // -- replies, status, picture --------------------------------------------

    #[test]
    fn acks_parse() {
        let a = Ack::parse(&h("00 a1 01 31"));
        assert_eq!((a.result, a.next), (Some(0), None));
        let a = Ack::parse(&h("00 a1 01 31 a2 03 02 0a 00"));
        assert_eq!((a.result, a.next), (Some(0), Some(10)));
        // LYJW131: the last ack of a 59-chunk upload.
        let a = Ack::parse(&h("10 a1 01 31 a2 03 02 3b 00"));
        assert_eq!((a.result, a.next), (Some(0x10), Some(59)));
        assert_eq!(Ack::parse(&h("11 a1 01 31")).result, Some(0x11));
        // djui accepts an untyped u16 too.
        assert_eq!(Ack::parse(&h("00 a1 01 31 a2 02 0a 00")).next, Some(10));
        assert_eq!(Ack::parse(&[0x12]).result, Some(0x12));
        assert_eq!(Ack::parse(&[]), Ack::default());
    }

    #[test]
    fn current_picture_parses_typed_and_raw() {
        let raw = h("80 03 e7 5f 00 00 00 00 00 00");
        let c = Current::parse(&raw).unwrap();
        assert_eq!((c.flags, c.id), ([0x80, 0x03], 24551));
        let mut typed = vec![0x04];
        typed.extend_from_slice(&raw);
        assert_eq!(Current::parse(&typed).unwrap().id, 24551);
        assert_eq!(Current::parse(&raw[..9]), None);
        let tlvs = vec![Tlv::new(TAG_CURRENT, typed)];
        assert_eq!(Current::from_tlvs(&tlvs).unwrap().id, 0x5FE7);
        assert_eq!(c.to_string(), "id 24551 (flags 80 03)");
    }

    #[test]
    fn picture_checks_and_chunks() {
        assert_eq!(Picture::new(vec![]), Err(PictureError::Empty));
        assert_eq!(Picture::new(vec![1, 2, 3]), Err(PictureError::NotJpeg));
        assert!(matches!(
            Picture::new(jpeg(MAX_JPEG + 1)),
            Err(PictureError::TooLarge { .. })
        ));
        let p = Picture::new(jpeg(200)).unwrap();
        assert_eq!(p.chunks(), 2);
        assert_eq!(p.chunk(0).len(), 156);
        assert_eq!(p.chunk(1).len(), 44);
        assert_eq!(p.padding(), 112);
        assert_eq!(p.crc(), crc32(p.jpeg()));
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        let one = Picture::new(jpeg(156)).unwrap();
        assert_eq!((one.chunks(), one.padding()), (1, 0));
    }

    #[test]
    fn default_ids_stay_in_range() {
        for crc in [0, 1, 59_999, 60_000, u32::MAX, 0xC026_BFEF] {
            let id = default_id(crc);
            assert!((1000..61_000).contains(&id), "{id}");
        }
        assert_eq!(default_id(0), 1000);
        assert_eq!(default_id(60_001), 1001);
    }

    #[test]
    fn min_time_counts_only_unacked_chunks() {
        let cfg = UploadConfig::a2687(295);
        let base = cfg.after_select + cfg.after_start;
        // 163 chunks: 16 checkpoints plus the last are acked, 146 are paced.
        assert_eq!(cfg.min_time(163), base + cfg.chunk_interval * 146);
        assert_eq!(cfg.min_time(10), base + cfg.chunk_interval * 9);
        assert_eq!(cfg.min_time(1), base);
    }

    // -- the transfer against a fake charger --------------------------------

    #[derive(Default, Clone)]
    struct Faults {
        /// Result code of the select (default 0x11, "not here yet").
        select_code: Option<u8>,
        /// Ignore the first n selects / starts.
        silent_selects: usize,
        silent_starts: usize,
        refuse_start: Option<u8>,
        /// Drop the ack after this many chunks, once.
        drop_ack_at: Option<u16>,
        /// Answer 0x12 at this checkpoint, once.
        overrun_at: Option<u16>,
        /// Never ack anything.
        never_ack: bool,
        /// Ack this index instead of the right one, once.
        lie_next: Option<(u16, u16)>,
        /// Answer 0x10 at an early checkpoint.
        early_stored: bool,
        /// Final result 0x00 instead of 0x10.
        final_ok: bool,
        /// Refuse a chunk with this code.
        chunk_code: Option<(u16, u8)>,
    }

    struct FakeCharger {
        f: Faults,
        selected: Option<(u32, u32)>,
        id: u32,
        crc: u32,
        size: usize,
        count: u16,
        data: Vec<u8>,
        next: u16,
        transfers: usize,
        stored: Option<(u32, u32, Vec<u8>)>,
        out: Vec<(u16, Vec<u8>)>,
        last_unacked: Option<Duration>,
    }

    fn typed(t: &[Tlv], tag: u8) -> TypedValue {
        TypedValue::decode(find(t, tag).unwrap_or_else(|| panic!("{tag:02X} missing"))).unwrap()
    }

    fn u32_bytes(v: TypedValue) -> u32 {
        match v {
            TypedValue::Bytes(b) => u32::from_le_bytes(b.try_into().unwrap()),
            other => panic!("expected 4 bytes, got {other:?}"),
        }
    }

    impl FakeCharger {
        fn new(f: Faults) -> Self {
            FakeCharger {
                f,
                selected: None,
                id: 0,
                crc: 0,
                size: 0,
                count: 0,
                data: Vec::new(),
                next: 0,
                transfers: 0,
                stored: None,
                out: Vec::new(),
                last_unacked: None,
            }
        }

        fn reply(&mut self, op: u16, plain: Vec<u8>) {
            self.out.push((op | 0x0800, plain));
        }

        fn ack(&mut self, code: u8, next: Option<u16>) {
            let mut p = vec![code, 0xA1, 0x01, 0x31];
            if let Some(n) = next {
                p.extend_from_slice(&[0xA2, 3, 2]);
                p.extend_from_slice(&n.to_le_bytes());
            }
            self.reply(TRANSFER_DATA, p);
        }

        fn handle(&mut self, now: Duration, op: u16, plain: &[u8]) {
            let t = parse_tlvs(plain).unwrap();
            assert_eq!(find(&t, 0xA1), Some(&[0x21][..]));
            match op {
                SELECT => {
                    assert_eq!(plain.len(), SELECT_LEN);
                    assert_eq!(typed(&t, 0xA3), TypedValue::U8(3));
                    assert_eq!(typed(&t, 0xFD), TypedValue::Text(URL_PLACEHOLDER.into()));
                    assert!(matches!(typed(&t, 0xFE), TypedValue::U32(_)));
                    if self.f.silent_selects > 0 {
                        self.f.silent_selects -= 1;
                        return;
                    }
                    let id = u32_bytes(typed(&t, 0xA4));
                    let crc = u32_bytes(typed(&t, 0xA5));
                    self.selected = Some((id, crc));
                    let code = self.f.select_code.unwrap_or(result::NOT_ON_DEVICE);
                    self.reply(op, vec![code, 0xA1, 0x01, 0x31]);
                }
                TRANSFER_START => {
                    assert_eq!(plain.len(), START_LEN);
                    if self.f.silent_starts > 0 {
                        self.f.silent_starts -= 1;
                        return;
                    }
                    if let Some(code) = self.f.refuse_start {
                        self.reply(op, vec![code, 0xA1, 0x01, 0x31]);
                        return;
                    }
                    assert_eq!(typed(&t, 0xA2), TypedValue::U8(1));
                    self.id = u32_bytes(typed(&t, 0xA3));
                    self.crc = u32_bytes(typed(&t, 0xA4));
                    let TypedValue::U32(size) = typed(&t, 0xA5) else {
                        panic!("A5 is not a u32")
                    };
                    self.size = size as usize;
                    assert_eq!(typed(&t, 0xA6), TypedValue::U8(10));
                    assert_eq!(typed(&t, 0xA7), TypedValue::U16(156));
                    let TypedValue::U16(count) = typed(&t, 0xA8) else {
                        panic!("A8 is not a u16")
                    };
                    self.count = count;
                    assert_eq!(usize::from(count), self.size.div_ceil(CHUNK));
                    // The official order: the select names the same picture.
                    if let Some(sel) = self.selected {
                        assert_eq!(sel, (self.id, self.crc));
                    }
                    self.data.clear();
                    self.next = 0;
                    self.transfers += 1;
                    self.last_unacked = None;
                    self.reply(op, vec![0x00, 0xA1, 0x01, 0x31]);
                }
                TRANSFER_DATA => {
                    assert_eq!(plain.len(), DATA_LEN);
                    assert!(find(&t, 0xFE).is_none(), "chunks carry no timestamp");
                    let TypedValue::U16(index) = typed(&t, 0xA2) else {
                        panic!("A2 is not a u16")
                    };
                    let TypedValue::Bytes(chunk) = typed(&t, 0xA3) else {
                        panic!("A3 is not bytes")
                    };
                    assert_eq!(chunk.len(), CHUNK);
                    if let Some((at, code)) = self.f.chunk_code {
                        if index == at {
                            self.ack(code, Some(self.next));
                            return;
                        }
                    }
                    // Pacing: unacknowledged chunks at least 40 ms apart.
                    if let Some(prev) = self.last_unacked {
                        if now < prev + Duration::from_millis(40) {
                            self.ack(result::OVERRUN, Some(self.next));
                            return;
                        }
                    }
                    if index == self.next {
                        self.data.extend_from_slice(&chunk);
                        self.next += 1;
                    }
                    let n = self.next;
                    let checkpoint = n.is_multiple_of(ACK_EVERY) || n == self.count;
                    self.last_unacked = (!checkpoint).then_some(now);
                    if !checkpoint || self.f.never_ack {
                        return;
                    }
                    if self.f.drop_ack_at == Some(n) {
                        self.f.drop_ack_at = None;
                        return;
                    }
                    if self.f.overrun_at == Some(n) {
                        self.f.overrun_at = None;
                        self.ack(result::OVERRUN, Some(n));
                        return;
                    }
                    if let Some((at, lie)) = self.f.lie_next {
                        if at == n {
                            self.f.lie_next = None;
                            self.ack(0, Some(lie));
                            return;
                        }
                    }
                    if n == self.count {
                        let jpeg = self.data[..self.size].to_vec();
                        assert!(self.data[self.size..].iter().all(|&b| b == 0), "padding");
                        assert_eq!(crc32(&jpeg), self.crc, "the CRC covers the JPEG");
                        self.stored = Some((self.id, self.crc, jpeg));
                        let code = if self.f.final_ok { 0 } else { result::STORED };
                        self.ack(code, Some(n));
                    } else if self.f.early_stored {
                        self.ack(result::STORED, Some(n));
                    } else {
                        self.ack(0, Some(n));
                    }
                }
                other => panic!("the charger got an unexpected request {other:04X}"),
            }
        }
    }

    struct Harness {
        u: Upload,
        dev: FakeCharger,
        cipher: Cipher,
        now: Duration,
        inbox: VecDeque<(Duration, Vec<u8>)>,
        sent: Vec<(Duration, Packet)>,
        next_push: Duration,
        abort_after_data: Option<usize>,
    }

    impl Harness {
        fn new(p: Picture, f: Faults) -> Self {
            Harness {
                u: Upload::new(p, 1001, 1_700_000_000, UploadConfig::a2687(295)).unwrap(),
                dev: FakeCharger::new(f),
                cipher: Cipher::gcm_from_shared(&[9; 32], GcmLayout::NonceAad),
                now: Duration::ZERO,
                inbox: VecDeque::new(),
                sent: Vec::new(),
                next_push: Duration::from_millis(300),
                abort_after_data: None,
            }
        }

        fn data_sent(&self) -> usize {
            self.sent
                .iter()
                .filter(|(_, p)| matches!(p, Packet::Data { .. }))
                .count()
        }

        fn run(&mut self) -> Outcome {
            for _ in 0..1_000_000 {
                match self.u.poll(self.now) {
                    Action::Send(o) => {
                        assert_eq!(o.function, 0x0F);
                        if matches!(o.what, Packet::Data { .. })
                            && Some(self.data_sent()) == self.abort_after_data
                        {
                            self.u.abort();
                            continue;
                        }
                        self.sent.push((self.now, o.what));
                        let frame = Frame::request(
                            o.function,
                            o.opcode,
                            self.cipher.encrypt(&o.plain),
                            true,
                        );
                        let raw = frame.encode();
                        assert!(raw.len() <= 295 - 3, "{}-byte write", raw.len());
                        let wire = Frame::parse(&raw).unwrap();
                        let plain = self.cipher.decrypt(&wire.payload).unwrap();
                        self.dev.handle(self.now, wire.base_opcode(), &plain);
                        for (op, p) in self.dev.out.drain(..) {
                            let f = Frame {
                                b4: 3,
                                b5: 1,
                                function_type: 0x11,
                                opcode: [((op >> 8) as u8) | 0x40, op as u8],
                                payload: self.cipher.encrypt(&p),
                            };
                            self.inbox
                                .push_back((self.now + Duration::from_millis(20), f.encode()));
                        }
                    }
                    Action::Wait { until } => {
                        assert!(until > self.now, "wait into the past");
                        match self.inbox.front().map(|f| f.0) {
                            Some(at) if at <= until && at <= self.next_push => {
                                let (at, raw) = self.inbox.pop_front().unwrap();
                                self.now = self.now.max(at);
                                let f = Frame::parse(&raw).unwrap();
                                let plain = self.cipher.decrypt(&f.payload).unwrap();
                                self.u.on_frame(self.now, &f, &plain);
                            }
                            _ if self.next_push <= until => {
                                // The 1 Hz status push, which the upload ignores.
                                self.now = self.now.max(self.next_push);
                                self.next_push += Duration::from_secs(1);
                                let push =
                                    Frame::request(0x11, 0x0300, vec![0xA9, 2, 1, 80], false);
                                self.u.on_frame(self.now, &push, &push.payload.clone());
                            }
                            _ => self.now = until,
                        }
                    }
                    Action::Finished(o) => return o,
                }
            }
            panic!("the upload never finished");
        }
    }

    fn stored(o: &Outcome) -> bool {
        matches!(o, Outcome::Stored { .. })
    }

    #[test]
    fn full_upload_stores_the_picture() {
        let bytes = jpeg(25_397);
        let p = Picture::new(bytes.clone()).unwrap();
        let crc = p.crc();
        let mut hns = Harness::new(p, Faults::default());
        let o = hns.run();
        assert_eq!(
            o,
            Outcome::Stored {
                select_result: Some(0x11),
                final_result: 0x10
            }
        );
        assert_eq!(hns.dev.stored, Some((1001, crc, bytes)));
        assert_eq!(hns.dev.transfers, 1);
        // select, start, 163 chunks, nothing more
        assert_eq!(hns.sent.len(), 2 + 163);
        assert_eq!(hns.sent[0].1, Packet::Select);
        assert_eq!(hns.sent[1].1, Packet::Start);
        // 150 ms after the select reply, 200 ms after the start reply
        assert!(hns.sent[1].0 >= Duration::from_millis(20 + 150));
        assert!(hns.sent[2].0 >= hns.sent[1].0 + Duration::from_millis(20 + 200));
        // Pacing alone: 146 unacked chunks × 40 ms.
        assert!(hns.now >= UploadConfig::a2687(295).min_time(163));
        let ev = hns.u.take_events();
        assert!(ev.contains(&Event::StartAccepted { chunks: 163 }));
        assert!(ev.contains(&Event::Acked {
            next: 160,
            total: 163
        }));
        assert!(ev.contains(&Event::Stored { result: 0x10 }));
        assert_eq!(hns.u.progress().acked, 163);
    }

    #[test]
    fn small_pictures_and_exact_multiples() {
        for len in [6, 156, 157, 1560, 1561, 1716] {
            let bytes = jpeg(len);
            let mut hns = Harness::new(Picture::new(bytes.clone()).unwrap(), Faults::default());
            assert!(stored(&hns.run()), "{len}");
            assert_eq!(hns.dev.stored.as_ref().unwrap().2, bytes, "{len}");
        }
    }

    #[test]
    fn an_existing_id_and_a_plain_final_ack_are_accepted() {
        let f = Faults {
            select_code: Some(0),
            final_ok: true,
            ..Faults::default()
        };
        let mut hns = Harness::new(Picture::new(jpeg(3000)).unwrap(), f);
        assert_eq!(
            hns.run(),
            Outcome::Stored {
                select_result: Some(0),
                final_result: 0
            }
        );
    }

    #[test]
    fn without_select_first_it_starts_the_transfer() {
        let mut hns = Harness::new(Picture::new(jpeg(800)).unwrap(), Faults::default());
        hns.u = Upload::new(
            Picture::new(jpeg(800)).unwrap(),
            7,
            0,
            UploadConfig {
                select_first: false,
                ..UploadConfig::a2687(295)
            },
        )
        .unwrap();
        assert!(stored(&hns.run()));
        assert_eq!(hns.sent[0].1, Packet::Start);
        assert_eq!(hns.dev.stored.as_ref().unwrap().0, 7);
    }

    #[test]
    fn a_refused_select_stops_before_the_transfer() {
        let f = Faults {
            select_code: Some(0x04),
            ..Faults::default()
        };
        let mut hns = Harness::new(Picture::new(jpeg(800)).unwrap(), f);
        assert!(matches!(
            hns.run(),
            Outcome::Failed(UploadError::Refused { code: 0x04, .. })
        ));
        assert_eq!(hns.sent.len(), 1);
        assert_eq!(hns.data_sent(), 0);
    }

    #[test]
    fn an_unanswered_select_is_resent_then_given_up() {
        let f = Faults {
            silent_selects: 1,
            ..Faults::default()
        };
        let mut hns = Harness::new(Picture::new(jpeg(800)).unwrap(), f);
        assert!(stored(&hns.run()));
        assert_eq!(hns.sent[0].1, Packet::Select);
        assert_eq!(hns.sent[1].1, Packet::Select);
        assert_eq!(hns.sent[1].0, Duration::from_secs(6));

        let f = Faults {
            silent_selects: 99,
            ..Faults::default()
        };
        let mut hns = Harness::new(Picture::new(jpeg(800)).unwrap(), f);
        assert!(matches!(
            hns.run(),
            Outcome::Failed(UploadError::NoReply { .. })
        ));
        assert_eq!(hns.sent.len(), 3);
        assert_eq!(hns.data_sent(), 0);
    }

    #[test]
    fn a_refused_or_silent_start_sends_no_chunk() {
        let f = Faults {
            refuse_start: Some(0x04),
            ..Faults::default()
        };
        let mut hns = Harness::new(Picture::new(jpeg(800)).unwrap(), f);
        assert!(matches!(
            hns.run(),
            Outcome::Failed(UploadError::Refused { code: 0x04, .. })
        ));
        assert_eq!(hns.data_sent(), 0);

        let f = Faults {
            silent_starts: 99,
            ..Faults::default()
        };
        let mut hns = Harness::new(Picture::new(jpeg(800)).unwrap(), f);
        assert!(matches!(
            hns.run(),
            Outcome::Failed(UploadError::NoReply { .. })
        ));
        assert_eq!(hns.data_sent(), 0);
    }

    #[test]
    fn a_lost_ack_restarts_the_transfer() {
        let f = Faults {
            drop_ack_at: Some(20),
            ..Faults::default()
        };
        let mut hns = Harness::new(Picture::new(jpeg(5000)).unwrap(), f);
        assert!(stored(&hns.run()));
        assert_eq!(hns.dev.transfers, 2);
        let ev = hns.u.take_events();
        assert!(ev.iter().any(|e| matches!(
            e,
            Event::Restart {
                attempt: 1,
                at: 10,
                why: "no acknowledgement in time"
            }
        )));
        // 20 chunks, then all 33 again
        assert_eq!(hns.data_sent(), 20 + 33);
    }

    #[test]
    fn an_overrun_restarts_the_transfer() {
        let f = Faults {
            overrun_at: Some(10),
            ..Faults::default()
        };
        let mut hns = Harness::new(Picture::new(jpeg(5000)).unwrap(), f);
        assert!(stored(&hns.run()));
        assert_eq!(hns.dev.transfers, 2);
    }

    #[test]
    fn too_fast_chunks_would_be_an_overrun() {
        // The fake charger answers 0x12 to chunks closer than 40 ms; with a
        // shorter interval the upload restarts until it gives up.
        let p = Picture::new(jpeg(5000)).unwrap();
        let mut hns = Harness::new(p.clone(), Faults::default());
        hns.u = Upload::new(
            p,
            1001,
            0,
            UploadConfig {
                chunk_interval: Duration::from_millis(10),
                ..UploadConfig::a2687(295)
            },
        )
        .unwrap();
        assert!(matches!(
            hns.run(),
            Outcome::Failed(UploadError::Stalled { .. })
        ));
        assert_eq!(hns.dev.transfers, 3);
    }

    #[test]
    fn no_acks_at_all_stalls() {
        let f = Faults {
            never_ack: true,
            ..Faults::default()
        };
        let mut hns = Harness::new(Picture::new(jpeg(5000)).unwrap(), f);
        match hns.run() {
            Outcome::Failed(UploadError::Stalled { at, total, .. }) => {
                assert_eq!((at, total), (0, 33));
            }
            o => panic!("{o:?}"),
        }
        // three attempts of ten chunks each
        assert_eq!(hns.data_sent(), 30);
    }

    #[test]
    fn a_short_ack_restarts_and_a_long_one_fails() {
        let f = Faults {
            lie_next: Some((10, 8)),
            ..Faults::default()
        };
        let mut hns = Harness::new(Picture::new(jpeg(5000)).unwrap(), f);
        assert!(stored(&hns.run()));
        assert_eq!(hns.dev.transfers, 2);

        let f = Faults {
            lie_next: Some((10, 12)),
            ..Faults::default()
        };
        let mut hns = Harness::new(Picture::new(jpeg(5000)).unwrap(), f);
        assert!(matches!(
            hns.run(),
            Outcome::Failed(UploadError::Protocol(_))
        ));
    }

    #[test]
    fn stored_before_the_end_is_an_error() {
        let f = Faults {
            early_stored: true,
            ..Faults::default()
        };
        let mut hns = Harness::new(Picture::new(jpeg(5000)).unwrap(), f);
        assert!(matches!(
            hns.run(),
            Outcome::Failed(UploadError::Protocol(_))
        ));
    }

    #[test]
    fn a_refused_chunk_stops() {
        let f = Faults {
            chunk_code: Some((9, 0x04)),
            ..Faults::default()
        };
        let mut hns = Harness::new(Picture::new(jpeg(5000)).unwrap(), f);
        assert!(matches!(
            hns.run(),
            Outcome::Failed(UploadError::Refused { code: 0x04, .. })
        ));
    }

    #[test]
    fn abort_sends_nothing_more() {
        let mut hns = Harness::new(Picture::new(jpeg(5000)).unwrap(), Faults::default());
        hns.abort_after_data = Some(15);
        assert_eq!(hns.run(), Outcome::Aborted);
        assert_eq!(hns.data_sent(), 15);
        assert!(hns.u.is_finished());
        let p = hns.u.progress();
        assert_eq!((p.acked, p.total, p.started), (10, 33, true));
        assert_eq!(hns.u.poll(hns.now), Action::Finished(Outcome::Aborted));
    }

    #[test]
    fn plan_errors() {
        let p = Picture::new(jpeg(500)).unwrap();
        assert!(matches!(
            Upload::new(p.clone(), 0, 0, UploadConfig::a2687(295)),
            Err(UploadError::Plan(_))
        ));
        assert!(matches!(
            Upload::new(p, 5, 0, UploadConfig::a2687(150)),
            Err(UploadError::Plan(_))
        ));
    }

    #[test]
    fn unrelated_frames_are_ignored() {
        let mut u = Upload::new(
            Picture::new(jpeg(500)).unwrap(),
            5,
            0,
            UploadConfig::a2687(295),
        )
        .unwrap();
        assert!(matches!(
            u.poll(Duration::ZERO),
            Action::Send(Outgoing {
                what: Packet::Select,
                ..
            })
        ));
        // A request-shaped frame and a reply to another opcode change nothing.
        let push = Frame::request(0x11, SELECT, vec![], false);
        u.on_frame(Duration::ZERO, &push, &[0x00]);
        let mut other = Frame::request(0x11, 0x0204, vec![], false);
        other.opcode[0] |= 0x08;
        u.on_frame(Duration::ZERO, &other, &[0x00]);
        assert!(matches!(
            u.poll(Duration::from_secs(1)),
            Action::Wait { .. }
        ));
    }

    // -- conversion ----------------------------------------------------------

    #[cfg(feature = "image")]
    mod conversion {
        use super::super::picture::{convert, decode, encode_jpeg, preview_png, render, Fit};
        use super::super::*;
        use image::{DynamicImage, ImageFormat, Rgb, RgbImage, Rgba, RgbaImage};
        use std::io::Cursor;

        fn png(img: DynamicImage) -> Vec<u8> {
            let mut c = Cursor::new(Vec::new());
            img.write_to(&mut c, ImageFormat::Png).unwrap();
            c.into_inner()
        }

        /// 480×240: left half red, right half blue.
        fn wide() -> DynamicImage {
            DynamicImage::ImageRgb8(RgbImage::from_fn(480, 240, |x, _| {
                if x < 240 {
                    Rgb([255, 0, 0])
                } else {
                    Rgb([0, 0, 255])
                }
            }))
        }

        fn near(a: Rgb<u8>, b: [u8; 3]) -> bool {
            a.0.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 12)
        }

        #[test]
        fn crop_takes_the_middle_square() {
            let px = render(&wide(), Fit::Crop);
            assert_eq!(px.dimensions(), (240, 240));
            // The middle square of the wide picture: red left, blue right.
            assert!(near(*px.get_pixel(10, 120), [255, 0, 0]));
            assert!(near(*px.get_pixel(229, 120), [0, 0, 255]));
        }

        #[test]
        fn letterbox_keeps_everything_on_black() {
            let px = render(&wide(), Fit::Letterbox);
            assert_eq!(px.dimensions(), (240, 240));
            // 240×120 band in the middle, black above and below.
            assert_eq!(*px.get_pixel(120, 5), Rgb([0, 0, 0]));
            assert_eq!(*px.get_pixel(120, 234), Rgb([0, 0, 0]));
            assert!(near(*px.get_pixel(10, 120), [255, 0, 0]));
            assert!(near(*px.get_pixel(230, 120), [0, 0, 255]));
            // A tall picture gets bars left and right.
            let tall = DynamicImage::ImageRgb8(RgbImage::from_pixel(100, 400, Rgb([0, 255, 0])));
            let px = render(&tall, Fit::Letterbox);
            assert_eq!(*px.get_pixel(5, 120), Rgb([0, 0, 0]));
            assert!(near(*px.get_pixel(120, 120), [0, 255, 0]));
        }

        #[test]
        fn transparency_goes_on_black() {
            let img = DynamicImage::ImageRgba8(RgbaImage::from_fn(10, 10, |x, _| {
                if x < 5 {
                    Rgba([255, 255, 255, 0])
                } else {
                    Rgba([255, 255, 255, 255])
                }
            }));
            let px = render(&img, Fit::Crop);
            assert!(near(*px.get_pixel(5, 120), [0, 0, 0]));
            assert!(near(*px.get_pixel(234, 120), [255, 255, 255]));
        }

        #[test]
        fn convert_gives_a_baseline_240_jpeg_and_its_crc() {
            let c = convert(&png(wide()), Fit::Crop).unwrap();
            assert_eq!(c.format, Some(ImageFormat::Png));
            assert_eq!((c.stored_size, c.upright_size), ((480, 240), (480, 240)));
            assert!(!c.reoriented);
            assert_eq!(c.quality, 85);
            let j = c.picture.jpeg();
            assert_eq!(j[..3], [0xFF, 0xD8, 0xFF]);
            assert_eq!(c.picture.crc(), crc32(j));
            // Baseline (SOF0), not progressive (SOF2).
            assert!(j.windows(2).any(|w| w == [0xFF, 0xC0]));
            assert!(!j.windows(2).any(|w| w == [0xFF, 0xC2]));
            let back = image::load_from_memory(j).unwrap();
            assert_eq!((back.width(), back.height()), (240, 240));
            // The same input always gives the same bytes.
            assert_eq!(convert(&png(wide()), Fit::Crop).unwrap().picture, c.picture);
        }

        /// Pins the encoder's output for a known picture. An `image` crate
        /// upgrade may change these numbers; check the preview then and
        /// update them.
        #[test]
        fn known_picture_known_bytes() {
            let img = DynamicImage::ImageRgb8(RgbImage::from_fn(240, 240, |x, y| {
                Rgb([
                    x as u8,
                    y as u8,
                    if (x / 20 + y / 20) % 2 == 0 { 255 } else { 0 },
                ])
            }));
            let px = render(&img, Fit::Crop);
            assert_eq!(px.as_raw()[..6], [0, 0, 255, 1, 0, 255]);
            let jpeg = encode_jpeg(&px, 85).unwrap();
            let p = Picture::new(jpeg).unwrap();
            assert_eq!(
                (p.len(), p.crc()),
                (KNOWN_LEN, KNOWN_CRC),
                "{} {:08x}",
                p.len(),
                p.crc()
            );
        }

        const KNOWN_LEN: usize = 14_551;
        const KNOWN_CRC: u32 = 0x8A65_A7DB;

        #[test]
        fn exif_orientation_is_applied() {
            // A JPEG of a 20×10 picture (left red, right blue) with EXIF
            // orientation 6 ("rotate 90° clockwise to view").
            let src = RgbImage::from_fn(20, 10, |x, _| {
                if x < 10 {
                    Rgb([255, 0, 0])
                } else {
                    Rgb([0, 0, 255])
                }
            });
            let mut jpeg = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95)
                .encode_image(&src)
                .unwrap();
            // APP1 Exif, big-endian TIFF, one IFD entry: 0x0112 SHORT 1 = 6.
            let tiff: Vec<u8> = [
                &b"MM\x00\x2A\x00\x00\x00\x08"[..],
                &[0x00, 0x01],
                &[
                    0x01, 0x12, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01, 0x00, 0x06, 0x00, 0x00,
                ],
                &[0x00, 0x00, 0x00, 0x00],
            ]
            .concat();
            let mut app1 = b"Exif\x00\x00".to_vec();
            app1.extend_from_slice(&tiff);
            let mut seg = vec![0xFF, 0xE1];
            seg.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
            seg.extend_from_slice(&app1);
            let mut with_exif = jpeg[..2].to_vec();
            with_exif.extend_from_slice(&seg);
            with_exif.extend_from_slice(&jpeg[2..]);

            let d = decode(&with_exif).unwrap();
            assert_eq!(d.stored_size, (20, 10));
            assert!(d.reoriented);
            let img = d.image;
            assert_eq!((img.width(), img.height()), (10, 20));
            // Turned clockwise: the left (red) half is now on top.
            let rgb = img.to_rgb8();
            assert!(near(*rgb.get_pixel(5, 2), [255, 0, 0]));
            assert!(near(*rgb.get_pixel(5, 17), [0, 0, 255]));
        }

        #[test]
        fn preview_is_the_decoded_jpeg() {
            let c = convert(&png(wide()), Fit::Letterbox).unwrap();
            let p = preview_png(&c.picture).unwrap();
            assert_eq!(p[..8], *b"\x89PNG\r\n\x1a\n");
            let back = image::load_from_memory_with_format(&p, ImageFormat::Png)
                .unwrap()
                .to_rgb8();
            assert_eq!(back.dimensions(), (240, 240));
            assert!(near(*back.get_pixel(120, 5), [0, 0, 0]));
            assert!(near(*back.get_pixel(10, 120), [255, 0, 0]));
        }

        #[test]
        fn bad_input_is_an_error() {
            assert!(convert(b"not a picture", Fit::Crop).is_err());
            assert!(convert(&[], Fit::Crop).is_err());
        }
    }
}
