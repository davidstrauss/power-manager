//! prime-ctl's hard allowlists, one per subcommand. Every frame goes through
//! [`prime_ble::Allowlist::check`] before it reaches Bluetooth.
//!
//! * `status`: the handshake and `02 00` (read all device info).
//! * `brightness`: the same plus `02 04` (set screen brightness).
//! * `bind` (needs `--yes-rebind`): the handshake, `02 00`, `02 0A` (bind
//!   success) and `00 23` (legacy bind).
//!
//! Never on any list: factory reset `02 01`, every other setting write,
//! OTA, Wi-Fi provisioning and screensaver commands.

use prime_ble::allowlist::Entry;
use prime_ble::Allowlist;
use prime_proto::frame::{FUNCTION_SESSION, FUNCTION_TELEMETRY};
use prime_proto::opcodes::{BIND, BIND_SUCCESS, GET_ALL_INFO, SET_BRIGHTNESS};

const READ_STATUS: Entry = Entry {
    opcode: GET_ALL_INFO,
    function: FUNCTION_TELEMETRY,
    why: "read: get all device info",
};
const WRITE_BRIGHTNESS: Entry = Entry {
    opcode: SET_BRIGHTNESS,
    function: FUNCTION_TELEMETRY,
    why: "write: screen brightness (brightness subcommand only)",
};
const WRITE_BIND_SUCCESS: Entry = Entry {
    opcode: BIND_SUCCESS,
    function: FUNCTION_TELEMETRY,
    why: "bind: 02 0A bind success (bind subcommand only, needs --yes-rebind)",
};
const WRITE_BIND_LEGACY: Entry = Entry {
    opcode: BIND,
    function: FUNCTION_SESSION,
    why: "bind: legacy 00 23 (bind subcommand only, needs --yes-rebind)",
};

static STATUS_EXTRA: [Entry; 1] = [READ_STATUS];
static BRIGHTNESS_EXTRA: [Entry; 2] = [READ_STATUS, WRITE_BRIGHTNESS];
static BIND_EXTRA: [Entry; 3] = [READ_STATUS, WRITE_BIND_SUCCESS, WRITE_BIND_LEGACY];

pub const STATUS: Allowlist = Allowlist::new(&STATUS_EXTRA);
pub const BRIGHTNESS: Allowlist = Allowlist::new(&BRIGHTNESS_EXTRA);
pub const BIND_LIST: Allowlist = Allowlist::new(&BIND_EXTRA);

#[cfg(test)]
mod tests {
    use super::*;
    use prime_proto::Frame;

    fn ok(list: &Allowlist, function: u8, op: u16) -> bool {
        list.check(&Frame::request(function, op, vec![1, 2, 3], true))
            .is_ok()
    }

    const HANDSHAKE: [u16; 7] = [0x0001, 0x0003, 0x0029, 0x0005, 0x0021, 0x0022, 0x0027];
    /// Opcodes no list may contain: reset, other settings, OTA, Wi-Fi,
    /// screensaver, port switches, charging mode.
    const NEVER: [u16; 22] = [
        0x0201, 0x0202, 0x0203, 0x0205, 0x0206, 0x0207, 0x0208, 0x0209, 0x020B, 0x020C, 0x020D,
        0x021F, 0x0220, 0x0221, 0x002E, 0x002F, 0x0063, 0x0064, 0x0089, 0x008A, 0x0024, 0xFFFF,
    ];

    #[test]
    fn every_list_allows_the_handshake() {
        for list in [&STATUS, &BRIGHTNESS, &BIND_LIST] {
            for op in HANDSHAKE {
                assert!(ok(list, FUNCTION_SESSION, op), "{op:04X}");
                assert!(!ok(list, FUNCTION_TELEMETRY, op), "{op:04X} with fn 0x0F");
            }
            assert!(ok(list, FUNCTION_TELEMETRY, GET_ALL_INFO));
            assert!(!ok(list, FUNCTION_SESSION, GET_ALL_INFO));
        }
    }

    #[test]
    fn status_is_read_only() {
        assert!(!ok(&STATUS, FUNCTION_TELEMETRY, SET_BRIGHTNESS));
        assert!(!ok(&STATUS, FUNCTION_TELEMETRY, BIND_SUCCESS));
        assert!(!ok(&STATUS, FUNCTION_SESSION, BIND));
        assert_eq!(STATUS.entries().count(), 8);
    }

    #[test]
    fn brightness_adds_only_the_brightness_write() {
        assert!(ok(&BRIGHTNESS, FUNCTION_TELEMETRY, SET_BRIGHTNESS));
        assert!(!ok(&BRIGHTNESS, FUNCTION_SESSION, SET_BRIGHTNESS));
        assert!(!ok(&BRIGHTNESS, FUNCTION_TELEMETRY, BIND_SUCCESS));
        assert!(!ok(&BRIGHTNESS, FUNCTION_SESSION, BIND));
        assert_eq!(BRIGHTNESS.entries().count(), 9);
    }

    #[test]
    fn bind_adds_only_the_bind_requests() {
        assert!(ok(&BIND_LIST, FUNCTION_TELEMETRY, BIND_SUCCESS));
        assert!(ok(&BIND_LIST, FUNCTION_SESSION, BIND));
        assert!(!ok(&BIND_LIST, FUNCTION_TELEMETRY, SET_BRIGHTNESS));
        assert_eq!(BIND_LIST.entries().count(), 10);
    }

    #[test]
    fn nothing_dangerous_anywhere() {
        for list in [&STATUS, &BRIGHTNESS, &BIND_LIST] {
            for op in NEVER {
                for f in [FUNCTION_SESSION, FUNCTION_TELEMETRY, 0x11] {
                    assert!(!ok(list, f, op), "{op:04X} fn {f:#04x}");
                }
            }
        }
    }
}
