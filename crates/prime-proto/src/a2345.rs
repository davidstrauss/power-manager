//! A2345 (250W Prime Charger) and A91B2 (240W Charging Station) status
//! decoding: the all-info reply `0A 00` and the live `03 03` push (§6.1).
//!
//! **Everything here is Unverified.** No capture of either model is public;
//! the layout comes from §6.1, and where §6.1 leaves a detail open the
//! decoder accepts more than one form (typed or untyped values). This module
//! only decodes; the app never connects to these models (see
//! [`crate::models`]), and `prime-probe` uses it to print what a read-only
//! probe of one returns.
//!
//! | TLV | Content (§6.1) |
//! |---|---|
//! | `A2` | firmware version string |
//! | `A3` | error code |
//! | `A4`–`A9` | six port records: `active, mV u16, mA u16, cW u16 [, 3 unknown bytes]` |
//! | `AA`–`AE` | per-port control records (layout unknown, kept raw) |
//! | `AF` | theme |
//! | `B0` | screen timeout index |
//! | `B1` | charging mode |
//! | `B2` | upgrading flag |
//! | `B3` | brightness |
//! | `B6` | firmware version code |
//! | `B7` | capability bitmask ([`Capabilities`]) |
//! | `BD` | identified device per USB-C port (VID/PID) |
//! | `FE` | device time |

use crate::tlv::{find, Tlv, TypedValue};

/// Number of port records (`A4`–`A9`).
pub const PORT_RECORDS: usize = 6;
pub const TAG_FIRMWARE_TEXT: u8 = 0xA2;
pub const TAG_ERROR: u8 = 0xA3;
/// TLV of the first port record.
pub const TAG_PORT_FIRST: u8 = 0xA4;
/// TLV of the first per-port control record (`AA`–`AE`).
pub const TAG_CONTROL_FIRST: u8 = 0xAA;
pub const CONTROL_RECORDS: usize = 5;
pub const TAG_THEME: u8 = 0xAF;
pub const TAG_SCREEN_TIMEOUT: u8 = 0xB0;
pub const TAG_CHARGING_MODE: u8 = 0xB1;
pub const TAG_UPGRADING: u8 = 0xB2;
pub const TAG_BRIGHTNESS: u8 = 0xB3;
pub const TAG_FIRMWARE_CODE: u8 = 0xB6;
pub const TAG_CAPABILITIES: u8 = 0xB7;
pub const TAG_IDENTIFIED: u8 = 0xBD;
pub const TAG_DEVICE_TIME: u8 = 0xFE;

/// The type byte of a "bytes" TLV value (§5.2).
const TYPE_BYTES: u8 = 4;

/// One port record (§6.1): 7–10 bytes, the same scaling as the A2687's.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct PortRecord {
    pub active: bool,
    pub millivolts: u16,
    pub milliamps: u16,
    /// Power in 0.01 W units.
    pub centiwatts: u16,
    /// Bytes 7–9, meaning unknown (perhaps the protocol in use).
    pub extra: Vec<u8>,
}

impl PortRecord {
    /// Parse a record, with or without the leading "bytes" type byte (the
    /// A2687 sends one, §12). A first byte of 4 followed by 7–10 bytes is
    /// read as the type byte, since `active` is a flag.
    pub fn parse(v: &[u8]) -> Option<Self> {
        let d = match v {
            [TYPE_BYTES, rest @ ..] if (7..=10).contains(&rest.len()) => rest,
            _ if (7..=10).contains(&v.len()) => v,
            _ => return None,
        };
        let u16_at = |i: usize| u16::from_le_bytes([d[i], d[i + 1]]);
        Some(PortRecord {
            active: d[0] != 0,
            millivolts: u16_at(1),
            milliamps: u16_at(3),
            centiwatts: u16_at(5),
            extra: d[7..].to_vec(),
        })
    }

    pub fn watts(&self) -> f64 {
        f64::from(self.centiwatts) / 100.0
    }
}

/// The capability bitmask of `B7` (§6.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Capabilities(pub u32);

impl Capabilities {
    pub const CUSTOM_MODE: u32 = 0x1;
    pub const CLOCK: u32 = 0x2;
    pub const PORT_PROTOCOL: u32 = 0x10;
    pub const COMPATIBILITY: u32 = 0x20;
    pub const UFCS: u32 = 0x100;
    pub const DEVICE_IDENTIFICATION: u32 = 0x200;

    const NAMES: [(u32, &'static str); 6] = [
        (Self::CUSTOM_MODE, "custom charging mode"),
        (Self::CLOCK, "clock"),
        (Self::PORT_PROTOCOL, "per-port protocol"),
        (Self::COMPATIBILITY, "compatibility mode"),
        (Self::UFCS, "UFCS"),
        (Self::DEVICE_IDENTIFICATION, "device identification"),
    ];

    pub fn has(self, bit: u32) -> bool {
        self.0 & bit != 0
    }

    /// The names of the bits set, in bit order; unknown bits are left out.
    pub fn names(self) -> Vec<&'static str> {
        Self::NAMES
            .iter()
            .filter(|(b, _)| self.has(*b))
            .map(|(_, n)| *n)
            .collect()
    }
}

/// An attached device's USB IDs from `BD`. The layout is guessed from the
/// A2687's `B4` (§12): VID u16 LE, PID u16 LE per port, with `FFFA`–`FFFF`
/// meaning "nothing attached".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsbId {
    pub vid: u16,
    pub pid: u16,
}

/// Read a small unsigned value, typed (`01 v`, `02 lo hi`, `03 …`) or raw
/// (one, two, or four bytes).
fn scalar(v: &[u8]) -> Option<u32> {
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

fn small(tlvs: &[Tlv], tag: u8) -> Option<u8> {
    find(tlvs, tag)
        .and_then(scalar)
        .and_then(|v| u8::try_from(v).ok())
}

/// A printable string, typed (`00 …`) or raw ASCII.
fn text(v: &[u8]) -> Option<String> {
    let raw = match v {
        [0, rest @ ..] => rest,
        _ => v,
    };
    let s = std::str::from_utf8(raw).ok()?.trim_end_matches('\0');
    (!s.is_empty() && s.chars().all(|c| c.is_ascii_graphic() || c == ' ')).then(|| s.to_string())
}

/// Strip a leading "bytes" type byte when the rest has the expected shape.
fn untyped(v: &[u8], ok: impl Fn(usize) -> bool) -> &[u8] {
    match v {
        [TYPE_BYTES, rest @ ..] if ok(rest.len()) && !ok(v.len()) => rest,
        _ => v,
    }
}

fn usb_ids(v: &[u8]) -> Option<Vec<Option<UsbId>>> {
    let d = untyped(v, |n| n > 0 && n % 4 == 0);
    if d.is_empty() || d.len() % 4 != 0 {
        return None;
    }
    Some(
        d.as_chunks::<4>()
            .0
            .iter()
            .map(|c| {
                let vid = u16::from_le_bytes([c[0], c[1]]);
                let pid = u16::from_le_bytes([c[2], c[3]]);
                (vid < 0xFFFA).then_some(UsbId { vid, pid })
            })
            .collect(),
    )
}

/// The decoded A2345/A91B2 status. Fields the frame did not carry are `None`.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Status {
    pub firmware: Option<String>,
    pub firmware_code: Option<u32>,
    pub error: Option<u32>,
    pub ports: [Option<PortRecord>; PORT_RECORDS],
    /// `AA`–`AE` as sent.
    pub controls: [Option<Vec<u8>>; CONTROL_RECORDS],
    pub theme: Option<u8>,
    pub screen_timeout: Option<u8>,
    pub charging_mode: Option<u8>,
    pub upgrading: Option<bool>,
    pub brightness: Option<u8>,
    pub capabilities: Option<Capabilities>,
    /// One entry per USB-C port; `None` = nothing attached.
    pub identified: Option<Vec<Option<UsbId>>>,
    pub device_time: Option<u32>,
}

impl Status {
    pub fn from_tlvs(tlvs: &[Tlv]) -> Status {
        let mut s = Status {
            firmware: find(tlvs, TAG_FIRMWARE_TEXT).and_then(text),
            firmware_code: find(tlvs, TAG_FIRMWARE_CODE).and_then(scalar),
            error: find(tlvs, TAG_ERROR).and_then(scalar),
            theme: small(tlvs, TAG_THEME),
            screen_timeout: small(tlvs, TAG_SCREEN_TIMEOUT),
            charging_mode: small(tlvs, TAG_CHARGING_MODE),
            upgrading: small(tlvs, TAG_UPGRADING).map(|v| v != 0),
            brightness: small(tlvs, TAG_BRIGHTNESS).filter(|v| *v <= 100),
            capabilities: find(tlvs, TAG_CAPABILITIES)
                .and_then(scalar)
                .map(Capabilities),
            identified: find(tlvs, TAG_IDENTIFIED).and_then(usb_ids),
            device_time: find(tlvs, TAG_DEVICE_TIME).and_then(scalar),
            ..Status::default()
        };
        for (i, p) in s.ports.iter_mut().enumerate() {
            *p = find(tlvs, TAG_PORT_FIRST + i as u8).and_then(PortRecord::parse);
        }
        for (i, c) in s.controls.iter_mut().enumerate() {
            *c = find(tlvs, TAG_CONTROL_FIRST + i as u8).map(<[u8]>::to_vec);
        }
        s
    }

    /// True if the frame carried nothing this decoder knows.
    pub fn is_empty(&self) -> bool {
        *self == Status::default()
    }

    /// Sum of the reported port powers in 0.01 W.
    pub fn total_centiwatts(&self) -> Option<u32> {
        let reported: Vec<_> = self.ports.iter().flatten().collect();
        (!reported.is_empty()).then(|| reported.iter().map(|p| u32::from(p.centiwatts)).sum())
    }

    /// `(port name, record)` for each reported port, named from the model's
    /// port list (see [`crate::models::Model::ports`]); a record beyond the
    /// list is named by its number.
    pub fn named_ports<'a>(
        &'a self,
        names: &'a [&'a str],
    ) -> impl Iterator<Item = (String, &'a PortRecord)> + 'a {
        self.ports.iter().enumerate().filter_map(move |(i, p)| {
            let p = p.as_ref()?;
            let name = names
                .get(i)
                .map(|n| n.to_string())
                .unwrap_or_else(|| format!("Port {}", i + 1));
            Some((name, p))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Model;
    use crate::tlv::parse_tlvs;

    fn h(s: &str) -> Vec<u8> {
        hex::decode(s.replace(' ', "")).unwrap()
    }

    #[test]
    fn port_records() {
        // 20.112 V, 3.917 A, 78.63 W, as the A2687 capture of §12.
        let p = PortRecord::parse(&h("01 904E 4D0F B71E")).unwrap();
        assert!(p.active);
        assert_eq!(
            (p.millivolts, p.milliamps, p.centiwatts),
            (20112, 3917, 7863)
        );
        assert!(p.extra.is_empty());
        assert!((p.watts() - 78.63).abs() < 1e-9);
        // 10-byte record with the three unknown bytes
        let p = PortRecord::parse(&h("00 8813 0000 0000 05 00 01")).unwrap();
        assert!(!p.active);
        assert_eq!(p.millivolts, 5000);
        assert_eq!(p.extra, [5, 0, 1]);
        // typed
        let t = PortRecord::parse(&h("04 01 904E 4D0F B71E 02 00 00")).unwrap();
        assert_eq!(t.centiwatts, 7863);
        assert_eq!(t.extra, [2, 0, 0]);
        // too short or too long
        assert_eq!(PortRecord::parse(&h("01 904E 4D0F B7")), None);
        assert_eq!(PortRecord::parse(&h("01 904E 4D0F B71E 00 00 00 00")), None);
        assert_eq!(PortRecord::parse(&[]), None);
    }

    #[test]
    fn capabilities() {
        let c = Capabilities(0x0213);
        assert!(c.has(Capabilities::CUSTOM_MODE));
        assert!(c.has(Capabilities::CLOCK));
        assert!(c.has(Capabilities::PORT_PROTOCOL));
        assert!(!c.has(Capabilities::COMPATIBILITY));
        assert!(!c.has(Capabilities::UFCS));
        assert_eq!(
            c.names(),
            [
                "custom charging mode",
                "clock",
                "per-port protocol",
                "device identification"
            ]
        );
        assert!(Capabilities(0x8000).names().is_empty());
    }

    #[test]
    fn full_status() {
        // Built from the §6.1 layout: status header, firmware text, error 0,
        // C1 charging and C2 idle (untyped), A1 typed, theme, timeout, mode,
        // brightness, firmware code, capabilities, VID/PID for 4 C ports,
        // device time.
        let payload = h("a1 01 31  a2 08 00 76312e302e3132  a3 02 01 00  \
             a4 07 01 904e 4d0f b71e  a5 0a 00 8813 0000 0000 000000  \
             a8 08 04 01 8813 e803 f401  aa 05 04 01 00 00 00  \
             af 02 01 03  b0 02 01 01  b1 02 01 02  b2 02 01 00  b3 02 01 50  \
             b6 03 02 0a00  b7 03 02 1302  \
             bd 11 04 ac05 1975 faff fbff 1a29 0a11 ffff ffff  fe 05 03 00e1f505");
        let s = Status::from_tlvs(&parse_tlvs(&payload).unwrap());
        assert_eq!(s.firmware.as_deref(), Some("v1.0.12"));
        assert_eq!(s.error, Some(0));
        assert_eq!(s.ports[0].as_ref().unwrap().centiwatts, 7863);
        assert!(!s.ports[1].as_ref().unwrap().active);
        assert_eq!(s.ports[2], None);
        let a1 = s.ports[4].as_ref().unwrap();
        assert_eq!(
            (a1.millivolts, a1.milliamps, a1.centiwatts),
            (5000, 1000, 500)
        );
        assert_eq!(s.total_centiwatts(), Some(7863 + 500));
        assert_eq!(s.controls[0].as_deref(), Some(&h("04 01 00 00 00")[..]));
        assert_eq!(s.controls[1], None);
        assert_eq!(s.theme, Some(3));
        assert_eq!(s.screen_timeout, Some(1));
        assert_eq!(s.charging_mode, Some(2));
        assert_eq!(s.upgrading, Some(false));
        assert_eq!(s.brightness, Some(80));
        assert_eq!(s.firmware_code, Some(10));
        assert!(s
            .capabilities
            .unwrap()
            .has(Capabilities::DEVICE_IDENTIFICATION));
        assert_eq!(
            s.identified.as_deref(),
            Some(
                &[
                    Some(UsbId {
                        vid: 0x05AC,
                        pid: 0x7519
                    }),
                    None,
                    Some(UsbId {
                        vid: 0x291A,
                        pid: 0x110A
                    }),
                    None
                ][..]
            )
        );
        assert_eq!(s.device_time, Some(100_000_000));
        assert!(!s.is_empty());

        let names: Vec<_> = s
            .named_ports(Model::by_code("A2345").unwrap().ports)
            .map(|(n, _)| n)
            .collect();
        assert_eq!(names, ["C1", "C2", "A1"]);
        let names: Vec<_> = s.named_ports(&["X"]).map(|(n, _)| n).collect();
        assert_eq!(names, ["X", "Port 2", "Port 5"]);
    }

    #[test]
    fn raw_values_and_rejects() {
        let s = Status::from_tlvs(
            &parse_tlvs(&h("a2 05 312e302e31 b3 01 c8 b7 05 03 01020000")).unwrap(),
        );
        assert_eq!(s.firmware.as_deref(), Some("1.0.1"));
        assert_eq!(s.brightness, None, "200 is not a brightness");
        assert_eq!(s.capabilities, Some(Capabilities(0x201)));
        let s = Status::from_tlvs(&parse_tlvs(&h("a2 02 01 ff bd 03 01 02 03")).unwrap());
        assert_eq!(s.firmware, None, "not text");
        assert_eq!(s.identified, None, "not whole VID/PID pairs");
        let s = Status::from_tlvs(&parse_tlvs(&h("a1 01 31")).unwrap());
        assert!(s.is_empty());
        assert_eq!(s.total_centiwatts(), None);
    }
}
