//! A2687 setting writes (§16): typed values, the request bodies, and which
//! status field reflects each write.
//!
//! Every write is a post-handshake command with function byte 0x0F and the
//! "single-value envelope" of the brightness write (§13): `A1 01 21`, the
//! fields as typed TLVs, then the bare trailer `FE 04 <u32 LE time>`. The
//! charger answers `0A xx` with a leading status byte; an acknowledgement only
//! means the opcode exists, so callers confirm a write by reading status back
//! ([`Write::reflected`]).

use crate::a2687::{Status, PORT_COUNT, PORT_NAMES};
use crate::opcodes;
use crate::requests::Brightness;
use crate::tlv::{encode_command, LengthMode, Trailer, Value};
use std::fmt;
use std::str::FromStr;

/// A USB-C port, by index (0 = C1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Port(u8);

impl Port {
    pub const ALL: [Port; PORT_COUNT] = [Port(0), Port(1), Port(2)];

    pub fn new(index: usize) -> Option<Port> {
        (index < PORT_COUNT).then_some(Port(index as u8))
    }

    pub fn index(self) -> usize {
        self.0.into()
    }

    pub fn name(self) -> &'static str {
        PORT_NAMES[self.index()]
    }
}

impl fmt::Display for Port {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Port {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let t = s.trim().to_ascii_uppercase();
        let t = t.strip_prefix('C').unwrap_or(&t);
        match t.parse::<usize>() {
            Ok(n @ 1..=PORT_COUNT) => Ok(Port((n - 1) as u8)),
            _ => Err(format!("{s:?} is not a port (C1, C2 or C3)")),
        }
    }
}

/// A setting value with a fixed list of choices.
pub trait Choice: Copy + Eq + Sized + 'static {
    /// Every choice, in wire order.
    const ALL: &'static [Self];
    fn wire(self) -> u8;
    /// Short CLI name.
    fn key(self) -> &'static str;
    /// Human label.
    fn label(self) -> &'static str;

    fn from_wire(v: u8) -> Option<Self> {
        Self::ALL.iter().copied().find(|c| c.wire() == v)
    }

    fn parse_key(s: &str) -> Result<Self, String> {
        let t = s.trim().to_ascii_lowercase();
        Self::ALL
            .iter()
            .copied()
            .find(|c| c.key() == t)
            .ok_or_else(|| {
                let keys: Vec<_> = Self::ALL.iter().map(|c| c.key()).collect();
                format!("{s:?} is not one of {}", keys.join(", "))
            })
    }
}

/// Charging mode (`02 06` A2, status `AA`). Custom modes exist but carry a
/// profile; see [`CustomPower`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChargingMode {
    /// "AI" / intelligent allocation (the default).
    Intelligent,
    Standard,
}

impl Choice for ChargingMode {
    const ALL: &'static [Self] = &[ChargingMode::Intelligent, ChargingMode::Standard];

    fn wire(self) -> u8 {
        match self {
            ChargingMode::Intelligent => 0,
            ChargingMode::Standard => 1,
        }
    }

    fn key(self) -> &'static str {
        match self {
            ChargingMode::Intelligent => "ai",
            ChargingMode::Standard => "standard",
        }
    }

    fn label(self) -> &'static str {
        match self {
            ChargingMode::Intelligent => "Intelligent",
            ChargingMode::Standard => "Standard",
        }
    }
}

/// Screen-off time (`02 03` A2, status `A8`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScreenOffTime {
    Secs30,
    Min1,
    Min5,
    Min30,
    Hours12,
}

impl Choice for ScreenOffTime {
    const ALL: &'static [Self] = &[
        ScreenOffTime::Secs30,
        ScreenOffTime::Min1,
        ScreenOffTime::Min5,
        ScreenOffTime::Min30,
        ScreenOffTime::Hours12,
    ];

    fn wire(self) -> u8 {
        self as u8
    }

    fn key(self) -> &'static str {
        match self {
            ScreenOffTime::Secs30 => "30s",
            ScreenOffTime::Min1 => "1min",
            ScreenOffTime::Min5 => "5min",
            ScreenOffTime::Min30 => "30min",
            ScreenOffTime::Hours12 => "12h",
        }
    }

    fn label(self) -> &'static str {
        match self {
            ScreenOffTime::Secs30 => "30 seconds",
            ScreenOffTime::Min1 => "1 minute",
            ScreenOffTime::Min5 => "5 minutes",
            ScreenOffTime::Min30 => "30 minutes",
            ScreenOffTime::Hours12 => "12 hours",
        }
    }
}

/// Screen orientation (`02 0B` A2, status `AF`): where the top of the
/// picture points. Setting it switches automatic rotation off.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Orientation {
    Up,
    Left,
    Down,
    Right,
}

impl Choice for Orientation {
    const ALL: &'static [Self] = &[
        Orientation::Up,
        Orientation::Left,
        Orientation::Down,
        Orientation::Right,
    ];

    fn wire(self) -> u8 {
        self as u8
    }

    fn key(self) -> &'static str {
        match self {
            Orientation::Up => "up",
            Orientation::Left => "left",
            Orientation::Down => "down",
            Orientation::Right => "right",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Orientation::Up => "Upright",
            Orientation::Left => "Rotated Left",
            Orientation::Down => "Upside Down",
            Orientation::Right => "Rotated Right",
        }
    }
}

/// Per-port protocol mask bits of a custom profile (§16, public work).
pub mod protocol {
    pub const SCP: u8 = 0x01;
    pub const UFCS: u8 = 0x02;
    pub const PD_12V: u8 = 0x04;
    pub const PPS_5_11V: u8 = 0x08;
    pub const PPS_5_16V: u8 = 0x10;
    pub const PPS_4_5_21V: u8 = 0x20;
    /// The default mask the official app uses (also seen in status `AB`).
    pub const DEFAULT: u8 = SCP | UFCS | PPS_5_11V | PPS_5_16V | PPS_4_5_21V;
}

/// EXPERIMENTAL (§16, low confidence): a custom charging profile, the only
/// known way to cap output. Each port gets 0 (off) or 15..=140 W, at most
/// 160 W in total.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CustomPower {
    /// The A2 mode value for "custom": the sources disagree (2 or 4).
    pub mode: u8,
    pub profile: u8,
    pub auto_exit: bool,
    pub watts: [u8; PORT_COUNT],
    pub masks: [u8; PORT_COUNT],
}

impl CustomPower {
    pub const MIN_PORT_W: u8 = 15;
    pub const MAX_PORT_W: u8 = 140;
    pub const MAX_TOTAL_W: u32 = 160;

    pub fn new(mode: u8, watts: [u8; PORT_COUNT]) -> Result<Self, String> {
        for (w, name) in watts.iter().zip(PORT_NAMES) {
            if *w != 0 && !(Self::MIN_PORT_W..=Self::MAX_PORT_W).contains(w) {
                return Err(format!(
                    "{name}: {w} W is outside 0 or {}..={} W",
                    Self::MIN_PORT_W,
                    Self::MAX_PORT_W
                ));
            }
        }
        let total: u32 = watts.iter().map(|w| u32::from(*w)).sum();
        if total > Self::MAX_TOTAL_W {
            return Err(format!(
                "the ports add up to {total} W, more than {} W",
                Self::MAX_TOTAL_W
            ));
        }
        Ok(CustomPower {
            mode,
            profile: 1,
            auto_exit: false,
            watts,
            masks: watts.map(|w| if w == 0 { 0 } else { protocol::DEFAULT }),
        })
    }
}

/// One setting write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Write {
    Brightness(Brightness),
    PortSwitch {
        port: Port,
        on: bool,
    },
    ChargingMode(ChargingMode),
    ScreenOff(ScreenOffTime),
    Orientation(Orientation),
    AutoRotate(bool),
    /// EXPERIMENTAL, see [`CustomPower`].
    CustomPower(CustomPower),
}

/// Whether status shows a write as applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reflected {
    Yes,
    No,
    /// The reflecting field was not in the status.
    Unknown,
}

fn single(v: u8, t: u32) -> Vec<u8> {
    command(&[(0xA2, Value::U8(v))], t)
}

fn command(fields: &[(u8, Value)], t: u32) -> Vec<u8> {
    encode_command(fields, Trailer::Bare(t), LengthMode::Short).expect("short")
}

impl Write {
    pub fn opcode(&self) -> u16 {
        match self {
            Write::Brightness(_) => opcodes::SET_BRIGHTNESS,
            Write::PortSwitch { .. } => opcodes::SET_PORT_SWITCH,
            Write::ChargingMode(_) | Write::CustomPower(_) => opcodes::SET_CHARGING_MODE,
            Write::ScreenOff(_) => opcodes::SET_SCREEN_OFF_TIME,
            Write::Orientation(_) => opcodes::SET_SCREEN_ORIENTATION,
            Write::AutoRotate(_) => opcodes::SET_AUTO_ROTATE,
        }
    }

    /// The plaintext request body with trailer time `t`.
    pub fn body(&self, t: u32) -> Vec<u8> {
        match *self {
            Write::Brightness(b) => single(b.percent(), t),
            Write::PortSwitch { port, on } => command(
                &[(0xA2, Value::U8(port.0)), (0xA3, Value::U8(on.into()))],
                t,
            ),
            Write::ChargingMode(m) => single(m.wire(), t),
            Write::ScreenOff(s) => single(s.wire(), t),
            Write::Orientation(o) => single(o.wire(), t),
            Write::AutoRotate(on) => single(on.into(), t),
            Write::CustomPower(c) => {
                let mut a3 = vec![c.profile, c.auto_exit.into()];
                a3.extend_from_slice(&c.watts);
                let a4: Vec<u8> = c.masks.iter().flat_map(|m| [*m, 0, 0]).collect();
                command(
                    &[
                        (0xA2, Value::U8(c.mode)),
                        (0xA3, Value::Bytes(a3)),
                        (0xA4, Value::Bytes(a4)),
                    ],
                    t,
                )
            }
        }
    }

    /// The status TLV that reflects the write, e.g. "A8" or "AD[1]".
    pub fn reflecting_tlv(&self) -> String {
        match self {
            Write::Brightness(_) => "A9".into(),
            Write::PortSwitch { port, .. } => format!("{:02X}[1]", 0xAC + port.0),
            Write::ChargingMode(_) | Write::CustomPower(_) => "AA".into(),
            Write::ScreenOff(_) => "A8".into(),
            Write::Orientation(_) => "AF".into(),
            Write::AutoRotate(_) => "B2".into(),
        }
    }

    /// The value the write should leave in the reflecting field.
    pub fn expected(&self) -> u8 {
        match *self {
            Write::Brightness(b) => b.percent(),
            Write::PortSwitch { on, .. } => on.into(),
            Write::ChargingMode(m) => m.wire(),
            Write::CustomPower(c) => c.mode,
            Write::ScreenOff(s) => s.wire(),
            Write::Orientation(o) => o.wire(),
            Write::AutoRotate(on) => on.into(),
        }
    }

    /// The reflecting field's current value.
    pub fn observed(&self, s: &Status) -> Option<u8> {
        match self {
            Write::Brightness(_) => s.brightness,
            Write::PortSwitch { port, .. } => s.controls[port.index()].map(|c| c.on.into()),
            Write::ChargingMode(_) | Write::CustomPower(_) => s.charging_mode,
            Write::ScreenOff(_) => s.screen_off,
            Write::Orientation(_) => s.orientation,
            Write::AutoRotate(_) => s.auto_rotate.map(u8::from),
        }
    }

    pub fn reflected(&self, s: &Status) -> Reflected {
        match self.observed(s) {
            None => Reflected::Unknown,
            Some(v) if v == self.expected() => Reflected::Yes,
            Some(_) => Reflected::No,
        }
    }

    /// Short name of the setting.
    pub fn setting(&self) -> &'static str {
        match self {
            Write::Brightness(_) => "brightness",
            Write::PortSwitch { .. } => "port",
            Write::ChargingMode(_) => "charging-mode",
            Write::ScreenOff(_) => "screen-timeout",
            Write::Orientation(_) => "orientation",
            Write::AutoRotate(_) => "auto-rotate",
            Write::CustomPower(_) => "power-cap",
        }
    }

    /// The value written, as text.
    pub fn value_text(&self) -> String {
        match *self {
            Write::Brightness(b) => format!("{}%", b.percent()),
            Write::PortSwitch { port, on } => format!("{port} {}", if on { "on" } else { "off" }),
            Write::ChargingMode(m) => m.key().into(),
            Write::ScreenOff(s) => s.key().into(),
            Write::Orientation(o) => o.key().into(),
            Write::AutoRotate(on) => (if on { "on" } else { "off" }).into(),
            Write::CustomPower(c) => format!(
                "mode {} {}/{}/{} W",
                c.mode, c.watts[0], c.watts[1], c.watts[2]
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{Frame, FUNCTION_TELEMETRY};
    use crate::tlv::parse_tlvs;

    fn h(s: &str) -> Vec<u8> {
        hex::decode(s.replace(' ', "")).unwrap()
    }

    #[test]
    fn ports() {
        assert_eq!("C2".parse::<Port>().unwrap(), Port::new(1).unwrap());
        assert_eq!("c3".parse::<Port>().unwrap().index(), 2);
        assert_eq!("1".parse::<Port>().unwrap().name(), "C1");
        assert!("C4".parse::<Port>().is_err());
        assert!("C0".parse::<Port>().is_err());
        assert_eq!(Port::new(3), None);
    }

    #[test]
    fn choices() {
        assert_eq!(ScreenOffTime::from_wire(4), Some(ScreenOffTime::Hours12));
        assert_eq!(ScreenOffTime::from_wire(5), None);
        assert_eq!(ScreenOffTime::parse_key("1MIN"), Ok(ScreenOffTime::Min1));
        assert!(ScreenOffTime::parse_key("2min")
            .unwrap_err()
            .contains("30s"));
        assert_eq!(Orientation::from_wire(3), Some(Orientation::Right));
        assert_eq!(ChargingMode::from_wire(1), Some(ChargingMode::Standard));
        assert_eq!(
            ChargingMode::from_wire(2),
            None,
            "custom is not a plain mode"
        );
        for (i, s) in ScreenOffTime::ALL.iter().enumerate() {
            assert_eq!(usize::from(s.wire()), i);
        }
    }

    /// Bodies as public A2687 work describes them (§16): A2 = typed u8 (and
    /// A3 for the port), bare FE trailer.
    #[test]
    fn bodies() {
        let c2 = Port::new(1).unwrap();
        assert_eq!(
            Write::PortSwitch {
                port: c2,
                on: false
            }
            .body(1),
            h("a10121 a2020101 a3020100 fe0401000000")
        );
        assert_eq!(
            Write::PortSwitch { port: c2, on: true }.body(1),
            h("a10121 a2020101 a3020101 fe0401000000")
        );
        assert_eq!(
            Write::ChargingMode(ChargingMode::Standard).body(1),
            h("a10121 a2020101 fe0401000000")
        );
        assert_eq!(
            Write::ScreenOff(ScreenOffTime::Min5).body(1),
            h("a10121 a2020102 fe0401000000")
        );
        assert_eq!(
            Write::Orientation(Orientation::Right).body(1),
            h("a10121 a2020103 fe0401000000")
        );
        assert_eq!(
            Write::AutoRotate(true).body(1),
            h("a10121 a2020101 fe0401000000")
        );
        // Brightness through the generic builder matches §13.
        assert_eq!(
            Write::Brightness(Brightness::new(75).unwrap()).body(1),
            crate::requests::set_brightness(Brightness::new(75).unwrap(), 1)
        );
    }

    #[test]
    fn custom_power_body() {
        let c = CustomPower::new(4, [100, 30, 30]).unwrap();
        let b = Write::CustomPower(c).body(1);
        assert_eq!(
            b,
            h("a10121 a2020104 a306040100641e1e a40a043b00003b00003b0000 fe0401000000")
        );
        let tlvs = parse_tlvs(&b).unwrap();
        assert_eq!(crate::tlv::find(&tlvs, 0xA2), Some(&[1, 4][..]));
        // a port at 0 W gets no protocols
        let c = CustomPower::new(2, [65, 0, 0]).unwrap();
        assert_eq!(c.masks, [protocol::DEFAULT, 0, 0]);
        assert!(CustomPower::new(2, [10, 0, 0]).is_err(), "below 15 W");
        assert!(CustomPower::new(2, [141, 0, 0]).is_err(), "above 140 W");
        assert!(
            CustomPower::new(2, [140, 15, 15]).is_err(),
            "above 160 W total"
        );
        assert!(CustomPower::new(2, [130, 15, 15]).is_ok());
        assert_eq!(protocol::DEFAULT, 0x3B);
    }

    #[test]
    fn opcodes_and_frames() {
        let cases = [
            (
                Write::PortSwitch {
                    port: Port::new(0).unwrap(),
                    on: true,
                },
                [0x42, 0x07],
            ),
            (Write::ChargingMode(ChargingMode::Intelligent), [0x42, 0x06]),
            (Write::ScreenOff(ScreenOffTime::Secs30), [0x42, 0x03]),
            (Write::Orientation(Orientation::Up), [0x42, 0x0B]),
            (Write::AutoRotate(false), [0x42, 0x0D]),
        ];
        for (w, op) in cases {
            let f = Frame::request(FUNCTION_TELEMETRY, w.opcode(), vec![0; 16], true);
            assert_eq!(f.opcode, op, "{w:?}");
        }
    }

    #[test]
    fn reflection() {
        let payload = h(
            "a8 02 01 01  aa 02 01 00  ac 0d 04 01 00 2c010000 2c010000 03 00  \
             af 02 01 00  b2 02 01 01  a9 02 01 50",
        );
        let s = Status::from_tlvs(&parse_tlvs(&payload).unwrap());
        let c1 = Port::new(0).unwrap();
        let c2 = Port::new(1).unwrap();
        assert_eq!(
            Write::ScreenOff(ScreenOffTime::Min1).reflected(&s),
            Reflected::Yes
        );
        assert_eq!(
            Write::ScreenOff(ScreenOffTime::Min5).reflected(&s),
            Reflected::No
        );
        assert_eq!(
            Write::PortSwitch { port: c1, on: true }.reflected(&s),
            Reflected::Yes
        );
        assert_eq!(
            Write::PortSwitch {
                port: c1,
                on: false
            }
            .reflected(&s),
            Reflected::No
        );
        assert_eq!(
            Write::PortSwitch { port: c2, on: true }.reflected(&s),
            Reflected::Unknown
        );
        assert_eq!(
            Write::ChargingMode(ChargingMode::Intelligent).reflected(&s),
            Reflected::Yes
        );
        assert_eq!(
            Write::Orientation(Orientation::Up).reflected(&s),
            Reflected::Yes
        );
        assert_eq!(Write::AutoRotate(true).reflected(&s), Reflected::Yes);
        assert_eq!(
            Write::Brightness(Brightness::new(80).unwrap()).reflected(&s),
            Reflected::Yes
        );
        assert_eq!(
            Write::CustomPower(CustomPower::new(4, [100, 30, 30]).unwrap()).reflected(&s),
            Reflected::No
        );
        assert_eq!(
            Write::PortSwitch {
                port: c2,
                on: false
            }
            .reflecting_tlv(),
            "AD[1]"
        );
        assert_eq!(Write::AutoRotate(true).value_text(), "on");
    }
}
