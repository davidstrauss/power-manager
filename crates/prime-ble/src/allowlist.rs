//! A hard allowlist of the frames a program may write.
//!
//! Every list contains the seven handshake requests ([`HANDSHAKE`]); a
//! program adds the post-handshake requests it needs and nothing else.

use prime_proto::frame::{Frame, FLAG_ENCRYPTED, FUNCTION_SESSION};
use std::fmt;

/// One permitted request: opcode, the function byte it must carry, and why
/// it is allowed (printed by the tools).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub opcode: u16,
    pub function: u8,
    pub why: &'static str,
}

const fn hs(opcode: u16, why: &'static str) -> Entry {
    Entry {
        opcode,
        function: FUNCTION_SESSION,
        why,
    }
}

/// The handshake requests (function 0x01) every session needs.
pub const HANDSHAKE: [Entry; 7] = [
    hs(prime_proto::opcodes::CONNECT, "handshake: connect"),
    hs(
        prime_proto::opcodes::NEGOTIATE,
        "handshake: capability negotiation",
    ),
    hs(
        prime_proto::opcodes::BASIC_INFO,
        "handshake: read basic info",
    ),
    hs(
        prime_proto::opcodes::SET_CAPABILITY,
        "handshake: session capability",
    ),
    hs(
        prime_proto::opcodes::GET_PUBLIC_KEY,
        "handshake: ECDH key exchange",
    ),
    hs(
        prime_proto::opcodes::GET_AES_KEY,
        "handshake: time-zone step",
    ),
    hs(prime_proto::opcodes::IDENTITY, "handshake: account check"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused(pub String);

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SAFETY: refusing to send: {}", self.0)
    }
}

impl std::error::Error for Refused {}

/// The handshake plus a program's own requests.
#[derive(Clone, Copy, Debug)]
pub struct Allowlist {
    extra: &'static [Entry],
}

impl Allowlist {
    pub const fn new(extra: &'static [Entry]) -> Self {
        Allowlist { extra }
    }

    /// Every permitted request, handshake first.
    pub fn entries(&self) -> impl Iterator<Item = &'static Entry> {
        HANDSHAKE.iter().chain(self.extra.iter())
    }

    /// Accept only a frame whose opcode and function byte match an entry and
    /// whose group byte carries no flag except "encrypted".
    pub fn check(&self, frame: &Frame) -> Result<(), Refused> {
        let base = frame.base_opcode();
        if frame.opcode[0] & !FLAG_ENCRYPTED != (base >> 8) as u8 {
            return Err(Refused(format!(
                "opcode {:02X} {:02X} carries fragment/response flags",
                frame.opcode[0], frame.opcode[1]
            )));
        }
        let mut matching = self.entries().filter(|e| e.opcode == base).peekable();
        if matching.peek().is_none() {
            return Err(Refused(format!(
                "opcode {base:04X} is not on the allowlist"
            )));
        }
        if matching.any(|e| e.function == frame.function_type) {
            Ok(())
        } else {
            Err(Refused(format!(
                "opcode {base:04X} with function {:#04x} is not on the allowlist",
                frame.function_type
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prime_proto::frame::FUNCTION_TELEMETRY;

    #[test]
    fn handshake_only() {
        let list = Allowlist::new(&[]);
        assert_eq!(list.entries().count(), 7);
        for e in HANDSHAKE {
            assert!(list
                .check(&Frame::request(1, e.opcode, vec![], true))
                .is_ok());
            assert!(list
                .check(&Frame::request(1, e.opcode, vec![], false))
                .is_ok());
            assert!(list
                .check(&Frame::request(FUNCTION_TELEMETRY, e.opcode, vec![], true))
                .is_err());
        }
        assert!(list
            .check(&Frame::request(FUNCTION_TELEMETRY, 0x0200, vec![], true))
            .is_err());
        // bind is not part of the handshake
        assert!(list
            .check(&Frame::request(1, 0x0023, vec![], true))
            .is_err());
        let mut f = Frame::request(1, 0x0001, vec![], true);
        f.opcode[0] |= 0x80;
        assert!(list.check(&f).is_err());
        let mut f = Frame::request(1, 0x0001, vec![], true);
        f.opcode[0] |= 0x08;
        assert!(list.check(&f).is_err());
    }

    /// The handshake alone never lets a firmware-update request through,
    /// whatever its function byte.
    #[test]
    fn handshake_refuses_ota() {
        let list = Allowlist::new(&[]);
        for op in prime_proto::ota::REQUESTS {
            for f in [FUNCTION_SESSION, FUNCTION_TELEMETRY, 0x11] {
                for enc in [true, false] {
                    assert!(
                        list.check(&Frame::request(f, op, vec![], enc)).is_err(),
                        "{op:04X} fn {f:#04x}"
                    );
                }
            }
        }
    }

    /// Nor any screensaver request.
    #[test]
    fn handshake_refuses_screensaver() {
        let list = Allowlist::new(&[]);
        for op in prime_proto::screensaver::REQUESTS {
            for f in [FUNCTION_SESSION, FUNCTION_TELEMETRY, 0x11] {
                for enc in [true, false] {
                    assert!(
                        list.check(&Frame::request(f, op, vec![], enc)).is_err(),
                        "{op:04X} fn {f:#04x}"
                    );
                }
            }
        }
    }

    #[test]
    fn extra_entries() {
        static EXTRA: [Entry; 1] = [Entry {
            opcode: 0x0200,
            function: FUNCTION_TELEMETRY,
            why: "read",
        }];
        let list = Allowlist::new(&EXTRA);
        assert!(list
            .check(&Frame::request(FUNCTION_TELEMETRY, 0x0200, vec![], true))
            .is_ok());
        assert!(list
            .check(&Frame::request(1, 0x0200, vec![], true))
            .is_err());
        assert!(list
            .check(&Frame::request(FUNCTION_TELEMETRY, 0x0204, vec![], true))
            .is_err());
    }
}
