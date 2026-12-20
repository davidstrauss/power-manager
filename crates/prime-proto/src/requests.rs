//! Plaintext request payloads for the handshake and the read-only commands.
//! Encryption and framing are applied by the caller.
//!
//! Two flavours of the unencrypted-handshake TLVs exist:
//!
//! * [`Flavor::Doc`]: as the protocol doc describes them (§4.1), with
//!   `A2 = userId` in connect/negotiate/basic-info, and as seen in a published
//!   capture of an older A2687 firmware (plaintext handshake, then ECDH+CBC).
//! * [`Flavor::A2687`]: as public A2687 implementations send them inside the
//!   fixed-key GCM wrapper: no user ID until `00 27`, and a different
//!   set-capability body.

use crate::tlv::{encode_command, encode_handshake, LengthMode, Tlv, Trailer, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flavor {
    Doc,
    A2687,
}

fn hs(items: Vec<Tlv>) -> Vec<u8> {
    encode_handshake(&items).expect("handshake values are short")
}

fn ts(t: u32) -> Tlv {
    Tlv::new(0xA1, t.to_le_bytes())
}

fn uid(user_id: &str) -> Tlv {
    let b = user_id.as_bytes();
    Tlv::new(0xA2, &b[..b.len().min(255)])
}

/// `00 01` connect.
pub fn connect(f: Flavor, t: u32, user_id: &str) -> Vec<u8> {
    match f {
        Flavor::Doc => hs(vec![ts(t), uid(user_id)]),
        Flavor::A2687 => hs(vec![ts(t)]),
    }
}

/// `00 03` capability negotiation: A3 = 20, A4 = 00 F0.
pub fn negotiate(f: Flavor, t: u32, user_id: &str) -> Vec<u8> {
    let mut v = vec![ts(t)];
    if f == Flavor::Doc {
        v.push(uid(user_id));
    }
    v.push(Tlv::new(0xA3, vec![0x20]));
    v.push(Tlv::new(0xA4, vec![0x00, 0xF0]));
    hs(v)
}

/// `00 29` get basic info.
pub fn basic_info(f: Flavor, t: u32, user_id: &str) -> Vec<u8> {
    match f {
        Flavor::Doc => hs(vec![ts(t), uid(user_id)]),
        Flavor::A2687 => hs(vec![ts(t)]),
    }
}

/// `00 05` set capability. `auth_type` is A5 for the doc flavour (0x40 in
/// the published legacy capture); the A2687 flavour sends the fixed body
/// `A3 20, A4 29 01, A5 44, A6 02`.
pub fn set_capability(f: Flavor, t: u32, user_id: &str, auth_type: u8) -> Vec<u8> {
    match f {
        Flavor::Doc => hs(vec![
            ts(t),
            uid(user_id),
            Tlv::new(0xA3, vec![0x20]),
            Tlv::new(0xA4, vec![0x00, 0xF0]),
            Tlv::new(0xA5, vec![auth_type]),
        ]),
        Flavor::A2687 => hs(vec![
            ts(t),
            Tlv::new(0xA3, vec![0x20]),
            Tlv::new(0xA4, vec![0x29, 0x01]),
            Tlv::new(0xA5, vec![0x44]),
            Tlv::new(0xA6, vec![0x02]),
        ]),
    }
}

/// `00 21` with our 64-byte X‖Y public key.
pub fn public_key(xy: &[u8; 64]) -> Vec<u8> {
    hs(vec![Tlv::new(0xA1, xy.to_vec())])
}

/// A3 of the A2687 `00 22`: i32 LE -28800 (POSIX offset of UTC+8).
pub const A2687_0022_A3: [u8; 4] = [0x80, 0x8F, 0xFF, 0xFF];
/// A5 of the A2687 `00 22`: POSIX time-zone string.
pub const A2687_0022_A5: &str = "CST-8";

/// `00 22` as the A2687 secure flow sends it after the key exchange.
pub fn session_0022(t: u32) -> Vec<u8> {
    hs(vec![
        ts(t),
        Tlv::new(0xA3, A2687_0022_A3.to_vec()),
        Tlv::new(0xA5, A2687_0022_A5.as_bytes().to_vec()),
    ])
}

/// `00 22` get AES key (AES V1, §4.1): A1 ts, A2 userId, A3 stored string,
/// A5 time zone "GMT...".
pub fn get_aes_key_v1(t: u32, user_id: &str, a3: &[u8], tz: &str) -> Vec<u8> {
    hs(vec![
        ts(t),
        uid(user_id),
        Tlv::new(0xA3, a3.to_vec()),
        Tlv::new(0xA5, tz.as_bytes().to_vec()),
    ])
}

/// `00 27` identity / user auth: A1 ts, A2 userId.
pub fn identity(t: u32, user_id: &str) -> Vec<u8> {
    hs(vec![ts(t), uid(user_id)])
}

/// `00 23` bind user: A1 ts, A2 userId, A3 UTF-8 string (region or name, unverified).
pub fn bind(t: u32, user_id: &str, a3: &str) -> Vec<u8> {
    hs(vec![
        ts(t),
        uid(user_id),
        Tlv::new(0xA3, a3.as_bytes().to_vec()),
    ])
}

/// Body of the `02 00` get-all-info request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusBody {
    /// `A1 01 21, FE 04 <ts>`: what public A2687 implementations send.
    Public,
    /// `A1 01 21, F0 05 03 01000000, FE 05 03 <ts>`: §4.1 `sendDeviceInfoCmd`.
    Doc,
}

/// `02 00` get all device info.
pub fn get_all_info(body: StatusBody, t: u32) -> Vec<u8> {
    match body {
        StatusBody::Public => encode_command(&[], Trailer::Bare(t), LengthMode::Short),
        StatusBody::Doc => encode_command(
            &[(0xF0, Value::U32(1))],
            Trailer::Typed(t),
            LengthMode::Short,
        ),
    }
    .expect("short")
}

/// `02 0A` realtime poll as public A2687 implementations send it:
/// A2 = bytes "US", A3 = bytes userId, A5 = u8 1, bare FE trailer.
///
/// The same request is the official app's "Bluetooth bind success" action
/// (§14): see [`bind_success`].
pub fn realtime(t: u32, user_id: &str) -> Vec<u8> {
    bind_success(t, user_id, "US")
}

/// `02 0A` bind success (§14): `action_bluetooth_bind_success` with
/// `countryCodeBytes` (A2, bytes; the app defaults to "US"), `chargingUserId`
/// (A3, bytes) and `requestSource` (A5, u8 1), bare FE trailer. The A2345
/// uses `02 0A` bind success with the same A2/A3 (§6.1).
pub fn bind_success(t: u32, user_id: &str, country: &str) -> Vec<u8> {
    let b = user_id.as_bytes();
    let c = country.as_bytes();
    encode_command(
        &[
            (0xA2, Value::Bytes(c[..c.len().min(16)].to_vec())),
            (0xA3, Value::Bytes(b[..b.len().min(250)].to_vec())),
            (0xA5, Value::U8(1)),
        ],
        Trailer::Bare(t),
        LengthMode::Short,
    )
    .expect("short")
}

/// A screen brightness in percent, 0..=100 (status TLV `A9`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Brightness(u8);

/// A brightness value outside 0..=100.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BrightnessOutOfRange(pub i64);

impl std::fmt::Display for BrightnessOutOfRange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "brightness {} is outside 0..=100", self.0)
    }
}

impl std::error::Error for BrightnessOutOfRange {}

impl Brightness {
    pub const MAX: u8 = 100;

    pub fn new(percent: u8) -> Result<Self, BrightnessOutOfRange> {
        if percent <= Self::MAX {
            Ok(Brightness(percent))
        } else {
            Err(BrightnessOutOfRange(percent.into()))
        }
    }

    pub fn percent(self) -> u8 {
        self.0
    }
}

impl TryFrom<i64> for Brightness {
    type Error = BrightnessOutOfRange;

    fn try_from(v: i64) -> Result<Self, Self::Error> {
        u8::try_from(v)
            .ok()
            .and_then(|b| Brightness::new(b).ok())
            .ok_or(BrightnessOutOfRange(v))
    }
}

impl std::str::FromStr for Brightness {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let v: i64 = s
            .trim()
            .trim_end_matches('%')
            .parse()
            .map_err(|_| format!("{s:?} is not a number"))?;
        Brightness::try_from(v).map_err(|e| e.to_string())
    }
}

/// `02 04` set screen brightness (§13): the "single-value envelope"
/// `A1 01 21, A2 = typed u8 <percent>, FE 04 <u32 LE ts>`.
///
/// Sent with function type 0x0F after the handshake. The device answers
/// `0A 04` whose payload starts with a status byte, and reports the new
/// value in status TLV `A9`.
pub fn set_brightness(b: Brightness, t: u32) -> Vec<u8> {
    encode_command(
        &[(0xA2, Value::U8(b.percent()))],
        Trailer::Bare(t),
        LengthMode::Short,
    )
    .expect("short")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::Frame;

    #[test]
    fn brightness_range() {
        assert_eq!(Brightness::new(0).unwrap().percent(), 0);
        assert_eq!(Brightness::new(100).unwrap().percent(), 100);
        assert_eq!(Brightness::new(101), Err(BrightnessOutOfRange(101)));
        assert!(Brightness::try_from(-1).is_err());
        assert!(Brightness::try_from(1000).is_err());
        assert_eq!("80".parse::<Brightness>().unwrap().percent(), 80);
        assert_eq!("80%".parse::<Brightness>().unwrap().percent(), 80);
        assert!("x".parse::<Brightness>().is_err());
        assert!("101".parse::<Brightness>().is_err());
    }

    /// Published A2687 brightness bodies: djui/ankered (MIT) tests that the
    /// decrypted plaintext of its `0x4204` frame has `A2 = 01 4B` (75 %), and
    /// builds it as `A1 = 21, A2 = 01 <v>, FE = <u32 LE epoch>`; AnkerLinker's
    /// `SingleValueTLV` and LYJW131's docs describe the same envelope.
    #[test]
    fn brightness_body_matches_public_envelope() {
        let b = set_brightness(Brightness::new(75).unwrap(), 1);
        assert_eq!(b, h("a10121a202014bfe0401000000"));
        let tlvs = crate::tlv::parse_tlvs(&b).unwrap();
        assert_eq!(crate::tlv::find(&tlvs, 0xA2), Some(&[0x01, 75][..]));
        assert_eq!(
            set_brightness(Brightness::new(0).unwrap(), 0x6763_0000),
            h("a10121a2020100fe0400006367")
        );
        assert_eq!(
            set_brightness(Brightness::new(100).unwrap(), 1),
            h("a10121a2020164fe0401000000")
        );
    }

    #[test]
    fn bind_bodies() {
        // 02 0A with "US" is byte for byte the published realtime vector.
        assert_eq!(bind_success(1, ID40, "US"), realtime(1, ID40));
        let b = bind_success(1, ID40, "DE");
        let tlvs = crate::tlv::parse_tlvs(&b).unwrap();
        assert_eq!(crate::tlv::find(&tlvs, 0xA2), Some(&[0x04, b'D', b'E'][..]));
        let mut a3 = vec![0x04];
        a3.extend_from_slice(ID40.as_bytes());
        assert_eq!(crate::tlv::find(&tlvs, 0xA3), Some(&a3[..]));
        assert_eq!(crate::tlv::find(&tlvs, 0xA5), Some(&[0x01, 0x01][..]));
        // Legacy 00 23 (§4.1): handshake TLVs, no type bytes.
        let mut want = h("a10401000000a228");
        want.extend_from_slice(ID40.as_bytes());
        want.extend_from_slice(&h("a3025553"));
        assert_eq!(bind(1, ID40, "US"), want);
    }

    #[test]
    fn brightness_frame_opcode() {
        let f = Frame::request(
            crate::frame::FUNCTION_TELEMETRY,
            crate::opcodes::SET_BRIGHTNESS,
            vec![0; 29],
            true,
        );
        // djui/ankered asserts command 0x4204 for the encrypted frame.
        assert_eq!(f.opcode, [0x42, 0x04]);
        assert_eq!(&f.encode()[4..9], &[0x03, 0x00, 0x0F, 0x42, 0x04]);
    }

    fn h(s: &str) -> Vec<u8> {
        hex::decode(s).unwrap()
    }

    const ID40: &str = "0123456789abcdef0123456789abcdef01234567";

    /// Byte vectors published in LYJW131/anker-prime-ble `spec/protocol.json`
    /// (epoch 1 or 2), checked against our own builders.
    #[test]
    fn a2687_vectors() {
        assert_eq!(connect(Flavor::A2687, 1, ID40), h("a10401000000"));
        assert_eq!(
            negotiate(Flavor::A2687, 1, ID40),
            h("a10401000000a30120a40200f0")
        );
        assert_eq!(basic_info(Flavor::A2687, 1, ID40), h("a10401000000"));
        assert_eq!(
            set_capability(Flavor::A2687, 2, ID40, 0),
            h("a10402000000a30120a4022901a50144a60102")
        );
        assert_eq!(session_0022(1), h("a10401000000a304808fffffa5054353542d38"));
        let mut want = h("a10401000000a228");
        want.extend_from_slice(ID40.as_bytes());
        assert_eq!(identity(1, ID40), want);
        assert_eq!(get_all_info(StatusBody::Public, 1), h("a10121fe0401000000"));
        let mut want = h("a10121a203045553a32904");
        want.extend_from_slice(ID40.as_bytes());
        want.extend_from_slice(&h("a5020101fe0401000000"));
        assert_eq!(realtime(1, ID40), want);
        let mut xy = [0u8; 64];
        for (i, b) in xy.iter_mut().enumerate() {
            *b = i as u8;
        }
        let pk = public_key(&xy);
        assert_eq!(&pk[..2], &[0xA1, 0x40]);
        assert_eq!(&pk[2..], &xy[..]);
    }

    /// The published plaintext frames of an older A2687 firmware (djui/ankered,
    /// MIT, from T-REX-XP/Anker-BLE) match the doc flavour byte for byte.
    #[test]
    fn doc_flavor_matches_legacy_capture() {
        let uid36 = "b2dc0b17-b75d-4abf-ba6e-ec7c997c23e7";
        let t = 0x698C_AD42;
        let cases: [(u16, Vec<u8>, &str); 4] = [
            (0x0001, connect(Flavor::Doc, t, uid36), "ff0936000300010001a10442ad8c69a22462326463306231372d623735642d346162662d626136652d656337633939376332336537b9"),
            (0x0003, negotiate(Flavor::Doc, t, uid36), "ff093d000300010003a10442ad8c69a22462326463306231372d623735642d346162662d626136652d656337633939376332336537a30120a40200f064"),
            (0x0029, basic_info(Flavor::Doc, t, uid36), "ff0936000300010029a10442ad8c69a22462326463306231372d623735642d346162662d626136652d65633763393937633233653791"),
            (0x0005, set_capability(Flavor::Doc, t + 1, uid36, 0x40), "ff0940000300010005a10443ad8c69a22462326463306231372d623735642d346162662d626136652d656337633939376332336537a30120a40200f0a50140fa"),
        ];
        for (op, payload, wire) in cases {
            assert_eq!(
                Frame::request(1, op, payload, false).encode(),
                h(wire),
                "opcode {op:04X}"
            );
        }
    }

    /// §5.3 pseudocode: build(opcode, tlvs, fn_type=1, key=None) for `02 00`
    /// with `F0 = 01 00 00 00` and a fixed timestamp.
    #[test]
    fn pseudocode_example() {
        let t = 0x6763_0000u32;
        let payload = get_all_info(StatusBody::Doc, t);
        let expected_payload = [
            0xA1, 0x01, 0x21, // header
            0xF0, 0x05, 0x03, 0x01, 0x00, 0x00, 0x00, // tag, len+1, type u32, value
            0xFE, 0x05, 0x03, 0x00, 0x00, 0x63, 0x67, // trailer
        ];
        assert_eq!(payload, expected_payload);
        let frame = Frame::request(1, 0x0200, payload, false).encode();
        let mut want = vec![
            0xFF,
            0x09,
            (expected_payload.len() + 10) as u8,
            0x00,
            0x03,
            0x00,
            0x01,
            0x02,
            0x00,
        ];
        want.extend_from_slice(&expected_payload);
        want.push(want.iter().fold(0, |a, b| a ^ b));
        assert_eq!(frame, want);
    }

    #[test]
    fn doc_bind_and_v1_key_request() {
        let b = bind(1, "u", "US");
        assert_eq!(
            b,
            vec![0xA1, 4, 1, 0, 0, 0, 0xA2, 1, b'u', 0xA3, 2, b'U', b'S']
        );
        let k = get_aes_key_v1(1, "u", b"x", "GMT+00:00");
        assert_eq!(&k[9..12], &[0xA3, 1, b'x']);
        assert_eq!(k[12], 0xA5);
    }
}
