//! `probe <MAC>`: connect, enumerate GATT, run the handshake step by step.

use crate::ble::{self, flags_string, uuid_2215, uuid_8c85, uuid_label, BoxError};
use crate::decode::{
    self, frame_header, hex, response_status, response_tlvs, spaced_hex, tlv_lines,
};
use crate::safety;
use crate::state::{self, UserIdSource};
use crate::{FragLayout, GcmOrder, ProbeArgs, Scheme, StatusBodyArg, Step, WriteMode};
use bluer::gatt::remote::{Characteristic, CharacteristicWriteRequest};
use bluer::gatt::WriteOp;
use bluer::{Address, Device, Session};
use futures::StreamExt;
use prime_proto::crypto::{self, Cipher, EcdhKeyPair, GcmLayout, ShortKeyPolicy};
use prime_proto::frag::{FragmentLayout, Reassembler};
use prime_proto::frame::FUNCTION_SESSION;
use prime_proto::opcodes::*;
use prime_proto::requests::{self, Flavor, StatusBody};
use prime_proto::status::BleStatus;
use prime_proto::tlv::{self, Tlv};
use prime_proto::{Frame, FrameAssembler};
use std::collections::{BTreeMap, VecDeque};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;
use tokio::time::Instant;

const LOG_KEEP: usize = 16;

enum Rx {
    Chunk(Vec<u8>),
    Frame(Frame, Vec<u8>),
    Note(String),
    Ended,
}

struct Conn {
    _session: Session,
    device: Device,
    write: Characteristic,
    write_op: WriteOp,
    mtu: usize,
    rx: mpsc::UnboundedReceiver<Rx>,
}

#[derive(Debug)]
enum Fail {
    /// Could not get as far as talking to the charger.
    Setup(String),
    /// A handshake step failed.
    Step { step: Step, reason: String },
    /// No reply to the step (used by `auto` to fall back).
    NoReply { step: Step },
}

impl From<BoxError> for Fail {
    fn from(e: BoxError) -> Self {
        Fail::Setup(e.to_string())
    }
}

impl From<bluer::Error> for Fail {
    fn from(e: bluer::Error) -> Self {
        Fail::Setup(e.to_string())
    }
}

enum Wait {
    /// Return at the first frame answering the request.
    Reply,
    /// Listen for the whole duration; return the answering frame if any.
    Listen(Duration),
}

struct Reply {
    frame: Frame,
    plain: Option<Vec<u8>>,
    status: Option<BleStatus>,
    tlvs: Vec<Tlv>,
}

struct StepRecord {
    step: &'static str,
    outcome: String,
}

#[derive(Default)]
struct Facts {
    name: Option<String>,
    rssi: Option<i16>,
    service: Option<String>,
    write_flags: Option<String>,
    notify_flags: Option<String>,
    att_mtu: Option<usize>,
    device_mtu: Option<String>,
    flags_a3: Option<u8>,
    flags_a5: Option<u8>,
    flags_a6: Option<u8>,
    serial: Option<String>,
    serial_raw: Option<Vec<u8>>,
    ble_mac: Option<String>,
    scheme_used: Option<String>,
    pushes: BTreeMap<u16, usize>,
}

struct Probe {
    args: ProbeArgs,
    user_id: String,
    user_id_note: String,
    user_supplied: bool,
    timeout: Duration,
    gcm: GcmLayout,
    cipher: Cipher,
    cipher_label: String,
    /// Earlier ciphers, tried when the current one fails to decrypt.
    known: Vec<(String, Cipher)>,
    conn: Option<Conn>,
    log: VecDeque<String>,
    steps: Vec<StepRecord>,
    facts: Facts,
}

fn now() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0)
}

fn step_name(s: Step) -> &'static str {
    match s {
        Step::Connect => "connect 00 01",
        Step::Negotiate => "negotiate 00 03",
        Step::Info => "basic info 00 29",
        Step::Setcap => "set capability 00 05",
        Step::Keyx => "key exchange 00 21",
        Step::Session => "session 00 22",
        Step::Auth => "identity 00 27",
        Step::Bind => "bind 00 23",
        Step::Status => "status 02 00/02 0A",
    }
}

pub async fn run(args: ProbeArgs) -> ExitCode {
    let (user_id, user_id_note, user_supplied) = match &args.user_id {
        Some(u) if !u.is_empty() => (
            u.clone(),
            "supplied with --user-id / $ANKER_USER_ID".to_string(),
            true,
        ),
        _ => {
            let (id, src) = state::default_user_id();
            let note = match src {
                UserIdSource::Saved(p) => format!("random default, reused from {}", p.display()),
                UserIdSource::Generated(p) => format!(
                    "random default, newly generated and saved to {}",
                    p.display()
                ),
                UserIdSource::Ephemeral(why) => format!("random default, NOT saved ({why})"),
            };
            (id, note, false)
        }
    };
    let gcm = match args.gcm_order {
        GcmOrder::NonceAad => GcmLayout::NonceAad,
        GcmOrder::Swapped => GcmLayout::Swapped,
    };
    let mut p = Probe {
        timeout: Duration::from_secs(args.timeout.max(1)),
        args,
        user_id,
        user_id_note,
        user_supplied,
        gcm,
        cipher: Cipher::Plain,
        cipher_label: "plaintext".into(),
        known: Vec::new(),
        conn: None,
        log: VecDeque::new(),
        steps: Vec::new(),
        facts: Facts::default(),
    };
    let result = p.main().await;
    if let Some(c) = &p.conn {
        let _ = c.device.disconnect().await;
    }
    p.finish(result)
}

impl Probe {
    fn stop_after(&self, s: Step) -> bool {
        self.args.stop_after == Some(s)
    }

    fn record(&mut self, s: Step, outcome: impl Into<String>) {
        let outcome = outcome.into();
        println!("   => {}: {}", step_name(s), outcome);
        self.steps.push(StepRecord {
            step: step_name(s),
            outcome,
        });
    }

    fn remember(&mut self, line: String) {
        if self.log.len() == LOG_KEEP {
            self.log.pop_front();
        }
        self.log.push_back(line);
    }

    fn set_cipher(&mut self, label: &str, c: Cipher) {
        if !self.cipher.is_plain() {
            self.known
                .insert(0, (self.cipher_label.clone(), self.cipher.clone()));
        }
        println!("   cipher now: {label}: {}", c.describe());
        self.cipher = c;
        self.cipher_label = label.to_string();
    }

    async fn main(&mut self) -> Result<(), Fail> {
        println!(
            "prime-probe {} (read-only; see `prime-probe allowlist`)",
            env!("CARGO_PKG_VERSION")
        );
        println!("user-id: {}  [{}]", self.user_id, self.user_id_note);
        if !self.user_supplied {
            println!(
                "         (A random ID is expected to get no or limited data. For a persistent session pass\n          your Anker account ID with --user-id; see README.)"
            );
        }
        self.connect().await?;
        let r = match self.args.scheme {
            Scheme::Secure => self.flow_secure().await,
            Scheme::Ecdh => self.flow_plain(Some(Scheme::Ecdh)).await,
            Scheme::Aes => self.flow_plain(Some(Scheme::Aes)).await,
            Scheme::Auto => match self.flow_secure().await {
                Err(Fail::NoReply {
                    step: Step::Connect,
                }) => {
                    println!();
                    println!("** auto: no answer to the fixed-key AES-GCM connect; falling back to the plaintext handshake (§4.2).");
                    self.cipher = Cipher::Plain;
                    self.cipher_label = "plaintext".into();
                    self.flow_plain(None).await
                }
                other => other,
            },
        };
        match r {
            Err(Fail::NoReply { step }) => Err(Fail::Step {
                step,
                reason: format!("no reply within {} s", self.timeout.as_secs()),
            }),
            other => other,
        }
    }

    // ------------------------------------------------------------------
    // BLE setup

    async fn connect(&mut self) -> Result<(), Fail> {
        let addr: Address =
            self.args.mac.parse().map_err(|_| {
                Fail::Setup(format!("{:?} is not a Bluetooth address", self.args.mac))
            })?;
        let (session, adapter) = ble::adapter().await?;
        println!("adapter: {} ({})", adapter.name(), adapter.address().await?);
        println!("discovering {addr} ...");
        ble::discover_until_found(
            &adapter,
            addr,
            Duration::from_secs(self.args.connect_timeout),
        )
        .await?;
        let device = adapter.device(addr)?;
        self.facts.name = device.name().await.ok().flatten();
        self.facts.rssi = device.rssi().await.ok().flatten();
        println!(
            "device: {addr} name={:?} rssi={:?}",
            self.facts.name, self.facts.rssi
        );

        let mut last_err = String::new();
        for attempt in 1..=3 {
            if device.is_connected().await.unwrap_or(false) {
                break;
            }
            println!("connecting (attempt {attempt}) ...");
            match tokio::time::timeout(
                Duration::from_secs(self.args.connect_timeout),
                device.connect(),
            )
            .await
            {
                Ok(Ok(())) => break,
                Ok(Err(e)) => last_err = e.to_string(),
                Err(_) => last_err = "timed out".into(),
            }
            println!("   connect failed: {last_err}");
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        if !device.is_connected().await.unwrap_or(false) {
            return Err(Fail::Setup(format!(
                "could not connect: {last_err} (is the phone app still connected? only one BLE central at a time)"
            )));
        }
        println!("connected; resolving GATT services ...");
        let services = tokio::time::timeout(Duration::from_secs(20), device.services())
            .await
            .map_err(|_| Fail::Setup("GATT service discovery timed out".into()))??;

        let mut write = None;
        let mut notify = None;
        println!("GATT database:");
        for s in &services {
            let su = s.uuid().await?;
            println!(
                "  service {} primary={}",
                uuid_label(&su),
                s.primary().await.unwrap_or(false)
            );
            let zx = su == uuid_8c85(1) || su == uuid_2215(1);
            if zx {
                self.facts.service = Some(uuid_label(&su));
            }
            for c in s.characteristics().await? {
                let cu = c.uuid().await?;
                let flags = c.flags().await?;
                let mtu = c.mtu().await.ok();
                println!(
                    "    char {}  flags [{}]{}",
                    uuid_label(&cu),
                    flags_string(&flags),
                    mtu.map(|m| format!("  mtu {m}")).unwrap_or_default()
                );
                if zx && (cu == uuid_8c85(2) || cu == uuid_2215(2)) {
                    self.facts.write_flags = Some(flags_string(&flags));
                    write = Some((c.clone(), flags));
                }
                if zx && (cu == uuid_8c85(3) || cu == uuid_2215(3)) {
                    self.facts.notify_flags = Some(flags_string(&flags));
                    notify = Some(c.clone());
                }
            }
        }
        let (write, wflags) = write.ok_or_else(|| {
            Fail::Setup("no ZX write characteristic (8c850002-... / 22150002-...) found".into())
        })?;
        let notify = notify
            .ok_or_else(|| Fail::Setup("no ZX notify characteristic (...0003) found".into()))?;

        let mtu = write.mtu().await.unwrap_or(23);
        self.facts.att_mtu = Some(mtu);
        let write_op =
            if self.args.write_mode == WriteMode::Command && wflags.write_without_response {
                WriteOp::Command
            } else {
                WriteOp::Request
            };
        println!(
            "using write type {write_op:?}, ATT MTU {mtu} (max write-without-response payload {})",
            mtu.saturating_sub(3)
        );

        let layout = match self.args.frag_layout {
            FragLayout::IndexTotal => FragmentLayout::IndexTotal,
            FragLayout::TotalIndex => FragmentLayout::TotalIndex,
        };
        let stream = notify.notify().await?;
        println!("subscribed to notifications on ...0003");
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            futures::pin_mut!(stream);
            let mut asm = FrameAssembler::new();
            let mut re = Reassembler::new(layout);
            while let Some(chunk) = stream.next().await {
                let frames = asm.feed(&chunk);
                if !(frames.len() == 1 && frames[0] == chunk) {
                    let _ = tx.send(Rx::Chunk(chunk.clone()));
                }
                for raw in frames {
                    match Frame::parse_ignoring_checksum(&raw) {
                        Ok((f, ok)) => {
                            if !ok {
                                let _ = tx
                                    .send(Rx::Note(format!("checksum mismatch on {}", hex(&raw))));
                            }
                            match re.feed(f) {
                                Ok(Some(full)) => {
                                    let _ = tx.send(Rx::Frame(full, raw));
                                }
                                Ok(None) => {
                                    let _ = tx.send(Rx::Note(format!(
                                        "fragment buffered: {}",
                                        hex(&raw)
                                    )));
                                }
                                Err(e) => {
                                    let _ = tx.send(Rx::Note(format!(
                                        "fragment error {e}: {}",
                                        hex(&raw)
                                    )));
                                }
                            }
                        }
                        Err(e) => {
                            let _ = tx
                                .send(Rx::Note(format!("unparseable frame ({e}): {}", hex(&raw))));
                        }
                    }
                }
            }
            let _ = tx.send(Rx::Ended);
        });
        self.conn = Some(Conn {
            _session: session,
            device,
            write,
            write_op,
            mtu,
            rx,
        });
        Ok(())
    }

    // ------------------------------------------------------------------
    // Frame I/O

    async fn send(
        &mut self,
        step: Step,
        function_type: u8,
        opcode: u16,
        plain: &[u8],
    ) -> Result<(), Fail> {
        let encrypt = !self.cipher.is_plain();
        let payload = self.cipher.encrypt(plain);
        let frame = Frame::request(function_type, opcode, payload, encrypt);
        safety::check_frame(&frame).map_err(|e| Fail::Step {
            step,
            reason: e.to_string(),
        })?;
        let raw = frame.encode();
        println!();
        println!(">> TX {} {}", step_name(step), frame_header(&frame));
        println!(
            "   plaintext ({}): {}",
            self.cipher_label,
            spaced_hex(plain)
        );
        if let Ok(tlvs) = tlv::parse_tlvs(plain) {
            for l in tlv_lines(&tlvs, |_, _| None) {
                println!("     {l}");
            }
        }
        println!("   wire {} B: {}", raw.len(), hex(&raw));
        self.remember(format!(
            "TX {:04X} wire={} plain={}",
            opcode,
            hex(&raw),
            hex(plain)
        ));

        let conn = self
            .conn
            .as_ref()
            .ok_or_else(|| Fail::Setup("not connected".into()))?;
        let mut op = conn.write_op;
        if op == WriteOp::Command && raw.len() > conn.mtu.saturating_sub(3) {
            println!(
                "   (frame exceeds MTU-3 = {}; using write-with-response / long write)",
                conn.mtu - 3
            );
            op = WriteOp::Request;
        }
        let req = CharacteristicWriteRequest {
            op_type: op,
            ..Default::default()
        };
        conn.write
            .write_ext(&raw, &req)
            .await
            .map_err(|e| Fail::Step {
                step,
                reason: format!("GATT write failed: {e}"),
            })?;
        Ok(())
    }

    /// Decrypt with the current cipher, then earlier ones; also try skipping a
    /// leading byte (an extra prefix some firmware puts on multi-part reports).
    fn open(&self, f: &Frame) -> Option<(Vec<u8>, String)> {
        if !f.is_encrypted() {
            return Some((f.payload.clone(), "plaintext".into()));
        }
        let mut cands: Vec<(&str, &Cipher)> = vec![(self.cipher_label.as_str(), &self.cipher)];
        cands.extend(self.known.iter().map(|(l, c)| (l.as_str(), c)));
        for (label, c) in &cands {
            if c.is_plain() {
                continue;
            }
            if let Ok(p) = c.decrypt(&f.payload) {
                return Some((p, label.to_string()));
            }
        }
        for (label, c) in &cands {
            if c.is_plain() || f.payload.len() < 2 {
                continue;
            }
            if let Ok(p) = c.decrypt(&f.payload[1..]) {
                return Some((
                    p,
                    format!("{label}, after skipping prefix byte {:02x}", f.payload[0]),
                ));
            }
        }
        None
    }

    fn render_rx(&mut self, f: Frame, raw: &[u8]) -> Reply {
        println!("<< RX {}", frame_header(&f));
        println!("   wire {} B: {}", raw.len(), hex(raw));
        let base = f.base_opcode();
        let opened = self.open(&f);
        let mut reply = Reply {
            frame: f,
            plain: None,
            status: None,
            tlvs: Vec::new(),
        };
        match opened {
            None => {
                println!(
                    "   !! could not decrypt with any known key ({} tried)",
                    1 + self.known.len()
                );
                self.remember(format!("RX {:04X} wire={} (undecryptable)", base, hex(raw)));
            }
            Some((plain, how)) => {
                if reply.frame.is_encrypted() {
                    println!("   decrypted with {how}");
                }
                println!("   plaintext {} B: {}", plain.len(), spaced_hex(&plain));
                self.remember(format!(
                    "RX {:04X} wire={} plain={}",
                    base,
                    hex(raw),
                    hex(&plain)
                ));
                reply.status = response_status(&plain);
                if let Some(s) = reply.status {
                    println!("   status: {s}");
                }
                reply.tlvs = response_tlvs(&plain).unwrap_or_default();
                if reply.tlvs.is_empty() && !plain.is_empty() {
                    println!("   (payload does not parse as a TLV list)");
                }
                let handshake = base < 0x0100;
                for l in tlv_lines(&reply.tlvs, |t, v| {
                    if handshake {
                        decode::handshake_label(base, t, v)
                    } else {
                        decode::status_label(t, v)
                    }
                }) {
                    println!("     {l}");
                }
                reply.plain = Some(plain);
            }
        }
        reply
    }

    async fn next_rx(&mut self, deadline: Instant) -> Option<Rx> {
        let conn = self.conn.as_mut()?;
        tokio::time::timeout_at(deadline, conn.rx.recv())
            .await
            .ok()
            .flatten()
    }

    /// Handle one received item; returns a reply if it is a frame.
    fn handle(&mut self, item: Rx) -> Result<Option<Reply>, Fail> {
        match item {
            Rx::Chunk(c) => {
                println!("   ~ notify chunk {} B: {}", c.len(), hex(&c));
                Ok(None)
            }
            Rx::Note(n) => {
                println!("   ~ {n}");
                Ok(None)
            }
            Rx::Ended => Err(Fail::Setup(
                "notification stream ended: the charger disconnected".into(),
            )),
            Rx::Frame(f, raw) => {
                let r = self.render_rx(f, &raw);
                *self
                    .facts
                    .pushes
                    .entry(r.frame.opcode_without_crypto())
                    .or_default() += 1;
                Ok(Some(r))
            }
        }
    }

    async fn exchange(
        &mut self,
        step: Step,
        function_type: u8,
        opcode: u16,
        plain: Vec<u8>,
        wait: Wait,
    ) -> Result<Option<Reply>, Fail> {
        self.send(step, function_type, opcode, &plain).await?;
        let (deadline, stop_on_reply) = match wait {
            Wait::Reply => (Instant::now() + self.timeout, true),
            Wait::Listen(d) => (Instant::now() + d, false),
        };
        let mut answer = None;
        while let Some(item) = self.next_rx(deadline).await {
            if let Some(r) = self.handle(item)? {
                if r.frame.base_opcode() == opcode && answer.is_none() {
                    answer = Some(r);
                    if stop_on_reply {
                        break;
                    }
                }
            }
        }
        if answer.is_none() {
            println!("   (no reply to {:04X} within the wait)", opcode);
        }
        Ok(answer)
    }

    async fn listen(&mut self, d: Duration) -> Result<(), Fail> {
        let deadline = Instant::now() + d;
        while let Some(item) = self.next_rx(deadline).await {
            self.handle(item)?;
        }
        Ok(())
    }

    /// A reply must exist, be decryptable, and not carry a failure status.
    fn require(&mut self, step: Step, r: Option<Reply>) -> Result<Reply, Fail> {
        let r = r.ok_or(Fail::NoReply { step })?;
        if r.plain.is_none() {
            return Err(Fail::Step {
                step,
                reason: format!(
                    "reply {:02X} {:02X} could not be decrypted (try --gcm-order swapped or another --scheme)",
                    r.frame.opcode[0], r.frame.opcode[1]
                ),
            });
        }
        if let Some(s) = r.status {
            if !s.is_success() {
                return Err(Fail::Step {
                    step,
                    reason: format!("device refused with status {s}"),
                });
            }
        }
        Ok(r)
    }

    fn status_text(r: &Reply) -> String {
        match (r.plain.is_some(), r.status) {
            (false, _) => "reply not decryptable".into(),
            (true, Some(s)) => format!(
                "reply {:02X} {:02X}, status {s}",
                r.frame.opcode[0], r.frame.opcode[1]
            ),
            (true, None) => format!(
                "reply {:02X} {:02X}, no status byte",
                r.frame.opcode[0], r.frame.opcode[1]
            ),
        }
    }

    // ------------------------------------------------------------------
    // Step helpers shared by the flows

    fn note_negotiation(&mut self, r: &Reply) {
        let t = &r.tlvs;
        self.facts.device_mtu = tlv::find(t, 0xA2).map(spaced_hex);
        self.facts.flags_a3 = tlv::find(t, 0xA3).and_then(|v| v.first().copied());
        self.facts.flags_a5 = tlv::find(t, 0xA5).and_then(|v| v.first().copied());
        self.facts.flags_a6 = tlv::find(t, 0xA6).and_then(|v| v.first().copied());
    }

    fn negotiation_summary(&self) -> String {
        let f = |v: Option<u8>| v.map(|b| format!("{b:#04x}")).unwrap_or("-".into());
        let secure = [
            self.facts.flags_a3,
            self.facts.flags_a5,
            self.facts.flags_a6,
        ]
        .iter()
        .flatten()
        .any(|b| b & 0x40 != 0);
        format!(
            "device MTU [{}], A3={} A5={} A6={}, bit6 (secure/encrypt) {}",
            self.facts.device_mtu.clone().unwrap_or("-".into()),
            f(self.facts.flags_a3),
            f(self.facts.flags_a5),
            f(self.facts.flags_a6),
            if secure { "set somewhere" } else { "clear" }
        )
    }

    fn note_info(&mut self, r: &Reply) {
        if let Some(v) = tlv::find(&r.tlvs, 0xA4) {
            self.facts.serial = Some(
                String::from_utf8_lossy(v)
                    .trim_matches(char::from(0))
                    .to_string(),
            );
            self.facts.serial_raw = Some(v.to_vec());
        }
        if let Some(v) = tlv::find(&r.tlvs, 0xA5) {
            self.facts.ble_mac = decode::mac_string(v).or_else(|| Some(spaced_hex(v)));
        }
    }

    fn info_summary(&self) -> String {
        format!(
            "serial {:?}, BLE MAC {}",
            self.facts.serial.clone().unwrap_or_default(),
            self.facts.ble_mac.clone().unwrap_or("-".into())
        )
    }

    async fn key_exchange(&mut self, gcm_session: bool) -> Result<(), Fail> {
        let kp = EcdhKeyPair::generate(&mut rand::rngs::OsRng);
        let xy = kp.public_xy();
        let r = self
            .exchange(
                Step::Keyx,
                FUNCTION_SESSION,
                GET_PUBLIC_KEY,
                requests::public_key(&xy),
                Wait::Reply,
            )
            .await?;
        let r = self.require(Step::Keyx, r)?;
        let peer = r
            .tlvs
            .iter()
            .find(|t| t.tag == 0xA1 && (t.value.len() == 64 || t.value.len() == 65))
            .map(|t| t.value.clone())
            .ok_or_else(|| Fail::Step {
                step: Step::Keyx,
                reason: "reply has no 64-byte public key in A1".into(),
            })?;
        let shared = kp.shared_x(&peer).map_err(|e| Fail::Step {
            step: Step::Keyx,
            reason: format!("device public key: {e}"),
        })?;
        println!("   ECDH shared secret (x): {}", hex(&shared));
        if gcm_session {
            self.set_cipher(
                "ECDH session GCM",
                Cipher::gcm_from_shared(&shared, self.gcm),
            );
        } else {
            self.set_cipher("ECDH session CBC", Cipher::cbc_from_shared(&shared));
        }
        self.record(
            Step::Keyx,
            "OK, device public key received, session key derived",
        );
        Ok(())
    }

    async fn session_0022(&mut self) -> Result<(), Fail> {
        let r = self
            .exchange(
                Step::Session,
                FUNCTION_SESSION,
                GET_AES_KEY,
                requests::session_0022(now()),
                Wait::Listen(Duration::from_millis(1500)),
            )
            .await?;
        match r {
            None => self.record(
                Step::Session,
                "sent; no reply (public A2687 work expects none)",
            ),
            Some(r) => {
                let t = Self::status_text(&r);
                if r.status.is_some_and(|s| !s.is_success()) {
                    self.record(Step::Session, format!("REFUSED: {t}"));
                    return Err(Fail::Step {
                        step: Step::Session,
                        reason: t,
                    });
                }
                self.record(Step::Session, t);
            }
        }
        Ok(())
    }

    async fn identity(&mut self) -> Result<(), Fail> {
        let before: usize = self.facts.pushes.values().sum();
        let r = self
            .exchange(
                Step::Auth,
                FUNCTION_SESSION,
                IDENTITY,
                requests::identity(now(), &self.user_id),
                Wait::Listen(Duration::from_millis(2500)),
            )
            .await?;
        let after: usize = self.facts.pushes.values().sum();
        let others = after - before - usize::from(r.is_some());
        match r {
            None => self.record(
                Step::Auth,
                format!("sent; no direct reply; {others} other frame(s) arrived in 2.5 s"),
            ),
            Some(r) => {
                let t = Self::status_text(&r);
                if r.status.is_some_and(|s| !s.is_success()) {
                    self.record(Step::Auth, format!("REFUSED: {t}"));
                    return Err(Fail::Step {
                        step: Step::Auth,
                        reason: format!("{t} (with user-id {})", state::mask(&self.user_id)),
                    });
                }
                self.record(Step::Auth, format!("{t}; {others} other frame(s) in 2.5 s"));
            }
        }
        Ok(())
    }

    async fn tail(&mut self) -> Result<(), Fail> {
        if self.stop_after(Step::Auth) {
            return Ok(());
        }
        if self.args.try_bind {
            let body = requests::bind(now(), &self.user_id, &self.args.bind_a3);
            let r = self
                .exchange(Step::Bind, FUNCTION_SESSION, BIND, body, Wait::Reply)
                .await?;
            match r {
                None => {
                    self.record(Step::Bind, "no reply");
                    return Err(Fail::NoReply { step: Step::Bind });
                }
                Some(r) => {
                    let t = Self::status_text(&r);
                    match r.status {
                        Some(BleStatus::AccountVerifyFailed) => {
                            self.record(
                                Step::Bind,
                                format!("REFUSED with accountVerifyFailed: {t}"),
                            );
                            return Err(Fail::Step {
                                step: Step::Bind,
                                reason: "accountVerifyFailed: the charger rejects this user ID for binding".into(),
                            });
                        }
                        Some(s) if !s.is_success() => {
                            self.record(Step::Bind, format!("REFUSED: {t}"));
                            return Err(Fail::Step {
                                step: Step::Bind,
                                reason: format!("refused with {s}"),
                            });
                        }
                        _ => self.record(Step::Bind, format!("ACCEPTED? {t}")),
                    }
                }
            }
        } else {
            self.record(Step::Bind, "skipped (pass --try-bind to send 00 23)");
        }
        if self.stop_after(Step::Bind) {
            return Ok(());
        }
        if !self.args.try_status {
            self.record(Step::Status, "skipped (pass --try-status)");
            println!();
            println!("listening 3 s for unsolicited frames ...");
            self.listen(Duration::from_secs(3)).await?;
            return Ok(());
        }
        let body = match self.args.status_body {
            StatusBodyArg::Public => StatusBody::Public,
            StatusBodyArg::Doc => StatusBody::Doc,
        };
        let fnt = self.args.status_function;
        let r = self
            .exchange(
                Step::Status,
                fnt,
                GET_ALL_INFO,
                requests::get_all_info(body, now()),
                Wait::Reply,
            )
            .await?;
        let s0200 = match &r {
            None => "02 00: no reply".to_string(),
            Some(r) => format!("02 00: {} with {} TLVs", Self::status_text(r), r.tlvs.len()),
        };
        let r = self
            .exchange(
                Step::Status,
                fnt,
                REALTIME,
                requests::realtime(now(), &self.user_id),
                Wait::Listen(Duration::from_secs(2)),
            )
            .await?;
        let s020a = match &r {
            None => "02 0A: no direct reply".to_string(),
            Some(r) => format!("02 0A: {} with {} TLVs", Self::status_text(r), r.tlvs.len()),
        };
        println!();
        println!(
            "listening {} s for pushes (03 00 is the A2687's 1 Hz stream) ...",
            self.args.listen
        );
        self.listen(Duration::from_secs(self.args.listen)).await?;
        let push = self
            .facts
            .pushes
            .iter()
            .filter(|(op, _)| (**op >> 8) & !0x08 == 0x03)
            .map(|(op, n)| format!("{op:04X} x{n}"))
            .collect::<Vec<_>>();
        self.record(
            Step::Status,
            format!(
                "{s0200}; {s020a}; pushes: {}",
                if push.is_empty() {
                    "none".into()
                } else {
                    push.join(", ")
                }
            ),
        );
        Ok(())
    }

    // ------------------------------------------------------------------
    // Flows

    /// A2687 flow (public work): everything GCM with the fixed key until ECDH.
    async fn flow_secure(&mut self) -> Result<(), Fail> {
        println!();
        println!(
            "=== scheme: secure (fixed-key AES-GCM handshake, ECDH, GCM session; {:?}) ===",
            self.gcm
        );
        self.facts.scheme_used = Some(format!("secure (gcm {:?})", self.gcm));
        self.set_cipher("fixed initial GCM key", Cipher::secure_initial(self.gcm));
        let t1 = now();
        let uid = self.user_id.clone();

        let r = self
            .exchange(
                Step::Connect,
                FUNCTION_SESSION,
                CONNECT,
                requests::connect(Flavor::A2687, t1, &uid),
                Wait::Reply,
            )
            .await?;
        if r.as_ref().is_some_and(|r| r.plain.is_none()) && self.args.scheme == Scheme::Auto {
            // Answered, but not in a way we can read: let auto try plaintext.
            self.record(
                Step::Connect,
                "reply not decryptable with the fixed GCM key",
            );
            return Err(Fail::NoReply {
                step: Step::Connect,
            });
        }
        let r = match self.require(Step::Connect, r) {
            Err(Fail::NoReply { step }) => {
                self.record(Step::Connect, "no reply to GCM connect");
                return Err(Fail::NoReply { step });
            }
            other => other?,
        };
        self.record(Step::Connect, format!("OK, {}", Self::status_text(&r)));
        if self.stop_after(Step::Connect) {
            return Ok(());
        }

        let r = self
            .exchange(
                Step::Negotiate,
                FUNCTION_SESSION,
                NEGOTIATE,
                requests::negotiate(Flavor::A2687, t1, &uid),
                Wait::Reply,
            )
            .await?;
        let r = self.require(Step::Negotiate, r)?;
        self.note_negotiation(&r);
        let s = self.negotiation_summary();
        self.record(Step::Negotiate, format!("OK, {s}"));
        if self.stop_after(Step::Negotiate) {
            return Ok(());
        }

        let r = self
            .exchange(
                Step::Info,
                FUNCTION_SESSION,
                BASIC_INFO,
                requests::basic_info(Flavor::A2687, t1, &uid),
                Wait::Reply,
            )
            .await?;
        let r = self.require(Step::Info, r)?;
        self.note_info(&r);
        let s = self.info_summary();
        self.record(Step::Info, format!("OK, {s}"));
        if self.stop_after(Step::Info) {
            return Ok(());
        }

        let r = self
            .exchange(
                Step::Setcap,
                FUNCTION_SESSION,
                SET_CAPABILITY,
                requests::set_capability(Flavor::A2687, now(), &uid, 0),
                Wait::Reply,
            )
            .await?;
        let r = self.require(Step::Setcap, r)?;
        self.record(Step::Setcap, format!("OK, {}", Self::status_text(&r)));
        if self.stop_after(Step::Setcap) {
            return Ok(());
        }

        self.key_exchange(true).await?;
        if self.stop_after(Step::Keyx) {
            return Ok(());
        }
        self.session_0022().await?;
        if self.stop_after(Step::Session) {
            return Ok(());
        }
        self.identity().await?;
        self.tail().await
    }

    /// Plaintext handshake (§4.1 / legacy A2687 capture), then the scheme
    /// `forced` or chosen from the negotiation flags.
    async fn flow_plain(&mut self, forced: Option<Scheme>) -> Result<(), Fail> {
        println!();
        println!("=== plaintext handshake (doc flavour, A2 = user ID) ===");
        let t1 = now();
        let uid = self.user_id.clone();

        let r = self
            .exchange(
                Step::Connect,
                FUNCTION_SESSION,
                CONNECT,
                requests::connect(Flavor::Doc, t1, &uid),
                Wait::Reply,
            )
            .await?;
        let r = self.require(Step::Connect, r)?;
        self.record(
            Step::Connect,
            format!("OK (plaintext), {}", Self::status_text(&r)),
        );
        if self.stop_after(Step::Connect) {
            return Ok(());
        }

        let r = self
            .exchange(
                Step::Negotiate,
                FUNCTION_SESSION,
                NEGOTIATE,
                requests::negotiate(Flavor::Doc, t1, &uid),
                Wait::Reply,
            )
            .await?;
        let r = self.require(Step::Negotiate, r)?;
        self.note_negotiation(&r);
        let bit = |v: Option<u8>| v.is_some_and(|b| b & 0x40 != 0);
        // Secure if A6 bit 6 (or A3 bit 6 on
        // models with the secure flag), ECDH if A3 bit 6, else AES V1.
        let chosen = forced.unwrap_or(if bit(self.facts.flags_a6) {
            Scheme::Secure
        } else if bit(self.facts.flags_a3) {
            Scheme::Ecdh
        } else {
            Scheme::Aes
        });
        let s = self.negotiation_summary();
        self.record(Step::Negotiate, format!("OK, {s}; scheme -> {chosen:?}"));
        if self.stop_after(Step::Negotiate) {
            return Ok(());
        }

        let r = self
            .exchange(
                Step::Info,
                FUNCTION_SESSION,
                BASIC_INFO,
                requests::basic_info(Flavor::Doc, t1, &uid),
                Wait::Reply,
            )
            .await?;
        let r = self.require(Step::Info, r)?;
        self.note_info(&r);
        let s = self.info_summary();
        self.record(Step::Info, format!("OK, {s}"));
        if self.stop_after(Step::Info) {
            return Ok(());
        }

        let auth = if chosen == Scheme::Aes {
            0
        } else {
            self.args.auth_type
        };
        let r = self
            .exchange(
                Step::Setcap,
                FUNCTION_SESSION,
                SET_CAPABILITY,
                requests::set_capability(Flavor::Doc, now(), &uid, auth),
                Wait::Reply,
            )
            .await?;
        let r = self.require(Step::Setcap, r)?;
        self.record(Step::Setcap, format!("OK, {}", Self::status_text(&r)));
        if self.stop_after(Step::Setcap) {
            return Ok(());
        }

        match chosen {
            Scheme::Ecdh | Scheme::Auto => {
                self.facts.scheme_used = Some("ecdh (plaintext handshake, CBC session)".into());
                self.key_exchange(false).await?;
                if self.stop_after(Step::Keyx) {
                    return Ok(());
                }
                self.session_0022().await?;
                if self.stop_after(Step::Session) {
                    return Ok(());
                }
                self.identity().await?;
            }
            Scheme::Secure => {
                self.facts.scheme_used = Some(format!(
                    "secure after plaintext negotiation (gcm {:?})",
                    self.gcm
                ));
                self.set_cipher("fixed initial GCM key", Cipher::secure_initial(self.gcm));
                self.key_exchange(true).await?;
                if self.stop_after(Step::Keyx) {
                    return Ok(());
                }
                self.session_0022().await?;
                if self.stop_after(Step::Session) {
                    return Ok(());
                }
                self.identity().await?;
            }
            Scheme::Aes => {
                self.facts.scheme_used =
                    Some("aes v1 (userId/serial CBC, 00 22 session key)".into());
                let policy = if self.args.aes_zero_pad {
                    ShortKeyPolicy::ZeroPad
                } else {
                    ShortKeyPolicy::Error
                };
                let serial = self.facts.serial_raw.clone().unwrap_or_default();
                let c = crypto::aes_v1_initial(&uid, &serial, policy).map_err(|e| Fail::Step {
                    step: Step::Keyx,
                    reason: format!("AES V1 initial key: {e} (try --aes-zero-pad)"),
                })?;
                self.set_cipher("AES V1 initial (userId/serial)", c);
                self.record(
                    Step::Keyx,
                    "AES V1: initial key from user ID, IV from serial (no frame)",
                );
                if self.stop_after(Step::Keyx) {
                    return Ok(());
                }
                let body = requests::get_aes_key_v1(
                    now(),
                    &uid,
                    &requests::A2687_0022_A3,
                    &self.args.aes_timezone,
                );
                let r = self
                    .exchange(
                        Step::Session,
                        FUNCTION_SESSION,
                        GET_AES_KEY,
                        body,
                        Wait::Reply,
                    )
                    .await?;
                let r = self.require(Step::Session, r)?;
                let key = tlv::find(&r.tlvs, 0xA1)
                    .map(<[u8]>::to_vec)
                    .ok_or_else(|| Fail::Step {
                        step: Step::Session,
                        reason: "00 22 reply has no A1 session key".into(),
                    })?;
                let c = crypto::aes_v1_session(&key, &serial, policy).map_err(|e| Fail::Step {
                    step: Step::Session,
                    reason: e.to_string(),
                })?;
                self.set_cipher("AES V1 session", c);
                self.record(Step::Session, format!("OK, session key {}", hex(&key)));
                if self.stop_after(Step::Session) {
                    return Ok(());
                }
                self.record(Step::Auth, "skipped (AES V1 has no 00 27)");
            }
        }
        self.tail().await
    }

    // ------------------------------------------------------------------

    fn finish(&self, result: Result<(), Fail>) -> ExitCode {
        let (code, verdict) = match &result {
            Ok(()) => (
                ExitCode::SUCCESS,
                "OK (all requested steps ran)".to_string(),
            ),
            Err(Fail::Setup(e)) => {
                eprintln!("setup failed: {e}");
                ble::hint(e);
                (
                    ExitCode::from(2),
                    format!("FAILED before the handshake: {e}"),
                )
            }
            Err(Fail::Step { step, reason }) => (
                ExitCode::from(1),
                format!("FAILED at {}: {reason}", step_name(*step)),
            ),
            Err(Fail::NoReply { step }) => (
                ExitCode::from(1),
                format!(
                    "FAILED at {}: no reply within {} s",
                    step_name(*step),
                    self.timeout.as_secs()
                ),
            ),
        };
        if result.is_err() && !self.log.is_empty() {
            println!();
            println!("---- last frames ----");
            for l in &self.log {
                println!("{l}");
            }
        }
        let f = &self.facts;
        println!();
        println!("===== prime-probe summary (paste from here) =====");
        println!(
            "prime-probe {}  args: {}",
            env!("CARGO_PKG_VERSION"),
            self.args_line()
        );
        println!(
            "device: {} name={:?} rssi={:?}",
            self.args.mac,
            f.name.clone().unwrap_or_default(),
            f.rssi
        );
        println!(
            "gatt: service={} write=[{}] notify=[{}] att_mtu={}",
            f.service.clone().unwrap_or("NOT FOUND".into()),
            f.write_flags.clone().unwrap_or_default(),
            f.notify_flags.clone().unwrap_or_default(),
            f.att_mtu.map(|m| m.to_string()).unwrap_or("-".into())
        );
        println!(
            "user-id: {} ({})",
            state::mask(&self.user_id),
            if self.user_supplied {
                "supplied"
            } else {
                "random default"
            }
        );
        println!(
            "scheme used: {}",
            f.scheme_used.clone().unwrap_or("-".into())
        );
        for s in &self.steps {
            println!("  {:<22} {}", s.step, s.outcome);
        }
        if !f.pushes.is_empty() {
            let all = f
                .pushes
                .iter()
                .map(|(op, n)| format!("{op:04X}x{n}"))
                .collect::<Vec<_>>()
                .join(" ");
            println!("frames received by opcode: {all}");
        }
        println!("result: {verdict}");
        println!("===== end of summary =====");
        code
    }

    fn args_line(&self) -> String {
        fn n<T: clap::ValueEnum>(v: &T) -> String {
            v.to_possible_value()
                .map(|p| p.get_name().to_string())
                .unwrap_or_default()
        }
        let a = &self.args;
        let mut v = vec![format!("--scheme {}", n(&a.scheme))];
        if let Some(s) = a.stop_after {
            v.push(format!("--stop-after {}", n(&s)));
        }
        if a.try_bind {
            v.push("--try-bind".into());
        }
        if a.try_status {
            v.push(format!(
                "--try-status --status-function {} --status-body {}",
                a.status_function,
                n(&a.status_body)
            ));
        }
        v.push(format!(
            "--gcm-order {} --frag-layout {} --write-mode {} --timeout {}",
            n(&a.gcm_order),
            n(&a.frag_layout),
            n(&a.write_mode),
            a.timeout
        ));
        v.join(" ")
    }
}
