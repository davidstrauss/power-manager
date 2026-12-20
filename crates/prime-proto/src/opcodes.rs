//! Opcodes used by the handshake and the read-only status commands.
//! Plain 16-bit values `[group, id]` without flag bits.

pub const CONNECT: u16 = 0x0001;
pub const NEGOTIATE: u16 = 0x0003;
pub const SET_CAPABILITY: u16 = 0x0005;
pub const GET_PUBLIC_KEY: u16 = 0x0021;
/// AES V1: "get AES key"; A2687 secure flow: time-zone/session step.
pub const GET_AES_KEY: u16 = 0x0022;
pub const BIND: u16 = 0x0023;
pub const IDENTITY: u16 = 0x0027;
pub const BASIC_INFO: u16 = 0x0029;
pub const GET_ALL_INFO: u16 = 0x0200;
/// Screen-off time write (§16; status `A8`).
pub const SET_SCREEN_OFF_TIME: u16 = 0x0203;
/// Screen brightness write (A2345, §6.1; A2687 per public
/// work, §13).
pub const SET_BRIGHTNESS: u16 = 0x0204;
/// Charging mode write, also used for custom profiles (§16; status `AA`).
pub const SET_CHARGING_MODE: u16 = 0x0206;
/// Port output on/off (§16; status `AC`–`AE` byte 1).
pub const SET_PORT_SWITCH: u16 = 0x0207;
/// Screen orientation (§16; status `AF`). Switches automatic rotation off.
pub const SET_SCREEN_ORIENTATION: u16 = 0x020B;
/// Automatic screen rotation on/off (§16; status `B2`).
pub const SET_AUTO_ROTATE: u16 = 0x020D;
/// A2687 realtime poll (public work). The official app sends it after
/// binding ("bind success", §14); it presumably records the user ID sent in A3.
pub const REALTIME: u16 = 0x020A;
/// Same opcode as [`REALTIME`], under its official name.
pub const BIND_SUCCESS: u16 = REALTIME;
/// A2687 1 Hz push.
pub const PUSH_STATUS: u16 = 0x0300;

/// Short human name for an opcode (flags stripped first by the caller).
pub fn name(op: u16) -> &'static str {
    match op {
        CONNECT => "connect",
        NEGOTIATE => "capability negotiation",
        SET_CAPABILITY => "set capability",
        GET_PUBLIC_KEY => "ECDH public key exchange",
        GET_AES_KEY => "get AES key / session setup",
        BIND => "bind user",
        IDENTITY => "identity / user auth",
        BASIC_INFO => "get basic info",
        GET_ALL_INFO => "get all device info",
        SET_BRIGHTNESS => "set screen brightness",
        SET_SCREEN_OFF_TIME => "set screen-off time",
        SET_CHARGING_MODE => "set charging mode",
        SET_PORT_SWITCH => "set port on/off",
        SET_SCREEN_ORIENTATION => "set screen orientation",
        SET_AUTO_ROTATE => "set automatic rotation",
        REALTIME => "realtime poll",
        PUSH_STATUS => "status push",
        crate::ota::CHECK_CONDITIONS => "OTA condition check",
        crate::ota::MODULE_START => "OTA module image start",
        crate::ota::MODULE_DATA => "OTA module image data",
        crate::ota::MCU_START => "OTA MCU image start",
        crate::ota::MCU_DATA => "OTA MCU image data",
        crate::screensaver::SELECT => "screensaver picture select",
        crate::screensaver::TRANSFER_START => "screensaver picture transfer start",
        crate::screensaver::TRANSFER_DATA => "screensaver picture data",
        crate::screensaver::SWITCH => "custom screensaver switch",
        0x0306 | 0x0406 => "OTA progress/result push",
        0x0301 => "error-code push",
        0x0302..=0x03FF => "device push",
        0x0201..=0x02FF => "device command",
        _ => "?",
    }
}
