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
pub fn realtime(t: u32, user_id: &str) -> Vec<u8> {
    let b = user_id.as_bytes();
    encode_command(
        &[
            (0xA2, Value::Bytes(b"US".to_vec())),
            (0xA3, Value::Bytes(b[..b.len().min(250)].to_vec())),
            (0xA5, Value::U8(1)),
        ],
        Trailer::Bare(t),
        LengthMode::Short,
    )
    .expect("short")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::Frame;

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
