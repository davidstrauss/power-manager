//! The hard allowlist. Every byte the probe writes to the charger goes through
//! [`check_frame`]; anything that is not one of the handshake or read-only
//! status opcodes below is refused before it reaches Bluetooth.
//!
//! Deliberately absent: every `02 xx` setting write (screen, ports, charging
//! mode, ...), `02 01` factory reset, all OTA opcodes (`00 2E/2F/63/64/89/8A/8C`),
//! Wi-Fi provisioning, `02 1F/20/21/22` screensaver writes.

use prime_proto::frame::{Frame, FLAG_ENCRYPTED, FUNCTION_SESSION, FUNCTION_TELEMETRY};
use prime_proto::opcodes::*;

/// `(opcode, why it is safe)`.
pub const ALLOWED_OPCODES: &[(u16, &str)] = &[
    (CONNECT, "handshake: connect"),
    (NEGOTIATE, "handshake: capability negotiation"),
    (BASIC_INFO, "handshake: read basic info"),
    (
        SET_CAPABILITY,
        "handshake: session capability (part of every app connect)",
    ),
    (GET_PUBLIC_KEY, "handshake: ECDH public key exchange"),
    (GET_AES_KEY, "handshake: session key / time zone step"),
    (IDENTITY, "handshake: identity / user auth"),
    (BIND, "handshake: bind user (only with --try-bind)"),
    (
        GET_ALL_INFO,
        "read: get all device info (only with --try-status)",
    ),
];

#[derive(Debug)]
pub struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SAFETY: refusing to send: {}", self.0)
    }
}

impl std::error::Error for Refused {}

pub fn is_allowed(op: u16) -> bool {
    ALLOWED_OPCODES.iter().any(|(o, _)| *o == op)
}

/// Accept only frames whose opcode is allowlisted, whose group byte carries no
/// flag except "encrypted", and whose function type is the session (1) or
/// telemetry (15) one.
pub fn check_frame(frame: &Frame) -> Result<(), Refused> {
    let raw_hi = frame.opcode[0];
    let base = frame.base_opcode();
    if raw_hi & !FLAG_ENCRYPTED != (base >> 8) as u8 {
        return Err(Refused(format!(
            "opcode {:02X} {:02X} carries fragment/response flags",
            frame.opcode[0], frame.opcode[1]
        )));
    }
    if !is_allowed(base) {
        return Err(Refused(format!(
            "opcode {base:04X} is not on the read-only allowlist"
        )));
    }
    if frame.function_type != FUNCTION_SESSION && frame.function_type != FUNCTION_TELEMETRY {
        return Err(Refused(format!(
            "function type {:#04x} not allowed",
            frame.function_type
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_handshake_and_reads() {
        for (op, _) in ALLOWED_OPCODES {
            assert!(check_frame(&Frame::request(1, *op, vec![], false)).is_ok());
            assert!(check_frame(&Frame::request(15, *op, vec![], true)).is_ok());
        }
    }

    #[test]
    fn refuses_writes_reset_ota() {
        for op in [
            0x020Au16, 0x0201, 0x0203, 0x0204, 0x0206, 0x0207, 0x020B, 0x021F, 0x0220, 0x0221,
            0x002E, 0x002F, 0x0063, 0x0064, 0x0089, 0x008A, 0x008C, 0x0520, 0x0024, 0x0000, 0xFFFF,
        ] {
            assert!(
                check_frame(&Frame::request(1, op, vec![], false)).is_err(),
                "{op:04X}"
            );
            assert!(
                check_frame(&Frame::request(15, op, vec![], true)).is_err(),
                "{op:04X}"
            );
        }
    }

    /// Every request of the firmware-update module is refused, with every
    /// function byte, encrypted or not.
    #[test]
    fn refuses_every_ota_request() {
        for op in prime_proto::ota::REQUESTS {
            assert!(!is_allowed(op), "{op:04X}");
            for f in [FUNCTION_SESSION, FUNCTION_TELEMETRY, 0x11] {
                for enc in [true, false] {
                    assert!(
                        check_frame(&Frame::request(f, op, vec![], enc)).is_err(),
                        "{op:04X} fn {f:#04x}"
                    );
                }
            }
        }
    }

    /// Every screensaver request (select, transfer, switch) is refused too.
    #[test]
    fn refuses_every_screensaver_request() {
        for op in prime_proto::screensaver::REQUESTS {
            assert!(!is_allowed(op), "{op:04X}");
            for f in [FUNCTION_SESSION, FUNCTION_TELEMETRY, 0x11] {
                for enc in [true, false] {
                    assert!(
                        check_frame(&Frame::request(f, op, vec![], enc)).is_err(),
                        "{op:04X} fn {f:#04x}"
                    );
                }
            }
        }
    }

    #[test]
    fn refuses_flags_and_function_types() {
        let mut f = Frame::request(1, CONNECT, vec![], false);
        f.opcode[0] |= 0x80;
        assert!(check_frame(&f).is_err());
        let mut f = Frame::request(1, CONNECT, vec![], false);
        f.opcode[0] |= 0x08;
        assert!(check_frame(&f).is_err());
        assert!(check_frame(&Frame::request(17, CONNECT, vec![], false)).is_err());
    }
}
