//! A2687 (160W Prime Charger) status decoding: the `02 00` snapshot reply and
//! the 1 Hz `03 00` push carry the same TLVs (§12).
//!
//! | TLV | Content | Source |
//! |---|---|---|
//! | `A2` | firmware version code, u16 (1610 = v1.6.1.0) | §12, confirmed |
//! | `A5`/`A6`/`A7` | port C1/C2/C3: `04, active, mV u16, mA u16, cW u16` | §12, confirmed under load |
//! | `A9` | screen brightness 0..=100 (typed u8) | §11/§12, confirmed live value 80 |
//! | `FE` | device time, u32 | §12 |

use crate::tlv::{find, Tlv, TypedValue};
use std::fmt;

/// Number of USB-C ports.
pub const PORT_COUNT: usize = 3;
/// Port names in TLV order (`A5`, `A6`, `A7`).
pub const PORT_NAMES: [&str; PORT_COUNT] = ["C1", "C2", "C3"];
/// TLV of the first port record.
pub const TAG_PORT_C1: u8 = 0xA5;
pub const TAG_FIRMWARE: u8 = 0xA2;
pub const TAG_BRIGHTNESS: u8 = 0xA9;
pub const TAG_DEVICE_TIME: u8 = 0xFE;

/// One port record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct PortReading {
    /// The byte after the type tag: 0 idle, 1 active (other values unseen).
    pub mode: u8,
    pub millivolts: u16,
    pub milliamps: u16,
    /// Power in 0.01 W units, as the charger reports it.
    pub centiwatts: u16,
}

impl PortReading {
    /// Parse `04, mode, mV u16, mA u16, cW u16 [, ...]` (typed) or the same
    /// without the leading type byte.
    pub fn parse(v: &[u8]) -> Option<Self> {
        let d = match v {
            [4, rest @ ..] if rest.len() >= 7 => rest,
            _ if v.len() == 7 => v,
            _ => return None,
        };
        let u16_at = |i: usize| u16::from_le_bytes([d[i], d[i + 1]]);
        Some(PortReading {
            mode: d[0],
            millivolts: u16_at(1),
            milliamps: u16_at(3),
            centiwatts: u16_at(5),
        })
    }

    pub fn active(&self) -> bool {
        self.mode != 0
    }

    pub fn volts(&self) -> f64 {
        f64::from(self.millivolts) / 1000.0
    }

    pub fn amps(&self) -> f64 {
        f64::from(self.milliamps) / 1000.0
    }

    pub fn watts(&self) -> f64 {
        f64::from(self.centiwatts) / 100.0
    }
}

/// The firmware version code from status `A2`: the decimal digits of the
/// number are the dotted version (1610 = v1.6.1.0, matching the cloud).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FirmwareVersion(pub u16);

impl fmt::Display for FirmwareVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let digits = format!("{:04}", self.0);
        let dotted: Vec<String> = digits.chars().map(String::from).collect();
        write!(f, "v{}", dotted.join("."))
    }
}

/// Read a small unsigned value that is either typed (`01 v`, `02 lo hi`) or
/// raw (one or two bytes).
fn scalar(v: &[u8]) -> Option<u32> {
    match TypedValue::decode(v) {
        Some(TypedValue::U8(x)) => Some(x.into()),
        Some(TypedValue::U16(x)) => Some(x.into()),
        Some(TypedValue::U32(x)) => Some(x),
        _ => match v {
            [a] => Some((*a).into()),
            [a, b] => Some(u16::from_le_bytes([*a, *b]).into()),
            _ => None,
        },
    }
}

/// The decoded subset of an A2687 status (snapshot or push). Fields the frame
/// did not carry are `None`.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Status {
    pub firmware: Option<FirmwareVersion>,
    pub brightness: Option<u8>,
    pub ports: [Option<PortReading>; PORT_COUNT],
    pub device_time: Option<u32>,
}

impl Status {
    pub fn from_tlvs(tlvs: &[Tlv]) -> Status {
        let mut s = Status {
            firmware: find(tlvs, TAG_FIRMWARE)
                .and_then(scalar)
                .and_then(|v| u16::try_from(v).ok())
                .filter(|v| *v > 0)
                .map(FirmwareVersion),
            brightness: find(tlvs, TAG_BRIGHTNESS)
                .and_then(scalar)
                .and_then(|v| u8::try_from(v).ok())
                .filter(|v| *v <= 100),
            device_time: find(tlvs, TAG_DEVICE_TIME).and_then(scalar),
            ..Status::default()
        };
        for (i, p) in s.ports.iter_mut().enumerate() {
            *p = find(tlvs, TAG_PORT_C1 + i as u8).and_then(PortReading::parse);
        }
        s
    }

    /// True if the frame carried nothing this decoder knows.
    pub fn is_empty(&self) -> bool {
        *self == Status::default()
    }

    /// Sum of the port powers in 0.01 W, if any port was reported.
    pub fn total_centiwatts(&self) -> Option<u32> {
        let reported: Vec<_> = self.ports.iter().flatten().collect();
        if reported.is_empty() {
            return None;
        }
        Some(reported.iter().map(|p| u32::from(p.centiwatts)).sum())
    }

    /// Take every field `newer` carries, keeping ours where it has none.
    pub fn merge(&mut self, newer: &Status) {
        if newer.firmware.is_some() {
            self.firmware = newer.firmware;
        }
        if newer.brightness.is_some() {
            self.brightness = newer.brightness;
        }
        if newer.device_time.is_some() {
            self.device_time = newer.device_time;
        }
        for (mine, theirs) in self.ports.iter_mut().zip(newer.ports.iter()) {
            if theirs.is_some() {
                *mine = *theirs;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tlv::parse_tlvs;

    fn h(s: &str) -> Vec<u8> {
        hex::decode(s.replace(' ', "")).unwrap()
    }

    #[test]
    fn port_record_under_load() {
        // §12: C1 at 20.112 V, 3.917 A, 78.63 W.
        let p = PortReading::parse(&h("04 01 904E 4D0F B71E")).unwrap();
        assert!(p.active());
        assert_eq!(p.millivolts, 20112);
        assert_eq!(p.milliamps, 3917);
        assert_eq!(p.centiwatts, 7863);
        assert!((p.watts() - 78.63).abs() < 1e-9);
        assert!((p.volts() - 20.112).abs() < 1e-9);
        // untyped form, and garbage
        assert_eq!(PortReading::parse(&h("01 904E 4D0F B71E")), Some(p));
        assert_eq!(PortReading::parse(&h("04 01 02")), None);
        let idle = PortReading::parse(&h("04 00 0000 0000 0000")).unwrap();
        assert!(!idle.active());
    }

    #[test]
    fn firmware_formatting() {
        assert_eq!(FirmwareVersion(1610).to_string(), "v1.6.1.0");
        assert_eq!(FirmwareVersion(52).to_string(), "v0.0.5.2");
        assert_eq!(FirmwareVersion(0x064A).to_string(), "v1.6.1.0");
    }

    #[test]
    fn status_from_push() {
        // Shaped like the live 03 00 push: status header, firmware, three
        // ports, brightness 80, device time 0.
        let payload = h("a1 01 31  a2 03 02 4a06  \
             a5 08 04 01 904e 4d0f b71e  a6 08 04 00 0000 0000 0000  \
             a7 08 04 00 0000 0000 0000  a9 02 01 50  fe 05 03 00000000");
        let s = Status::from_tlvs(&parse_tlvs(&payload).unwrap());
        assert_eq!(s.firmware, Some(FirmwareVersion(1610)));
        assert_eq!(s.brightness, Some(80));
        assert_eq!(s.device_time, Some(0));
        assert!(s.ports[0].unwrap().active());
        assert!(!s.ports[1].unwrap().active());
        assert_eq!(s.total_centiwatts(), Some(7863));
        assert!(!s.is_empty());
    }

    #[test]
    fn raw_scalars_and_out_of_range() {
        let s = Status::from_tlvs(&parse_tlvs(&h("a2 02 4a06 a9 01 50")).unwrap());
        assert_eq!(s.firmware, Some(FirmwareVersion(1610)));
        assert_eq!(s.brightness, Some(80));
        let s = Status::from_tlvs(&parse_tlvs(&h("a9 02 01 c8")).unwrap());
        assert_eq!(s.brightness, None, "200 is not a brightness");
        let s = Status::from_tlvs(&parse_tlvs(&h("a1 01 31")).unwrap());
        assert!(s.is_empty());
        assert_eq!(s.total_centiwatts(), None);
    }

    #[test]
    fn merge_keeps_missing_fields() {
        let mut a = Status::from_tlvs(&parse_tlvs(&h("a2 03 02 4a06 a9 02 01 50")).unwrap());
        let b = Status::from_tlvs(&parse_tlvs(&h("a9 02 01 28")).unwrap());
        a.merge(&b);
        assert_eq!(a.brightness, Some(40));
        assert_eq!(a.firmware, Some(FirmwareVersion(1610)));
    }
}
