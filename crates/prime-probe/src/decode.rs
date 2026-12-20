//! Human-readable rendering of frames, TLVs, and status values.

use prime_proto::opcodes;
use prime_proto::status::BleStatus;
use prime_proto::tlv::{Tlv, TypedValue};
use prime_proto::Frame;

pub fn hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push_str(&format!("{x:02x}"));
    }
    s
}

pub fn spaced_hex(b: &[u8]) -> String {
    b.iter()
        .map(|x| format!("{x:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn printable(b: &[u8]) -> Option<String> {
    if !b.is_empty() && b.iter().all(|&c| (0x20..0x7F).contains(&c)) {
        Some(String::from_utf8_lossy(b).into_owned())
    } else {
        None
    }
}

/// One-line header for a frame.
pub fn frame_header(f: &Frame) -> String {
    let base = f.base_opcode();
    let mut flags = Vec::new();
    if f.is_response() {
        flags.push("resp");
    }
    if f.is_encrypted() {
        flags.push("enc");
    }
    if f.is_fragment() {
        flags.push("frag");
    }
    format!(
        "op {:02X} {:02X} [{}] ({}) b4b5={:02X}{:02X} fn={:#04x} payload {} B",
        f.opcode[0],
        f.opcode[1],
        flags.join(","),
        opcodes::name(base),
        f.b4,
        f.b5,
        f.function_type,
        f.payload.len()
    )
}

/// Status of a response payload: a leading status byte (public captures
/// show `00 A1 01 31 ...` / `04 A1 01 31`) or a TLV `A0` (the app's
/// a status can also arrive in tag `a0`).
pub fn response_status(plain: &[u8]) -> Option<BleStatus> {
    prime_proto::reply::status(plain)
}

/// The TLVs of a response payload, skipping a status byte or prefix.
pub fn response_tlvs(plain: &[u8]) -> Option<Vec<Tlv>> {
    prime_proto::reply::tlvs(plain)
}

/// Lines describing each TLV: hex, text if printable, typed reading if the
/// first byte looks like a type tag, and a label from `label`.
pub fn tlv_lines(tlvs: &[Tlv], label: impl Fn(u8, &[u8]) -> Option<String>) -> Vec<String> {
    tlvs.iter()
        .map(|t| {
            let mut s = format!(
                "TLV {:02X} len {:3}: {}",
                t.tag,
                t.value.len(),
                spaced_hex(&t.value)
            );
            if let Some(txt) = printable(&t.value) {
                s.push_str(&format!("  = {txt:?}"));
            } else if let Some(tv) = TypedValue::decode(&t.value) {
                s.push_str(&format!("  (typed: {tv})"));
            }
            if let Some(l) = label(t.tag, &t.value) {
                s.push_str(&format!("  <- {l}"));
            }
            s
        })
        .collect()
}

pub fn le_u16(b: &[u8]) -> Option<u16> {
    (b.len() >= 2).then(|| u16::from_le_bytes([b[0], b[1]]))
}

pub fn le_u32(b: &[u8]) -> Option<u32> {
    (b.len() >= 4).then(|| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

pub fn mac_string(b: &[u8]) -> Option<String> {
    if b.len() < 6 || printable(&b[..2]).is_some() {
        return None;
    }
    let fwd = b[..6]
        .iter()
        .map(|x| format!("{x:02X}"))
        .collect::<Vec<_>>()
        .join(":");
    let rev = b[..6]
        .iter()
        .rev()
        .map(|x| format!("{x:02X}"))
        .collect::<Vec<_>>()
        .join(":");
    Some(format!("{fwd} (reversed: {rev})"))
}

/// Labels for handshake replies.
pub fn handshake_label(op: u16, tag: u8, v: &[u8]) -> Option<String> {
    match (op, tag) {
        (opcodes::NEGOTIATE, 0xA2) => Some(format!(
            "device MTU {}",
            match v.len() {
                1 => v[0].to_string(),
                _ => le_u16(v).map(|x| x.to_string()).unwrap_or_default(),
            }
        )),
        (opcodes::NEGOTIATE, 0xA3 | 0xA5 | 0xA6) => v.first().map(|b| {
            format!(
                "flags 0b{b:08b}; bit6 (0x40) {}",
                if b & 0x40 != 0 { "SET" } else { "clear" }
            )
        }),
        (opcodes::BASIC_INFO, 0xA4) => Some("serial number".into()),
        (opcodes::BASIC_INFO, 0xA5) => mac_string(v)
            .map(|m| format!("BLE MAC {m}"))
            .or(Some("BLE MAC?".into())),
        (opcodes::BASIC_INFO, 0xA3) => Some("firmware? (public: firmware)".into()),
        (opcodes::BASIC_INFO, 0xA2) => Some("product label? (public: fixed text)".into()),
        (opcodes::GET_PUBLIC_KEY, 0xA1) if v.len() == 64 => {
            Some("device P-256 public key X||Y".into())
        }
        (opcodes::GET_AES_KEY, 0xA1) => Some("AES V1: new session key?".into()),
        _ => None,
    }
}

/// Port record per public A2687 work: typed bytes `04, mode, mV u16, mA u16,
/// cW u16 [, ...]`; or the §6.1 A2345 record without the type byte.
fn port_record(v: &[u8]) -> Option<String> {
    let d = if v.first() == Some(&4) && v.len() >= 8 {
        &v[1..]
    } else {
        v
    };
    if d.len() < 7 {
        return None;
    }
    let mv = le_u16(&d[1..])?;
    let ma = le_u16(&d[3..])?;
    let cw = le_u16(&d[5..])?;
    Some(format!(
        "port: mode/active={} {:.3} V {:.3} A {:.2} W",
        d[0],
        mv as f64 / 1000.0,
        ma as f64 / 1000.0,
        cw as f64 / 100.0
    ))
}

/// Labels for status payloads (`0A 00`, `0x0300`, `0x020A`). A2687 labels
/// come from public work (LYJW131/anker-prime-ble docs/charger.md); the
/// A2345 ones from §6.1. Both are tentative for this charger.
pub fn status_label(tag: u8, v: &[u8]) -> Option<String> {
    let s = match tag {
        0xA1 => "state code / header".to_string(),
        0xA2 => "firmware (A2345) / serial (A2687 snapshot)".to_string(),
        0xA3 => "error code (A2345)".to_string(),
        0xA4 => "product code (A2687) / port C1 (A2345)".to_string(),
        0xA5..=0xA7 => {
            let port = ["C1", "C2", "C3"][(tag - 0xA5) as usize];
            match port_record(v) {
                Some(p) => format!("A2687 {port} {p}"),
                None => format!("A2687 {port} port struct?"),
            }
        }
        0xA8 | 0xA9 => port_record(v)
            .map(|p| format!("A2345 {p}"))
            .unwrap_or_else(|| "port / brightness (A9 0–100)".into()),
        0xAC..=0xAE => format!("A2687 C{} cable descriptor", tag - 0xAB),
        0xB4 => "attached-device VID/PID x3".into(),
        0xB5 => "attached-device brand/model codes".into(),
        0xB7 => match v {
            [_, rest @ ..] if v.len() >= 3 => {
                format!("A2345 capability bitmask {:#x}", le_u16(rest).unwrap_or(0))
            }
            _ => "A2345 capability bitmask".into(),
        },
        0xE1 => "screensaver cloud id".into(),
        0xFD => "firmware tag".into(),
        0xFE => match TypedValue::decode(v) {
            Some(TypedValue::U32(t)) => format!("device time {t}"),
            _ => le_u32(v)
                .map(|t| format!("device time {t}"))
                .unwrap_or_else(|| "device time".into()),
        },
        _ => return None,
    };
    Some(s)
}

/// The status read the A2345/A91B2 way (§6.1, Unverified), but only when it
/// looks like one: firmware `A2` as text, which the A2687 never sends (its
/// `A2` is a u16). Empty otherwise.
pub fn a2345_summary(tlvs: &[Tlv]) -> Vec<String> {
    let s = prime_proto::a2345::Status::from_tlvs(tlvs);
    let Some(fw) = &s.firmware else {
        return Vec::new();
    };
    let names = prime_proto::models::Model::by_code("A2345").map_or(&[][..], |m| m.ports);
    let mut out = vec![format!(
        "as an A2345/A91B2 status (§6.1, unverified): firmware {fw:?}"
    )];
    for (name, p) in s.named_ports(names) {
        out.push(format!(
            "  {name}: active={} {:.3} V {:.3} A {:.2} W extra={}",
            u8::from(p.active),
            f64::from(p.millivolts) / 1000.0,
            f64::from(p.milliamps) / 1000.0,
            p.watts(),
            hex(&p.extra)
        ));
    }
    if let Some(c) = s.capabilities {
        out.push(format!(
            "  capabilities {:#x}: {}",
            c.0,
            c.names().join(", ")
        ));
    }
    if let Some(b) = s.brightness {
        out.push(format!("  brightness {b}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a2345_summary_only_for_text_firmware() {
        use prime_proto::tlv::parse_tlvs;
        let a2687 = parse_tlvs(&[0xA2, 0x03, 0x02, 0x4A, 0x06]).unwrap();
        assert!(a2345_summary(&a2687).is_empty());
        let a2345 = parse_tlvs(&[
            0xA2, 0x04, 0x00, b'1', b'.', b'0', 0xA4, 0x07, 1, 0x88, 0x13, 0xE8, 0x03, 0xF4, 0x01,
        ])
        .unwrap();
        let l = a2345_summary(&a2345);
        assert!(l[0].contains("\"1.0\""), "{l:?}");
        assert!(
            l[1].contains("C1: active=1 5.000 V 1.000 A 5.00 W"),
            "{l:?}"
        );
    }

    #[test]
    fn status_detection() {
        assert_eq!(
            response_status(&[0x00, 0xA1, 0x01, 0x31]),
            Some(BleStatus::Success)
        );
        assert_eq!(
            response_status(&[0x04, 0xA1, 0x01, 0x31]),
            Some(BleStatus::ParameterVerifyFailed)
        );
        assert_eq!(
            response_status(&[0x02]),
            Some(BleStatus::AccountVerifyFailed)
        );
        assert_eq!(
            response_status(&[0xA0, 0x01, 0x02, 0xA1, 0x00]),
            Some(BleStatus::AccountVerifyFailed)
        );
        assert_eq!(response_status(&[0xA1, 0x01, 0x31]), None);
    }

    #[test]
    fn port_record_decodes() {
        // 20.08 V, 4.444 A, 89.15 W (charger.md example)
        let v = [4u8, 1, 0x70, 0x4E, 0x5C, 0x11, 0xD3, 0x22];
        let s = port_record(&v).unwrap();
        assert!(
            s.contains("20.080 V") && s.contains("4.444 A") && s.contains("89.15 W"),
            "{s}"
        );
    }
}
