//! prime-ctl's hard allowlists, one per subcommand. Every frame goes through
//! [`prime_ble::Allowlist::check`] before it reaches Bluetooth.
//!
//! * `status`: the handshake and `02 00` (read all device info).
//! * `brightness`: the same plus `02 04` (set screen brightness).
//! * `port`: the same plus `02 07` (port on/off).
//! * `charging-mode` and `power-cap`: the same plus `02 06` (charging mode).
//! * `screen-timeout`: the same plus `02 03` (screen-off time).
//! * `orientation`: the same plus `02 0B` (screen orientation).
//! * `auto-rotate`: the same plus `02 0D` (automatic rotation).
//! * `selftest`: `02 00` and the five setting writes above (not brightness).
//! * `bind` (needs `--yes-rebind`): the handshake, `02 00`, `02 0A` (bind
//!   success) and `00 23` (legacy bind).
//!
//! * `ota` without `--flash` (the default dry run): the handshake and
//!   `02 00`, nothing else ([`OTA_DRY_RUN`]).
//! * `ota --flash`, after the serial number is typed at the prompt: the
//!   handshake, `02 00`, and the five firmware-update requests of §7.4
//!   ([`OTA_FLASH`]). No other subcommand can reach this list.
//!
//! * `screensaver upload --dry-run` with a MAC: the handshake and `02 00`
//!   ([`SCREENSAVER_DRY_RUN`]).
//! * `screensaver upload`: the handshake, `02 00`, and the picture requests
//!   `02 1F`, `02 20`, `02 21` ([`SCREENSAVER_UPLOAD`]).
//! * `screensaver show`: the handshake, `02 00`, and `02 1F`
//!   ([`SCREENSAVER_SHOW`]).
//! * `screensaver on|off` (needs `--yes`): the handshake, `02 00` and
//!   `02 22` ([`SCREENSAVER_SWITCH`]).
//!
//! Never on any list: factory reset `02 01`, language `02 02`, port priority
//! `02 05`, port timers `02 08`/`02 09`, protocol management `02 1D` and
//! Wi-Fi provisioning. The OTA requests are on [`OTA_FLASH`] only, the
//! screensaver requests on the screensaver lists only.
//!
//! On top of the lists, [`crate::connect`] runs the model check
//! ([`crate::model_check`]) after the handshake: every [`Kind`] that is not
//! read-only needs a `Supported` model (the A2687).

use prime_ble::allowlist::Entry;
use prime_ble::Allowlist;
use prime_proto::frame::{FUNCTION_SESSION, FUNCTION_TELEMETRY};
use prime_proto::opcodes::{
    BIND, BIND_SUCCESS, GET_ALL_INFO, SET_AUTO_ROTATE, SET_BRIGHTNESS, SET_CHARGING_MODE,
    SET_PORT_SWITCH, SET_SCREEN_OFF_TIME, SET_SCREEN_ORIENTATION,
};
use prime_proto::ota;
use prime_proto::screensaver;
use prime_proto::settings::Write;

const fn write(opcode: u16, why: &'static str) -> Entry {
    Entry {
        opcode,
        function: FUNCTION_TELEMETRY,
        why,
    }
}

const READ_STATUS: Entry = write(GET_ALL_INFO, "read: get all device info");
const WRITE_BRIGHTNESS: Entry = write(
    SET_BRIGHTNESS,
    "write: screen brightness (brightness subcommand only)",
);
const WRITE_SCREEN_OFF: Entry = write(SET_SCREEN_OFF_TIME, "write: screen-off time");
const WRITE_CHARGING_MODE: Entry = write(SET_CHARGING_MODE, "write: charging mode");
const WRITE_PORT_SWITCH: Entry = write(SET_PORT_SWITCH, "write: port on/off");
const WRITE_ORIENTATION: Entry = write(SET_SCREEN_ORIENTATION, "write: screen orientation");
const WRITE_AUTO_ROTATE: Entry = write(SET_AUTO_ROTATE, "write: automatic rotation");
const WRITE_BIND_SUCCESS: Entry = write(
    BIND_SUCCESS,
    "bind: 02 0A bind success (bind subcommand only, needs --yes-rebind)",
);
const WRITE_BIND_LEGACY: Entry = Entry {
    opcode: BIND,
    function: FUNCTION_SESSION,
    why: "bind: legacy 00 23 (bind subcommand only, needs --yes-rebind)",
};

static STATUS_EXTRA: [Entry; 1] = [READ_STATUS];
static BRIGHTNESS_EXTRA: [Entry; 2] = [READ_STATUS, WRITE_BRIGHTNESS];
static PORT_EXTRA: [Entry; 2] = [READ_STATUS, WRITE_PORT_SWITCH];
static CHARGING_MODE_EXTRA: [Entry; 2] = [READ_STATUS, WRITE_CHARGING_MODE];
static SCREEN_TIMEOUT_EXTRA: [Entry; 2] = [READ_STATUS, WRITE_SCREEN_OFF];
static ORIENTATION_EXTRA: [Entry; 2] = [READ_STATUS, WRITE_ORIENTATION];
static AUTO_ROTATE_EXTRA: [Entry; 2] = [READ_STATUS, WRITE_AUTO_ROTATE];
static SELFTEST_EXTRA: [Entry; 6] = [
    READ_STATUS,
    WRITE_SCREEN_OFF,
    WRITE_ORIENTATION,
    WRITE_AUTO_ROTATE,
    WRITE_PORT_SWITCH,
    WRITE_CHARGING_MODE,
];
static BIND_EXTRA: [Entry; 3] = [READ_STATUS, WRITE_BIND_SUCCESS, WRITE_BIND_LEGACY];
static OTA_DRY_RUN_EXTRA: [Entry; 1] = [READ_STATUS];
static OTA_FLASH_EXTRA: [Entry; 6] = [
    READ_STATUS,
    write(ota::CHECK_CONDITIONS, "ota --flash: 00 89 condition check"),
    write(ota::MODULE_START, "ota --flash: 00 2E module image start"),
    write(ota::MODULE_DATA, "ota --flash: 00 2F module image data"),
    write(ota::MCU_START, "ota --flash: 00 63 MCU image start"),
    write(ota::MCU_DATA, "ota --flash: 00 64 MCU image data"),
];

const WRITE_SELECT: Entry = write(
    screensaver::SELECT,
    "screensaver: 02 1F picture select (screensaver upload/show only)",
);
static SCREENSAVER_DRY_RUN_EXTRA: [Entry; 1] = [READ_STATUS];
static SCREENSAVER_UPLOAD_EXTRA: [Entry; 4] = [
    READ_STATUS,
    WRITE_SELECT,
    write(
        screensaver::TRANSFER_START,
        "screensaver upload: 02 20 picture transfer start",
    ),
    write(
        screensaver::TRANSFER_DATA,
        "screensaver upload: 02 21 picture data",
    ),
];
static SCREENSAVER_SHOW_EXTRA: [Entry; 2] = [READ_STATUS, WRITE_SELECT];
static SCREENSAVER_SWITCH_EXTRA: [Entry; 2] = [
    READ_STATUS,
    write(
        screensaver::SWITCH,
        "screensaver on/off: 02 22 (a guess; needs --yes)",
    ),
];

pub const STATUS: Allowlist = Allowlist::new(&STATUS_EXTRA);
pub const BRIGHTNESS: Allowlist = Allowlist::new(&BRIGHTNESS_EXTRA);
pub const PORT: Allowlist = Allowlist::new(&PORT_EXTRA);
pub const CHARGING_MODE: Allowlist = Allowlist::new(&CHARGING_MODE_EXTRA);
pub const SCREEN_TIMEOUT: Allowlist = Allowlist::new(&SCREEN_TIMEOUT_EXTRA);
pub const ORIENTATION: Allowlist = Allowlist::new(&ORIENTATION_EXTRA);
pub const AUTO_ROTATE: Allowlist = Allowlist::new(&AUTO_ROTATE_EXTRA);
pub const SELFTEST: Allowlist = Allowlist::new(&SELFTEST_EXTRA);
pub const BIND_LIST: Allowlist = Allowlist::new(&BIND_EXTRA);
/// `ota` dry run: read-only, like `status`.
pub const OTA_DRY_RUN: Allowlist = Allowlist::new(&OTA_DRY_RUN_EXTRA);
/// `ota --flash` only, and only after the typed confirmation.
pub const OTA_FLASH: Allowlist = Allowlist::new(&OTA_FLASH_EXTRA);
/// `screensaver upload --dry-run` with a charger address: read-only.
pub const SCREENSAVER_DRY_RUN: Allowlist = Allowlist::new(&SCREENSAVER_DRY_RUN_EXTRA);
/// `screensaver upload`: select, transfer start, data.
pub const SCREENSAVER_UPLOAD: Allowlist = Allowlist::new(&SCREENSAVER_UPLOAD_EXTRA);
/// `screensaver show`: select only.
pub const SCREENSAVER_SHOW: Allowlist = Allowlist::new(&SCREENSAVER_SHOW_EXTRA);
/// `screensaver on|off`: the guessed switch only.
pub const SCREENSAVER_SWITCH: Allowlist = Allowlist::new(&SCREENSAVER_SWITCH_EXTRA);

/// What a connection is for: one per subcommand (and per mode of one), each
/// with its own list. [`crate::connect`] takes a `Kind`, so the list and the
/// model check ([`crate::model_check`]) always agree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Status,
    Brightness,
    Port,
    ChargingMode,
    ScreenTimeout,
    Orientation,
    AutoRotate,
    PowerCap,
    Selftest,
    Bind,
    OtaDryRun,
    OtaFlash,
    ScreensaverDryRun,
    ScreensaverUpload,
    ScreensaverShow,
    ScreensaverSwitch,
}

impl Kind {
    #[cfg(test)]
    pub const ALL: [Kind; 16] = [
        Kind::Status,
        Kind::Brightness,
        Kind::Port,
        Kind::ChargingMode,
        Kind::ScreenTimeout,
        Kind::Orientation,
        Kind::AutoRotate,
        Kind::PowerCap,
        Kind::Selftest,
        Kind::Bind,
        Kind::OtaDryRun,
        Kind::OtaFlash,
        Kind::ScreensaverDryRun,
        Kind::ScreensaverUpload,
        Kind::ScreensaverShow,
        Kind::ScreensaverSwitch,
    ];

    /// The kind of a single-setting subcommand.
    pub fn for_write(w: &Write) -> Kind {
        match w {
            Write::Brightness(_) => Kind::Brightness,
            Write::PortSwitch { .. } => Kind::Port,
            Write::ChargingMode(_) => Kind::ChargingMode,
            Write::CustomPower(_) => Kind::PowerCap,
            Write::ScreenOff(_) => Kind::ScreenTimeout,
            Write::Orientation(_) => Kind::Orientation,
            Write::AutoRotate(_) => Kind::AutoRotate,
        }
    }

    /// The subcommand as the user typed it.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Status => "status",
            Kind::Brightness => "brightness",
            Kind::Port => "port",
            Kind::ChargingMode => "charging-mode",
            Kind::ScreenTimeout => "screen-timeout",
            Kind::Orientation => "orientation",
            Kind::AutoRotate => "auto-rotate",
            Kind::PowerCap => "power-cap",
            Kind::Selftest => "selftest",
            Kind::Bind => "bind",
            Kind::OtaDryRun => "ota (dry run)",
            Kind::OtaFlash => "ota --flash",
            Kind::ScreensaverDryRun => "screensaver upload --dry-run",
            Kind::ScreensaverUpload => "screensaver upload",
            Kind::ScreensaverShow => "screensaver show",
            Kind::ScreensaverSwitch => "screensaver on/off",
        }
    }

    /// Whether the connection sends nothing but the handshake and status
    /// reads.
    pub fn is_read_only(self) -> bool {
        matches!(
            self,
            Kind::Status | Kind::OtaDryRun | Kind::ScreensaverDryRun
        )
    }

    pub fn allowlist(self) -> Allowlist {
        match self {
            Kind::Status => STATUS,
            Kind::Brightness => BRIGHTNESS,
            Kind::Port => PORT,
            Kind::ChargingMode | Kind::PowerCap => CHARGING_MODE,
            Kind::ScreenTimeout => SCREEN_TIMEOUT,
            Kind::Orientation => ORIENTATION,
            Kind::AutoRotate => AUTO_ROTATE,
            Kind::Selftest => SELFTEST,
            Kind::Bind => BIND_LIST,
            Kind::OtaDryRun => OTA_DRY_RUN,
            Kind::OtaFlash => OTA_FLASH,
            Kind::ScreensaverDryRun => SCREENSAVER_DRY_RUN,
            Kind::ScreensaverUpload => SCREENSAVER_UPLOAD,
            Kind::ScreensaverShow => SCREENSAVER_SHOW,
            Kind::ScreensaverSwitch => SCREENSAVER_SWITCH,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prime_proto::requests::Brightness;
    use prime_proto::settings::{ChargingMode, CustomPower, Orientation, Port, ScreenOffTime};
    use prime_proto::Frame;

    fn ok(list: &Allowlist, function: u8, op: u16) -> bool {
        list.check(&Frame::request(function, op, vec![1, 2, 3], true))
            .is_ok()
    }

    const ALL: [&Allowlist; 9] = [
        &STATUS,
        &BRIGHTNESS,
        &PORT,
        &CHARGING_MODE,
        &SCREEN_TIMEOUT,
        &ORIENTATION,
        &AUTO_ROTATE,
        &SELFTEST,
        &BIND_LIST,
    ];
    const HANDSHAKE: [u16; 7] = [0x0001, 0x0003, 0x0029, 0x0005, 0x0021, 0x0022, 0x0027];
    /// The setting writes this tool knows.
    const WRITES: [u16; 6] = [
        SET_BRIGHTNESS,
        SET_SCREEN_OFF_TIME,
        SET_CHARGING_MODE,
        SET_PORT_SWITCH,
        SET_SCREEN_ORIENTATION,
        SET_AUTO_ROTATE,
    ];
    /// Opcodes no list may contain: reset, language, port priority, timers,
    /// protocol management, OTA, Wi-Fi, screensaver.
    const NEVER: [u16; 24] = [
        0x0201, 0x0202, 0x0205, 0x0208, 0x0209, 0x020C, 0x020E, 0x020F, 0x0210, 0x021D, 0x021F,
        0x0220, 0x0221, 0x0222, 0x002E, 0x002F, 0x0063, 0x0064, 0x0089, 0x008A, 0x0024, 0x0300,
        0x0303, 0xFFFF,
    ];
    const SCREENSAVER_LISTS: [&Allowlist; 4] = [
        &SCREENSAVER_DRY_RUN,
        &SCREENSAVER_UPLOAD,
        &SCREENSAVER_SHOW,
        &SCREENSAVER_SWITCH,
    ];
    const FUNCTIONS: [u8; 3] = [FUNCTION_SESSION, FUNCTION_TELEMETRY, 0x11];

    /// The screensaver requests a list permits (function 0x0F).
    fn screensaver_in(list: &Allowlist) -> Vec<u16> {
        screensaver::REQUESTS
            .into_iter()
            .filter(|op| ok(list, FUNCTION_TELEMETRY, *op))
            .collect()
    }

    /// No list but the screensaver ones lets a screensaver request through,
    /// with any function byte: not the settings lists, not bind, not OTA.
    #[test]
    fn only_screensaver_lists_allow_screensaver() {
        for list in ALL.into_iter().chain([&OTA_DRY_RUN, &OTA_FLASH]) {
            for op in screensaver::REQUESTS {
                for f in FUNCTIONS {
                    assert!(!ok(list, f, op), "{op:04X} fn {f:#04x}");
                }
            }
        }
    }

    #[test]
    fn each_screensaver_list_has_exactly_its_requests() {
        use screensaver::{SELECT, SWITCH, TRANSFER_DATA, TRANSFER_START};
        assert!(screensaver_in(&SCREENSAVER_DRY_RUN).is_empty());
        assert_eq!(
            screensaver_in(&SCREENSAVER_UPLOAD),
            vec![SELECT, TRANSFER_START, TRANSFER_DATA]
        );
        assert_eq!(screensaver_in(&SCREENSAVER_SHOW), vec![SELECT]);
        assert_eq!(screensaver_in(&SCREENSAVER_SWITCH), vec![SWITCH]);
        for (list, n) in [
            (&SCREENSAVER_DRY_RUN, 8),
            (&SCREENSAVER_UPLOAD, 11),
            (&SCREENSAVER_SHOW, 9),
            (&SCREENSAVER_SWITCH, 9),
        ] {
            assert_eq!(list.entries().count(), n);
        }
    }

    /// The screensaver lists add nothing else: the handshake and the status
    /// read, no setting write, no bind, no OTA, nothing from the never-list
    /// besides their own requests, and only with function 0x0F.
    #[test]
    fn screensaver_lists_add_nothing_else() {
        for list in SCREENSAVER_LISTS {
            for op in HANDSHAKE {
                assert!(ok(list, FUNCTION_SESSION, op), "{op:04X}");
            }
            assert!(ok(list, FUNCTION_TELEMETRY, GET_ALL_INFO));
            assert!(writes_in(list).is_empty());
            assert!(!ok(list, FUNCTION_TELEMETRY, BIND_SUCCESS));
            assert!(!ok(list, FUNCTION_SESSION, BIND));
            for op in ota::REQUESTS {
                for f in FUNCTIONS {
                    assert!(!ok(list, f, op), "{op:04X} fn {f:#04x}");
                }
            }
            let own = screensaver_in(list);
            for op in NEVER.into_iter().filter(|op| !own.contains(op)) {
                for f in FUNCTIONS {
                    assert!(!ok(list, f, op), "{op:04X} fn {f:#04x}");
                }
            }
            for op in own {
                assert!(!ok(list, FUNCTION_SESSION, op), "{op:04X} with fn 0x01");
                assert!(!ok(list, 0x11, op), "{op:04X} with fn 0x11");
            }
        }
    }

    /// The writes a list permits, with the telemetry function byte.
    fn writes_in(list: &Allowlist) -> Vec<u16> {
        WRITES
            .into_iter()
            .filter(|op| ok(list, FUNCTION_TELEMETRY, *op))
            .collect()
    }

    #[test]
    fn every_list_allows_the_handshake_and_status() {
        for list in ALL {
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
        assert!(writes_in(&STATUS).is_empty());
        assert!(!ok(&STATUS, FUNCTION_TELEMETRY, BIND_SUCCESS));
        assert!(!ok(&STATUS, FUNCTION_SESSION, BIND));
        assert_eq!(STATUS.entries().count(), 8);
    }

    #[test]
    fn single_setting_lists_add_exactly_one_write() {
        for (list, op) in [
            (&BRIGHTNESS, SET_BRIGHTNESS),
            (&PORT, SET_PORT_SWITCH),
            (&CHARGING_MODE, SET_CHARGING_MODE),
            (&SCREEN_TIMEOUT, SET_SCREEN_OFF_TIME),
            (&ORIENTATION, SET_SCREEN_ORIENTATION),
            (&AUTO_ROTATE, SET_AUTO_ROTATE),
        ] {
            assert_eq!(writes_in(list), vec![op], "{op:04X}");
            assert!(!ok(list, FUNCTION_SESSION, op), "{op:04X} with fn 0x01");
            assert!(!ok(list, FUNCTION_TELEMETRY, BIND_SUCCESS));
            assert_eq!(list.entries().count(), 9);
        }
    }

    #[test]
    fn selftest_has_the_new_writes_only() {
        assert_eq!(
            writes_in(&SELFTEST),
            vec![
                SET_SCREEN_OFF_TIME,
                SET_CHARGING_MODE,
                SET_PORT_SWITCH,
                SET_SCREEN_ORIENTATION,
                SET_AUTO_ROTATE
            ]
        );
        assert!(!ok(&SELFTEST, FUNCTION_TELEMETRY, BIND_SUCCESS));
        assert!(!ok(&SELFTEST, FUNCTION_SESSION, BIND));
        assert_eq!(SELFTEST.entries().count(), 13);
    }

    #[test]
    fn bind_adds_only_the_bind_requests() {
        assert!(ok(&BIND_LIST, FUNCTION_TELEMETRY, BIND_SUCCESS));
        assert!(ok(&BIND_LIST, FUNCTION_SESSION, BIND));
        assert!(writes_in(&BIND_LIST).is_empty());
        assert_eq!(BIND_LIST.entries().count(), 10);
    }

    #[test]
    fn nothing_dangerous_anywhere() {
        for list in ALL {
            for op in NEVER {
                for f in [FUNCTION_SESSION, FUNCTION_TELEMETRY, 0x11] {
                    assert!(!ok(list, f, op), "{op:04X} fn {f:#04x}");
                }
            }
        }
    }

    /// No list but `OTA_FLASH` lets a firmware-update request through, with
    /// any function byte. The dry run's list is among those that refuse.
    #[test]
    fn only_ota_flash_allows_ota() {
        for list in ALL.into_iter().chain([&OTA_DRY_RUN]) {
            for op in ota::REQUESTS {
                for f in [FUNCTION_SESSION, FUNCTION_TELEMETRY, 0x11] {
                    assert!(!ok(list, f, op), "{op:04X} fn {f:#04x}");
                }
            }
        }
        for op in ota::REQUESTS {
            assert!(ok(&OTA_FLASH, FUNCTION_TELEMETRY, op), "{op:04X}");
            assert!(
                !ok(&OTA_FLASH, FUNCTION_SESSION, op),
                "{op:04X} with fn 0x01"
            );
            assert!(!ok(&OTA_FLASH, 0x11, op), "{op:04X} with fn 0x11");
        }
    }

    #[test]
    fn ota_dry_run_is_read_only() {
        let list = &OTA_DRY_RUN;
        assert!(writes_in(list).is_empty());
        assert!(ok(list, FUNCTION_TELEMETRY, GET_ALL_INFO));
        for op in HANDSHAKE {
            assert!(ok(list, FUNCTION_SESSION, op));
        }
        assert!(!ok(list, FUNCTION_TELEMETRY, BIND_SUCCESS));
        assert!(!ok(list, FUNCTION_SESSION, BIND));
        assert_eq!(list.entries().count(), 8);
    }

    /// The flash list adds the OTA requests and nothing else: no setting
    /// write, no bind, nothing from the never-list besides OTA.
    #[test]
    fn ota_flash_adds_only_ota() {
        let list = &OTA_FLASH;
        assert!(writes_in(list).is_empty());
        assert!(!ok(list, FUNCTION_TELEMETRY, BIND_SUCCESS));
        assert!(!ok(list, FUNCTION_SESSION, BIND));
        assert!(ok(list, FUNCTION_TELEMETRY, GET_ALL_INFO));
        for op in NEVER.into_iter().filter(|op| !ota::REQUESTS.contains(op)) {
            for f in [FUNCTION_SESSION, FUNCTION_TELEMETRY, 0x11] {
                assert!(!ok(list, f, op), "{op:04X} fn {f:#04x}");
            }
        }
        // A1340 OTA (00 8A/8C) is not ours either.
        assert!(!ok(list, FUNCTION_TELEMETRY, 0x008A));
        assert!(!ok(list, FUNCTION_TELEMETRY, 0x008C));
        assert_eq!(list.entries().count(), 7 + 1 + ota::REQUESTS.len());
    }

    /// A kind is read-only exactly when its list holds the handshake and the
    /// status read and nothing else, so the model check cannot wave through
    /// a list that writes.
    #[test]
    fn read_only_kinds_have_read_only_lists() {
        for k in Kind::ALL {
            let list = k.allowlist();
            let only_reads = list.entries().count() == HANDSHAKE.len() + 1
                && ok(&list, FUNCTION_TELEMETRY, GET_ALL_INFO);
            assert_eq!(k.is_read_only(), only_reads, "{k:?}");
        }
    }

    #[test]
    fn each_write_passes_its_own_list() {
        let c1 = Port::new(0).unwrap();
        for w in [
            Write::Brightness(Brightness::new(50).unwrap()),
            Write::PortSwitch { port: c1, on: true },
            Write::ChargingMode(ChargingMode::Standard),
            Write::ScreenOff(ScreenOffTime::Min1),
            Write::Orientation(Orientation::Down),
            Write::AutoRotate(false),
            Write::CustomPower(CustomPower::new(2, [65, 0, 0]).unwrap()),
        ] {
            let list = Kind::for_write(&w).allowlist();
            assert!(ok(&list, FUNCTION_TELEMETRY, w.opcode()), "{w:?}");
            assert!(!Kind::for_write(&w).is_read_only());
            let in_selftest = !matches!(w, Write::Brightness(_));
            assert_eq!(ok(&SELFTEST, FUNCTION_TELEMETRY, w.opcode()), in_selftest);
        }
    }
}
