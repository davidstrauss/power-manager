//! An established, encrypted session with one charger.

use crate::allowlist::{Allowlist, Refused};
use crate::link::{hex, ConnectOptions, Link, LinkEvent, Trace};
use bluer::Address;
use prime_proto::a2687;
use prime_proto::crypto::{Cipher, EcdhKeyPair};
use prime_proto::handshake::{DeviceInfo, Handshake, HandshakeError, Step};
use prime_proto::status::BleStatus;
use prime_proto::tlv::Tlv;
use prime_proto::{opcodes, reply, Frame};
use std::collections::VecDeque;
use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::Instant;

#[derive(Debug)]
pub enum Error {
    /// The Bluetooth adapter is off.
    AdapterOff,
    /// BlueZ / D-Bus failure.
    Bluetooth(String),
    /// The charger did not show up in a scan: out of range, unpowered, or
    /// connected to another central (the phone app).
    NotFound(Address),
    /// Seen, but the connection failed.
    ConnectFailed(String),
    /// A handshake step was refused or answered unusably.
    Handshake(HandshakeError),
    /// A required reply did not arrive.
    NoReply(Step),
    Protocol(String),
    /// The link dropped.
    Disconnected,
    /// The allowlist refused a frame (a bug in the caller).
    Safety(Refused),
}

impl Error {
    pub(crate) fn bluetooth(e: impl fmt::Display) -> Self {
        Error::Bluetooth(e.to_string())
    }

    /// The charger refused this account ID (it is bound to another one).
    pub fn is_account_refusal(&self) -> bool {
        matches!(self, Error::Handshake(h) if h.is_account_refusal())
    }

    /// The charger could not be found.
    pub fn is_out_of_range(&self) -> bool {
        matches!(self, Error::NotFound(_))
    }

    /// A short hint for common setup problems.
    pub fn hint(&self) -> Option<&'static str> {
        match self {
            Error::AdapterOff => Some("Switch Bluetooth on in Settings."),
            Error::NotFound(_) | Error::ConnectFailed(_) => Some(
                "Make sure the charger is plugged in and nearby, and fully close the Anker app \
                 on your phone (the charger accepts one Bluetooth connection at a time).",
            ),
            Error::Bluetooth(s) => {
                let l = s.to_lowercase();
                if l.contains("auth") || l.contains("access denied") || l.contains("rejected") {
                    Some(
                        "The system D-Bus refused the connection. In rootless Podman run with \
                         --userns=keep-id and --security-opt label=disable, and mount \
                         /run/dbus/system_bus_socket.",
                    )
                } else if l.contains("serviceunknown") || l.contains("org.bluez") {
                    Some("Is bluetoothd running (systemctl status bluetooth)?")
                } else if l.contains("no such file") || l.contains("system_bus_socket") {
                    Some("Is /run/dbus/system_bus_socket available (mounted into the container)?")
                } else {
                    None
                }
            }
            _ if self.is_account_refusal() => Some(
                "The charger is bound to a different ID. Use the Anker account that owns it, \
                 or reset the charger and bind it to this ID.",
            ),
            _ => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::AdapterOff => write!(f, "the Bluetooth adapter is off"),
            Error::Bluetooth(s) => write!(f, "Bluetooth error: {s}"),
            Error::NotFound(a) => write!(f, "charger {a} not found nearby"),
            Error::ConnectFailed(s) => write!(f, "could not connect: {s}"),
            Error::Handshake(h) => write!(f, "{h}"),
            Error::NoReply(s) => write!(f, "no reply to {s}"),
            Error::Protocol(s) => write!(f, "protocol error: {s}"),
            Error::Disconnected => write!(f, "the charger disconnected"),
            Error::Safety(r) => write!(f, "{r}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<Refused> for Error {
    fn from(r: Refused) -> Self {
        Error::Safety(r)
    }
}

impl From<HandshakeError> for Error {
    fn from(h: HandshakeError) -> Self {
        Error::Handshake(h)
    }
}

/// A frame received from the charger, decrypted and parsed.
#[derive(Clone, Debug)]
pub struct Incoming {
    pub frame: Frame,
    /// `None` if no known cipher opened it.
    pub plain: Option<Vec<u8>>,
    /// Leading status byte of a reply.
    pub status: Option<BleStatus>,
    pub tlvs: Vec<Tlv>,
}

impl Incoming {
    fn new(frame: Frame, ciphers: &[&Cipher]) -> Self {
        let plain = reply::open(&frame, ciphers);
        let status = plain.as_deref().and_then(reply::status);
        let tlvs = plain.as_deref().and_then(reply::tlvs).unwrap_or_default();
        Incoming {
            frame,
            plain,
            status,
            tlvs,
        }
    }

    /// Opcode without flag bits (a `4A 00` reply gives `0x0200`).
    pub fn opcode(&self) -> u16 {
        self.frame.base_opcode()
    }

    pub fn is_reply_to(&self, opcode: u16) -> bool {
        self.frame.is_response() && self.opcode() == opcode
    }

    /// A device push (`03 xx`).
    pub fn is_push(&self) -> bool {
        !self.frame.is_response() && self.opcode() >> 8 == 0x03
    }

    /// Decoded A2687 status fields, if the frame carries any.
    pub fn a2687_status(&self) -> Option<a2687::Status> {
        let s = a2687::Status::from_tlvs(&self.tlvs);
        (!s.is_empty()).then_some(s)
    }

    /// One line for logs: opcode, status, and plaintext.
    pub fn describe(&self) -> String {
        let f = &self.frame;
        let status = self
            .status
            .map(|s| format!(" status {s}"))
            .unwrap_or_default();
        match &self.plain {
            Some(p) => format!(
                "<< RX {:02X} {:02X} ({}){status} plain={}",
                f.opcode[0],
                f.opcode[1],
                opcodes::name(f.base_opcode()),
                hex(p)
            ),
            None => format!(
                "<< RX {:02X} {:02X} ({}) undecryptable wire={}",
                f.opcode[0],
                f.opcode[1],
                opcodes::name(f.base_opcode()),
                hex(&f.payload)
            ),
        }
    }
}

fn now() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0)
}

pub struct Session {
    link: Link,
    cipher: Cipher,
    previous: Option<Cipher>,
    allow: Allowlist,
    info: DeviceInfo,
    identity_status: Option<BleStatus>,
    backlog: VecDeque<Incoming>,
    trace: Option<Trace>,
}

/// How long to listen after the two steps that may stay unanswered.
const TIME_ZONE_LISTEN: Duration = Duration::from_millis(1500);
const IDENTITY_LISTEN: Duration = Duration::from_millis(2500);

struct HandshakeOutcome {
    hs: Handshake,
    early: Vec<Frame>,
    identity_status: Option<BleStatus>,
}

impl Session {
    /// Connect to `addr` and run the A2687 handshake with the account ID
    /// `user_id`. `progress` is called before each step.
    pub async fn establish(
        addr: Address,
        user_id: &str,
        allow: Allowlist,
        opts: &ConnectOptions,
        mut progress: impl FnMut(Step),
    ) -> Result<Session, Error> {
        let mut link = Link::open(addr, opts).await?;
        match run_handshake(&mut link, user_id, allow, opts, &mut progress).await {
            Ok(out) => {
                let cipher = out.hs.cipher().clone();
                let previous = out.hs.reply_ciphers().get(1).map(|c| (*c).clone());
                let mut s = Session {
                    info: out.hs.info().clone(),
                    link,
                    cipher,
                    previous,
                    allow,
                    identity_status: out.identity_status,
                    backlog: VecDeque::new(),
                    trace: opts.trace.clone(),
                };
                let early: Vec<Incoming> = out.early.into_iter().map(|f| s.incoming(f)).collect();
                s.backlog.extend(early);
                Ok(s)
            }
            Err(e) => {
                link.close().await;
                Err(e)
            }
        }
    }

    pub fn info(&self) -> &DeviceInfo {
        &self.info
    }

    /// The name the device advertised (the A2687 advertises its serial
    /// number; some firmware a generic name), if BlueZ saw one.
    pub fn advert_name(&self) -> Option<&str> {
        self.link.advert_name()
    }

    /// The link's ATT MTU. One write carries at most `att_mtu() - 3` bytes.
    pub fn att_mtu(&self) -> usize {
        self.link.mtu()
    }

    /// Status of the `00 27` reply, if one came. Not a success only when
    /// [`ConnectOptions::tolerate_identity_refusal`] was set.
    pub fn identity_status(&self) -> Option<BleStatus> {
        self.identity_status
    }

    fn trace(&self, s: &str) {
        if let Some(t) = &self.trace {
            t(s);
        }
    }

    /// Encrypt and write one request. The allowlist is checked first.
    pub async fn send(&self, function: u8, opcode: u16, plain: &[u8]) -> Result<(), Error> {
        let frame = Frame::request(function, opcode, self.cipher.encrypt(plain), true);
        self.allow.check(&frame)?;
        let raw = frame.encode();
        self.trace(&format!(
            ">> TX {:02X} {:02X} ({}) fn={function:#04x} plain={} wire={}",
            frame.opcode[0],
            frame.opcode[1],
            opcodes::name(opcode),
            hex(plain),
            hex(&raw)
        ));
        self.link.write(&raw).await
    }

    /// The next frame from the charger, or `Ok(None)` after `timeout`.
    pub async fn recv(&mut self, timeout: Duration) -> Result<Option<Incoming>, Error> {
        if let Some(i) = self.backlog.pop_front() {
            return Ok(Some(i));
        }
        match tokio::time::timeout(timeout, self.link.rx.recv()).await {
            Err(_) => Ok(None),
            Ok(None) | Ok(Some(LinkEvent::Ended)) => Err(Error::Disconnected),
            Ok(Some(LinkEvent::Frame(f))) => Ok(Some(self.incoming(f))),
        }
    }

    fn incoming(&self, f: Frame) -> Incoming {
        let ciphers: Vec<&Cipher> = [Some(&self.cipher), self.previous.as_ref()]
            .into_iter()
            .flatten()
            .collect();
        let i = Incoming::new(f, &ciphers);
        self.trace(&i.describe());
        i
    }

    /// Send a request and wait up to `timeout` for its reply. Other frames
    /// that arrive meanwhile are kept for [`Session::recv`].
    pub async fn request(
        &mut self,
        function: u8,
        opcode: u16,
        plain: &[u8],
        timeout: Duration,
    ) -> Result<Option<Incoming>, Error> {
        self.send(function, opcode, plain).await?;
        let deadline = Instant::now() + timeout;
        let mut others = Vec::new();
        let mut answer = None;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            match tokio::time::timeout(left, self.link.rx.recv()).await {
                Err(_) => break,
                Ok(None) | Ok(Some(LinkEvent::Ended)) => {
                    self.backlog.extend(others);
                    return Err(Error::Disconnected);
                }
                Ok(Some(LinkEvent::Frame(f))) => {
                    let i = self.incoming(f);
                    if i.is_reply_to(opcode) {
                        answer = Some(i);
                        break;
                    }
                    others.push(i);
                }
            }
        }
        self.backlog.extend(others);
        Ok(answer)
    }

    pub async fn close(self) {
        self.link.close().await;
    }
}

async fn run_handshake(
    link: &mut Link,
    user_id: &str,
    allow: Allowlist,
    opts: &ConnectOptions,
    progress: &mut impl FnMut(Step),
) -> Result<HandshakeOutcome, Error> {
    let trace = |s: String| {
        if let Some(t) = &opts.trace {
            t(&s);
        }
    };
    let mut hs = Handshake::new(user_id, EcdhKeyPair::generate(&mut rand::rngs::OsRng));
    let mut early = Vec::new();
    let mut identity_status = None;
    while let Some(req) = hs.next_request(now()) {
        progress(req.step);
        let frame = Frame::request(
            req.function,
            req.opcode,
            hs.cipher().encrypt(&req.plain),
            true,
        );
        allow.check(&frame)?;
        let raw = frame.encode();
        trace(format!(
            ">> TX {:02X} {:02X} {} plain={} wire={}",
            frame.opcode[0],
            frame.opcode[1],
            req.step,
            hex(&req.plain),
            hex(&raw)
        ));
        link.write(&raw).await?;
        let wait = match req.step {
            Step::TimeZone => TIME_ZONE_LISTEN,
            Step::Identity => IDENTITY_LISTEN,
            _ => opts.reply_timeout,
        };
        let deadline = Instant::now() + wait;
        let mut answered = false;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let ev = match tokio::time::timeout(left, link.rx.recv()).await {
                Err(_) => break,
                Ok(ev) => ev,
            };
            let f = match ev {
                None | Some(LinkEvent::Ended) => return Err(Error::Disconnected),
                Some(LinkEvent::Frame(f)) => f,
            };
            if f.is_response() && f.base_opcode() == req.opcode {
                let plain = reply::open(&f, &hs.reply_ciphers()).ok_or_else(|| {
                    Error::Protocol(format!("could not decrypt the reply to {}", req.step))
                })?;
                let status = reply::status(&plain);
                trace(format!(
                    "<< RX {:02X} {:02X} reply to {}{} plain={}",
                    f.opcode[0],
                    f.opcode[1],
                    req.step,
                    status.map(|s| format!(" status {s}")).unwrap_or_default(),
                    hex(&plain)
                ));
                if req.step == Step::Identity {
                    identity_status = status;
                }
                match hs.on_reply(req.step, &plain) {
                    Ok(()) => {}
                    Err(e) if e.is_account_refusal() && opts.tolerate_identity_refusal => {}
                    Err(e) => return Err(e.into()),
                }
                answered = true;
                break;
            }
            trace(format!(
                "<< RX {:02X} {:02X} (not a reply to {}; kept)",
                f.opcode[0], f.opcode[1], req.step
            ));
            // A push after the account check means the charger accepted it.
            let stream_started = req.step == Step::Identity && f.base_opcode() >> 8 == 0x03;
            early.push(f);
            if stream_started {
                answered = true;
                break;
            }
        }
        if !answered {
            if req.step.reply_required() {
                return Err(Error::NoReply(req.step));
            }
            trace(format!("   (no reply to {}; none is required)", req.step));
        }
    }
    Ok(HandshakeOutcome {
        hs,
        early,
        identity_status,
    })
}
