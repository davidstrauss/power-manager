//! The A2687 secure handshake as a sans-I/O state machine (§11, §12).
//!
//! ```text
//! 00 01 connect ─ 00 03 negotiate ─ 00 29 basic info ─ 00 05 set capability
//!   (all under the fixed GCM key/nonce/AAD of §4.3, replies required)
//! 00 21 ECDH key exchange (reply required; then key = s[0..16), nonce = s[16..28))
//! 00 22 time-zone step (no reply expected)
//! 00 27 identity with the Anker account ID (a reply is optional; a refusal
//!   with needAuthentication means the charger is bound to another account)
//! ```
//!
//! The driver (BLE code) loops: take [`Handshake::next_request`], encrypt the
//! plaintext with [`Handshake::cipher`], write it, wait for a reply whose base
//! opcode matches, decrypt it (try [`Handshake::reply_ciphers`]) and hand the
//! plaintext to [`Handshake::on_reply`]. When `next_request` returns `None`
//! the session cipher is [`Handshake::cipher`].

use crate::crypto::{Cipher, EcdhKeyPair, GcmLayout};
use crate::frame::FUNCTION_SESSION;
use crate::opcodes;
use crate::reply;
use crate::requests::{self, Flavor};
use crate::status::BleStatus;
use crate::tlv::{find, Tlv};
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Step {
    Connect,
    Negotiate,
    BasicInfo,
    SetCapability,
    KeyExchange,
    TimeZone,
    Identity,
}

impl Step {
    pub const ALL: [Step; 7] = [
        Step::Connect,
        Step::Negotiate,
        Step::BasicInfo,
        Step::SetCapability,
        Step::KeyExchange,
        Step::TimeZone,
        Step::Identity,
    ];

    pub fn opcode(self) -> u16 {
        match self {
            Step::Connect => opcodes::CONNECT,
            Step::Negotiate => opcodes::NEGOTIATE,
            Step::BasicInfo => opcodes::BASIC_INFO,
            Step::SetCapability => opcodes::SET_CAPABILITY,
            Step::KeyExchange => opcodes::GET_PUBLIC_KEY,
            Step::TimeZone => opcodes::GET_AES_KEY,
            Step::Identity => opcodes::IDENTITY,
        }
    }

    /// Whether the step fails without a reply.
    pub fn reply_required(self) -> bool {
        !matches!(self, Step::TimeZone | Step::Identity)
    }

    pub fn describe(self) -> &'static str {
        match self {
            Step::Connect => "connect",
            Step::Negotiate => "capability negotiation",
            Step::BasicInfo => "basic info",
            Step::SetCapability => "set capability",
            Step::KeyExchange => "key exchange",
            Step::TimeZone => "time zone",
            Step::Identity => "account check",
        }
    }
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} ({:02X} {:02X})",
            self.describe(),
            self.opcode() >> 8,
            self.opcode() & 0xFF
        )
    }
}

/// One request to write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub step: Step,
    pub function: u8,
    pub opcode: u16,
    pub plain: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandshakeError {
    /// The device answered a step with a failure status.
    Refused {
        step: Step,
        status: BleStatus,
        tlvs: Vec<Tlv>,
    },
    /// The device answered in a way we cannot use.
    Protocol { step: Step, reason: String },
}

impl HandshakeError {
    /// The charger refused the account ID (§12: `00 27` → needAuthentication,
    /// or accountVerifyFailed per §4.4).
    pub fn is_account_refusal(&self) -> bool {
        matches!(
            self,
            HandshakeError::Refused {
                step: Step::Identity,
                status: BleStatus::NeedAuthentication | BleStatus::AccountVerifyFailed,
                ..
            }
        )
    }
}

impl fmt::Display for HandshakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HandshakeError::Refused { step, status, .. } => {
                write!(f, "the charger refused {step} with status {status}")
            }
            HandshakeError::Protocol { step, reason } => write!(f, "{step}: {reason}"),
        }
    }
}

impl std::error::Error for HandshakeError {}

/// What the handshake learned about the device.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceInfo {
    /// MTU the device reports in negotiation TLV `A2`.
    pub device_mtu: Option<u16>,
    /// Serial number from basic info `A4`.
    pub serial: Option<String>,
    /// Basic info `A3` (a module version, e.g. "v0.0.5.2"; not the main firmware).
    pub module_version: Option<String>,
}

pub struct Handshake {
    user_id: String,
    keypair: EcdhKeyPair,
    layout: GcmLayout,
    next: usize,
    t0: Option<u32>,
    cipher: Cipher,
    previous: Option<Cipher>,
    info: DeviceInfo,
}

fn text(v: &[u8]) -> String {
    String::from_utf8_lossy(v)
        .trim_matches(char::from(0))
        .to_string()
}

impl Handshake {
    /// `user_id` is the Anker account ID the charger is bound to.
    pub fn new(user_id: &str, keypair: EcdhKeyPair) -> Self {
        let layout = GcmLayout::NonceAad;
        Handshake {
            user_id: user_id.to_string(),
            keypair,
            layout,
            next: 0,
            t0: None,
            cipher: Cipher::secure_initial(layout),
            previous: None,
            info: DeviceInfo::default(),
        }
    }

    /// The next request, or `None` when the handshake is complete.
    /// `now` is Unix seconds.
    pub fn next_request(&mut self, now: u32) -> Option<Request> {
        let step = *Step::ALL.get(self.next)?;
        self.next += 1;
        let t0 = *self.t0.get_or_insert(now);
        let uid = self.user_id.as_str();
        let plain = match step {
            // The first three reuse one timestamp, as public implementations do.
            Step::Connect => requests::connect(Flavor::A2687, t0, uid),
            Step::Negotiate => requests::negotiate(Flavor::A2687, t0, uid),
            Step::BasicInfo => requests::basic_info(Flavor::A2687, t0, uid),
            Step::SetCapability => requests::set_capability(Flavor::A2687, now, uid, 0),
            Step::KeyExchange => requests::public_key(&self.keypair.public_xy()),
            Step::TimeZone => requests::session_0022(now),
            Step::Identity => requests::identity(now, uid),
        };
        Some(Request {
            step,
            function: FUNCTION_SESSION,
            opcode: step.opcode(),
            plain,
        })
    }

    /// Cipher for the request just taken, and for the session once done.
    pub fn cipher(&self) -> &Cipher {
        &self.cipher
    }

    /// Ciphers a reply may be encrypted with (current first).
    pub fn reply_ciphers(&self) -> Vec<&Cipher> {
        let mut v = vec![&self.cipher];
        v.extend(self.previous.as_ref());
        v
    }

    pub fn is_done(&self) -> bool {
        self.next >= Step::ALL.len()
    }

    pub fn info(&self) -> &DeviceInfo {
        &self.info
    }

    /// Feed the decrypted payload of the reply to `step`.
    pub fn on_reply(&mut self, step: Step, plain: &[u8]) -> Result<(), HandshakeError> {
        if let Some(status) = reply::status(plain) {
            if !status.is_success() {
                return Err(HandshakeError::Refused {
                    step,
                    status,
                    tlvs: reply::tlvs(plain).unwrap_or_default(),
                });
            }
        }
        let tlvs = reply::tlvs(plain).unwrap_or_default();
        match step {
            Step::Negotiate => {
                self.info.device_mtu = find(&tlvs, 0xA2).and_then(|v| match v {
                    [a] => Some(u16::from(*a)),
                    [a, b, ..] => Some(u16::from_le_bytes([*a, *b])),
                    _ => None,
                });
            }
            Step::BasicInfo => {
                self.info.serial = find(&tlvs, 0xA4).map(text);
                self.info.module_version = find(&tlvs, 0xA3).map(text);
            }
            Step::KeyExchange => {
                let peer = tlvs
                    .iter()
                    .find(|t| t.tag == 0xA1 && matches!(t.value.len(), 64 | 65))
                    .ok_or_else(|| HandshakeError::Protocol {
                        step,
                        reason: "reply has no 64-byte public key in A1".into(),
                    })?;
                let shared =
                    self.keypair
                        .shared_x(&peer.value)
                        .map_err(|e| HandshakeError::Protocol {
                            step,
                            reason: format!("device public key: {e}"),
                        })?;
                let session = Cipher::gcm_from_shared(&shared, self.layout);
                self.previous = Some(std::mem::replace(&mut self.cipher, session));
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::Frame;
    use rand::rngs::OsRng;

    const ID40: &str = "0123456789abcdef0123456789abcdef01234567";

    /// A fake charger: answers each step the way the real one did in §12.
    struct FakeCharger {
        keypair: EcdhKeyPair,
        cipher: Cipher,
        owner: String,
    }

    impl FakeCharger {
        fn new(owner: &str) -> Self {
            FakeCharger {
                keypair: EcdhKeyPair::generate(&mut OsRng),
                cipher: Cipher::secure_initial(GcmLayout::NonceAad),
                owner: owner.into(),
            }
        }

        /// Returns the encrypted reply frame, if any.
        fn handle(&mut self, wire: &[u8]) -> Option<Frame> {
            let f = Frame::parse(wire).unwrap();
            assert!(f.is_encrypted(), "every A2687 handshake frame is encrypted");
            assert_eq!(f.function_type, FUNCTION_SESSION);
            let plain = self.cipher.decrypt(&f.payload).expect("decrypts");
            let tlvs = crate::tlv::parse_tlvs(&plain).unwrap();
            let body: Vec<u8> = match f.base_opcode() {
                opcodes::CONNECT | opcodes::SET_CAPABILITY => vec![0x00, 0xA1, 0x01, 0x31],
                opcodes::NEGOTIATE => vec![
                    0x00, 0xA1, 0x01, 0x31, 0xA2, 0x02, 0x29, 0x01, 0xA3, 0x01, 0x44,
                ],
                opcodes::BASIC_INFO => {
                    let mut v = vec![0x00, 0xA4, 0x05];
                    v.extend_from_slice(b"AQLDJ");
                    v.extend_from_slice(&[0xA3, 0x08]);
                    v.extend_from_slice(b"v0.0.5.2");
                    v
                }
                opcodes::GET_PUBLIC_KEY => {
                    let peer = find(&tlvs, 0xA1).unwrap().to_vec();
                    let mut v = vec![0x00, 0xA1, 0x40];
                    v.extend_from_slice(&self.keypair.public_xy());
                    let reply = self.cipher.encrypt(&v);
                    let shared = self.keypair.shared_x(&peer).unwrap();
                    self.cipher = Cipher::gcm_from_shared(&shared, GcmLayout::NonceAad);
                    return Some(Frame {
                        b4: 3,
                        b5: 0,
                        function_type: 1,
                        opcode: [0x48, 0x21],
                        payload: reply,
                    });
                }
                opcodes::GET_AES_KEY => return None,
                opcodes::IDENTITY => {
                    if find(&tlvs, 0xA2) == Some(self.owner.as_bytes()) {
                        vec![0x00, 0xA1, 0x01, 0x31]
                    } else {
                        vec![0x09, 0xA1, 0x02, 0x1E, 0x00]
                    }
                }
                other => panic!("unexpected opcode {other:04X}"),
            };
            let [hi, lo] = f.base_opcode().to_be_bytes();
            Some(Frame {
                b4: 3,
                b5: 0,
                function_type: 1,
                opcode: [hi | 0x48, lo],
                payload: self.cipher.encrypt(&body),
            })
        }
    }

    fn drive(hs: &mut Handshake, dev: &mut FakeCharger) -> Result<Vec<Step>, HandshakeError> {
        let mut steps = Vec::new();
        while let Some(req) = hs.next_request(1_700_000_000) {
            steps.push(req.step);
            let wire = Frame::request(
                req.function,
                req.opcode,
                hs.cipher().encrypt(&req.plain),
                true,
            )
            .encode();
            match dev.handle(&wire) {
                Some(reply) => {
                    assert_eq!(reply.base_opcode(), req.opcode);
                    let plain = crate::reply::open(&reply, &hs.reply_ciphers()).expect("opens");
                    hs.on_reply(req.step, &plain)?;
                }
                None => assert!(!req.step.reply_required()),
            }
        }
        Ok(steps)
    }

    #[test]
    fn full_handshake_against_fake_charger() {
        let mut dev = FakeCharger::new(ID40);
        let mut hs = Handshake::new(ID40, EcdhKeyPair::generate(&mut OsRng));
        let steps = drive(&mut hs, &mut dev).unwrap();
        assert_eq!(steps, Step::ALL.to_vec());
        assert!(hs.is_done());
        assert_eq!(hs.info().device_mtu, Some(297));
        assert_eq!(hs.info().serial.as_deref(), Some("AQLDJ"));
        assert_eq!(hs.info().module_version.as_deref(), Some("v0.0.5.2"));
        // Both sides hold the same session cipher now.
        assert_eq!(hs.cipher(), &dev.cipher);
        assert_ne!(hs.cipher(), &Cipher::secure_initial(GcmLayout::NonceAad));
    }

    #[test]
    fn non_owner_is_refused_at_identity() {
        let mut dev = FakeCharger::new(ID40);
        let other = "ffffffffffffffffffffffffffffffffffffffff";
        let mut hs = Handshake::new(other, EcdhKeyPair::generate(&mut OsRng));
        let err = drive(&mut hs, &mut dev).unwrap_err();
        assert!(err.is_account_refusal(), "{err}");
        match err {
            HandshakeError::Refused { step, status, tlvs } => {
                assert_eq!(step, Step::Identity);
                assert_eq!(status, BleStatus::NeedAuthentication);
                assert_eq!(find(&tlvs, 0xA1), Some(&[0x1E, 0x00][..]));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn request_bodies_match_public_vectors() {
        let mut hs = Handshake::new(ID40, EcdhKeyPair::generate(&mut OsRng));
        let r = hs.next_request(1).unwrap();
        assert_eq!(r.plain, hex::decode("a10401000000").unwrap());
        assert_eq!((r.opcode, r.function), (0x0001, 1));
        let r = hs.next_request(5).unwrap();
        // t0 is reused for negotiate
        assert_eq!(r.plain, hex::decode("a10401000000a30120a40200f0").unwrap());
    }

    #[test]
    fn bad_key_exchange_reply() {
        let mut hs = Handshake::new(ID40, EcdhKeyPair::generate(&mut OsRng));
        let err = hs
            .on_reply(Step::KeyExchange, &[0x00, 0xA1, 0x01, 0x31])
            .unwrap_err();
        assert!(matches!(err, HandshakeError::Protocol { .. }));
        assert!(!err.is_account_refusal());
    }
}
