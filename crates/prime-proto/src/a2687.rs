//! A2687 (160W Prime Charger) status decoding: the `02 00` snapshot reply and
//! the 1 Hz `03 00` push carry the same TLVs (§12).
//!
//! | TLV | Content | Source |
//! |---|---|---|
//! | `A2` | firmware version code, u16 (1610 = v1.6.1.0) | §12, confirmed |
//! | `A5`/`A6`/`A7` | port C1/C2/C3: `04, active, mV u16, mA u16, cW u16` | §12, confirmed under load |
//! | `A8` | screen-off time index 0..=4 (typed u8) | §16, public work |
//! | `A9` | screen brightness 0..=100 (typed u8) | §11/§12, confirmed live value 80 |
//! | `AA` | charging mode (typed u8: 0 AI, 1 standard) | §16, public work |
//! | `AB` | stored custom charging profile (layout guessed) | §16 |
//! | `AC`/`AD`/`AE` | port C1/C2/C3 control: switch, countdown, cable class | §16, public work |
//! | `AF` | screen orientation 0..=3 (typed u8) | §16, public work |
//! | `B2` | automatic rotation 0/1 (typed u8) | §16, public work |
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
pub const TAG_SCREEN_OFF: u8 = 0xA8;
pub const TAG_BRIGHTNESS: u8 = 0xA9;
pub const TAG_CHARGING_MODE: u8 = 0xAA;
pub const TAG_CUSTOM_PROFILE: u8 = 0xAB;
/// TLV of the first port control record (`AC`, `AD`, `AE`).
pub const TAG_CONTROL_C1: u8 = 0xAC;
pub const TAG_ORIENTATION: u8 = 0xAF;
pub const TAG_AUTO_ROTATE: u8 = 0xB2;
pub const TAG_DEVICE_TIME: u8 = 0xFE;

/// One port control record (`AC`–`AE`, §16): `[04,] switch, countdown
/// running, countdown u32 LE s, remaining u32 LE s, cable class, charging
/// info`. Live idle value: `01 00 2c010000 2c010000 03 00`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct PortControl {
    /// Output switch: true = on.
    pub on: bool,
    pub countdown_running: bool,
    pub countdown_secs: u32,
    pub remaining_secs: u32,
    /// 0 = 3 A/60 W, 1 = 5 A/100 W, 2 = EPR/240 W, 3 = no cable (public work).
    pub cable: u8,
    /// Fast-charge identification of the attached device (0 = none).
    pub charging_info: u8,
}

impl PortControl {
    pub fn parse(v: &[u8]) -> Option<Self> {
        let d = match v {
            [4, rest @ ..] if rest.len() == 12 => rest,
            _ if v.len() == 12 => v,
            _ => return None,
        };
        let u32_at = |i: usize| u32::from_le_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]]);
        Some(PortControl {
            on: d[0] != 0,
            countdown_running: d[1] != 0,
            countdown_secs: u32_at(2),
            remaining_secs: u32_at(6),
            cable: d[10],
            charging_info: d[11],
        })
    }
}

/// The stored custom charging profile from status `AB` (§16):
/// `04, active, auto exit, C1 W, C2 W, C3 W, C1 mask, C2 mask, C3 mask`.
/// The active flag and the port watts are confirmed on hardware (it reads 1
/// while custom mode is on and 0 once another mode is chosen, with the
/// limits kept); the rest is inferred.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CustomProfileGuess {
    /// 1 while custom mode is the charging mode.
    pub active: u8,
    pub auto_exit: u8,
    pub watts: [u8; PORT_COUNT],
    pub masks: [u8; PORT_COUNT],
}

impl CustomProfileGuess {
    pub fn parse(v: &[u8]) -> Option<Self> {
        let d = match v {
            [4, rest @ ..] if rest.len() == 8 => rest,
            _ if v.len() == 8 => v,
            _ => return None,
        };
        Some(CustomProfileGuess {
            active: d[0],
            auto_exit: d[1],
            watts: [d[2], d[3], d[4]],
            masks: [d[5], d[6], d[7]],
        })
    }

    /// The same limits: auto exit and port watts (the active flag and the
    /// masks are left out).
    pub fn same_limits(&self, other: &CustomProfileGuess) -> bool {
        self.auto_exit == other.auto_exit && self.watts == other.watts
    }

    /// The same stored profile, ignoring only the active flag.
    pub fn same_profile(&self, other: &CustomProfileGuess) -> bool {
        self.same_limits(other) && self.masks == other.masks
    }

    /// Port watts as `15/45/0 W`.
    pub fn watts_text(&self) -> String {
        format!("{}/{}/{} W", self.watts[0], self.watts[1], self.watts[2])
    }
}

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
    /// `A8`: screen-off time index, raw (see [`crate::settings::ScreenOffTime`]).
    pub screen_off: Option<u8>,
    /// `AA`: charging mode, raw (see [`crate::settings::ChargingMode`]).
    pub charging_mode: Option<u8>,
    /// `AF`: screen orientation, raw (see [`crate::settings::Orientation`]).
    pub orientation: Option<u8>,
    /// `B2`: automatic rotation.
    pub auto_rotate: Option<bool>,
    /// `AC`–`AE`: per-port control records.
    pub controls: [Option<PortControl>; PORT_COUNT],
    /// `AB` as sent (its layout is only guessed).
    pub custom_profile: Option<Vec<u8>>,
}

fn small(tlvs: &[Tlv], tag: u8) -> Option<u8> {
    find(tlvs, tag)
        .and_then(scalar)
        .and_then(|v| u8::try_from(v).ok())
}

impl Status {
    pub fn from_tlvs(tlvs: &[Tlv]) -> Status {
        let mut s = Status {
            firmware: find(tlvs, TAG_FIRMWARE)
                .and_then(scalar)
                .and_then(|v| u16::try_from(v).ok())
                .filter(|v| *v > 0)
                .map(FirmwareVersion),
            brightness: small(tlvs, TAG_BRIGHTNESS).filter(|v| *v <= 100),
            device_time: find(tlvs, TAG_DEVICE_TIME).and_then(scalar),
            screen_off: small(tlvs, TAG_SCREEN_OFF),
            charging_mode: small(tlvs, TAG_CHARGING_MODE),
            orientation: small(tlvs, TAG_ORIENTATION),
            auto_rotate: small(tlvs, TAG_AUTO_ROTATE).map(|v| v != 0),
            custom_profile: find(tlvs, TAG_CUSTOM_PROFILE).map(<[u8]>::to_vec),
            ..Status::default()
        };
        for (i, p) in s.ports.iter_mut().enumerate() {
            *p = find(tlvs, TAG_PORT_C1 + i as u8).and_then(PortReading::parse);
        }
        for (i, c) in s.controls.iter_mut().enumerate() {
            *c = find(tlvs, TAG_CONTROL_C1 + i as u8).and_then(PortControl::parse);
        }
        s
    }

    /// The port delivering the most power, if any port is active.
    pub fn busiest_port(&self) -> Option<usize> {
        self.ports
            .iter()
            .enumerate()
            .filter_map(|(i, p)| p.filter(PortReading::active).map(|p| (i, p.centiwatts)))
            .max_by_key(|(i, cw)| (*cw, std::cmp::Reverse(*i)))
            .map(|(i, _)| i)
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
        for (mine, theirs) in self.controls.iter_mut().zip(newer.controls.iter()) {
            if theirs.is_some() {
                *mine = *theirs;
            }
        }
        fn take<T: Clone>(mine: &mut Option<T>, theirs: &Option<T>) {
            if theirs.is_some() {
                mine.clone_from(theirs);
            }
        }
        take(&mut self.screen_off, &newer.screen_off);
        take(&mut self.charging_mode, &newer.charging_mode);
        take(&mut self.orientation, &newer.orientation);
        take(&mut self.auto_rotate, &newer.auto_rotate);
        take(&mut self.custom_profile, &newer.custom_profile);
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
    fn settings_tlvs() {
        // Values from a published push capture (LYJW131) plus our live AC.
        let payload = h(
            "a8 02 01 01  aa 02 01 00  ab 09 04 00 00 00 37 69 00 3b 3b  \
             ac 0d 04 01 00 2c010000 2c010000 03 00  ad 0c 00 00 00000000 00000000 02 01  \
             af 02 01 02  b2 02 01 01",
        );
        let s = Status::from_tlvs(&parse_tlvs(&payload).unwrap());
        assert_eq!(s.screen_off, Some(1));
        assert_eq!(s.charging_mode, Some(0));
        assert_eq!(s.orientation, Some(2));
        assert_eq!(s.auto_rotate, Some(true));
        let c1 = s.controls[0].unwrap();
        assert!(c1.on && !c1.countdown_running);
        assert_eq!(
            (c1.countdown_secs, c1.remaining_secs, c1.cable),
            (300, 300, 3)
        );
        let c2 = s.controls[1].unwrap();
        assert!(!c2.on);
        assert_eq!((c2.cable, c2.charging_info), (2, 1));
        assert_eq!(s.controls[2], None);
        let g = CustomProfileGuess::parse(s.custom_profile.as_deref().unwrap()).unwrap();
        assert_eq!(g.watts, [0, 55, 105]);
        assert_eq!(g.masks, [0, 0x3B, 0x3B]);
        assert_eq!(PortControl::parse(&h("04 01 02")), None);
    }

    #[test]
    fn stored_profile_comparisons() {
        // The user's profile before and after a custom-mode round trip (§16).
        let stored = CustomProfileGuess::parse(&h("04 00 00 0f 2d 00 02 3b 00")).unwrap();
        assert_eq!(stored.active, 0);
        assert_eq!(stored.watts, [15, 45, 0]);
        assert_eq!(stored.watts_text(), "15/45/0 W");
        let active = CustomProfileGuess::parse(&h("01 00 0f 2d 00 02 3b 00")).unwrap();
        assert_eq!(active.active, 1);
        assert!(stored.same_profile(&active), "only the active flag differs");
        let masks = CustomProfileGuess::parse(&h("00 00 0f 2d 00 3b 3b 00")).unwrap();
        assert!(stored.same_limits(&masks) && !stored.same_profile(&masks));
        let other = CustomProfileGuess::parse(&h("00 00 64 1e 1e 3b 3b 3b")).unwrap();
        assert!(!stored.same_limits(&other));
        assert_eq!(CustomProfileGuess::parse(&h("04 00 0f")), None);
    }

    #[test]
    fn busiest_port() {
        let mut s = Status::default();
        assert_eq!(s.busiest_port(), None);
        let p = |cw| {
            Some(PortReading {
                mode: 1,
                centiwatts: cw,
                ..PortReading::default()
            })
        };
        s.ports = [p(100), p(7863), Some(PortReading::default())];
        assert_eq!(s.busiest_port(), Some(1));
        s.ports = [p(500), p(500), None];
        assert_eq!(s.busiest_port(), Some(0), "ties go to the lower port");
    }

    #[test]
    fn merge_keeps_missing_fields() {
        let mut a = Status::from_tlvs(&parse_tlvs(&h("a2 03 02 4a06 a9 02 01 50")).unwrap());
        let b = Status::from_tlvs(&parse_tlvs(&h("a9 02 01 28")).unwrap());
        a.merge(&b);
        assert_eq!(a.brightness, Some(40));
        assert_eq!(a.firmware, Some(FirmwareVersion(1610)));
        let c = Status::from_tlvs(&parse_tlvs(&h("aa 02 01 01")).unwrap());
        a.merge(&c);
        assert_eq!(a.charging_mode, Some(1));
        assert_eq!(a.brightness, Some(40));
    }
}
