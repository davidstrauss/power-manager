//! The background thread: a tokio runtime doing all Bluetooth, HTTP and
//! keyring work. The UI sends [`Cmd`]s and receives [`Event`]s; nothing here
//! touches GTK.

use crate::airplane::{self, Matcher, UserLists, Watch, WifiAction, WifiScan};
use crate::contact_card::ContactCard;
use crate::load_test::{self, Load, PortScore, Run, RunView, Step};
use crate::model::{
    support_of, AccountDevice, EndReason, IdentityKind, NearbyCharger, ThisComputer,
};
use crate::store::{self, AccountSession, AccountSummary, AppState, CachedPort, TravelCharger};
use crate::switch_test::{self, Offer, SwitchView, RESTORE_ATTEMPTS};
use crate::this_computer::{self, Action, Detector, Placement, PowerState};
use crate::travel::{self, Controller, TravelConfig, TravelLimits, TravelView};
use crate::update::{self, FirmwareEvent, Op, OpEvent, Readiness};
use anker_cloud::{AnkerClient, ClientInfo, OtaCheckParams, OtaUpdate, Region};
use prime_ble::allowlist::Entry;
use prime_ble::{Allowlist, ConnectOptions, Session};
use prime_proto::a2687::{Status, PORT_COUNT};
use prime_proto::frame::FUNCTION_TELEMETRY;
use prime_proto::models::{Model, SupportLevel};
use prime_proto::opcodes::{
    BIND_SUCCESS, GET_ALL_INFO, SET_AUTO_ROTATE, SET_BRIGHTNESS, SET_CHARGING_MODE,
    SET_PORT_SWITCH, SET_SCREEN_OFF_TIME, SET_SCREEN_ORIENTATION,
};
use prime_proto::ota::{self, OtaConfig, Transfer};
use prime_proto::requests::{self, StatusBody};
use prime_proto::screensaver::{self, Current, Picture, Upload, UploadConfig, UploadError};
use prime_proto::settings::{CustomPower, Port, Write};
use prime_update::firmware::{self, ChargerFacts, Policy};
use prime_update::{drive, status as readback};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

const fn telemetry(opcode: u16, why: &'static str) -> Entry {
    Entry {
        opcode,
        function: FUNCTION_TELEMETRY,
        why,
    }
}

/// The app's hard allowlist: the handshake, read all info (`02 00`), bind
/// success (`02 0A`, which the official app sends on every connection and
/// which pairs a reset charger), and the setting writes the protocol doc
/// rates high or medium confidence (§13, §16): screen brightness `02 04`,
/// screen-off time `02 03`, charging mode `02 06` (the AI and standard
/// modes, and travel mode's custom profile; see [`app_sends`]), port on/off
/// `02 07`, orientation `02 0B` and automatic rotation `02 0D`. Nothing else
/// can reach the charger.
static EXTRA: [Entry; 8] = [
    telemetry(GET_ALL_INFO, "read: get all device info"),
    telemetry(
        BIND_SUCCESS,
        "bind success, sent on connect as the official app does",
    ),
    telemetry(SET_BRIGHTNESS, "write: screen brightness"),
    telemetry(SET_SCREEN_OFF_TIME, "write: screen-off time"),
    telemetry(
        SET_CHARGING_MODE,
        "write: charging mode, and travel mode's custom profile (mode 2)",
    ),
    telemetry(SET_PORT_SWITCH, "write: port on/off"),
    telemetry(SET_SCREEN_ORIENTATION, "write: screen orientation"),
    telemetry(SET_AUTO_ROTATE, "write: automatic rotation"),
];
pub const ALLOWLIST: Allowlist = Allowlist::new(&EXTRA);

/// For an untested model with a known read path: the handshake and read all
/// info, and nothing else, not even bind success. No model qualifies yet
/// (see [`prime_proto::models`]), so the app never uses it today.
static READ_ONLY_EXTRA: [Entry; 1] = [telemetry(GET_ALL_INFO, "read: get all device info")];
pub const READ_ONLY_ALLOWLIST: Allowlist = Allowlist::new(&READ_ONLY_EXTRA);

/// The firmware update's own list, used only for the session of a transfer
/// the user confirmed by typing the serial number: the handshake, read all
/// info, and the MCU path of the update (§7.4): condition check `00 89`,
/// image start `00 63` and image data `00 64`. The app flashes no module
/// image, so `00 2E`/`00 2F` are not on it; no setting write or bind is.
static FIRMWARE_EXTRA: [Entry; 4] = [
    telemetry(GET_ALL_INFO, "read: get all device info"),
    telemetry(
        ota::CHECK_CONDITIONS,
        "firmware update: 00 89 condition check",
    ),
    telemetry(ota::MCU_START, "firmware update: 00 63 MCU image start"),
    telemetry(ota::MCU_DATA, "firmware update: 00 64 MCU image data"),
];
pub const FIRMWARE_ALLOWLIST: Allowlist = Allowlist::new(&FIRMWARE_EXTRA);

/// The screen picture upload's own list, used only for the session of an
/// upload the user started: the handshake, read all info, and the upload
/// (§17): select `02 1F`, transfer start `02 20` and transfer data `02 21`.
/// The unverified on/off request `02 22` is not on it.
static PICTURE_EXTRA: [Entry; 4] = [
    telemetry(GET_ALL_INFO, "read: get all device info"),
    telemetry(screensaver::SELECT, "screen picture: 02 1F select"),
    telemetry(
        screensaver::TRANSFER_START,
        "screen picture: 02 20 transfer start",
    ),
    telemetry(
        screensaver::TRANSFER_DATA,
        "screen picture: 02 21 transfer data",
    ),
];
pub const PICTURE_ALLOWLIST: Allowlist = Allowlist::new(&PICTURE_EXTRA);

/// The allowlist for a model's support level: the full one only for a tested
/// model, the read-only one for an untested model, and none at all (no
/// session) for a model that is only detected.
pub fn allowlist_for(support: SupportLevel) -> Option<Allowlist> {
    match support {
        SupportLevel::Supported => Some(ALLOWLIST),
        SupportLevel::ReadOnlyUntested => Some(READ_ONLY_ALLOWLIST),
        SupportLevel::DetectOnly => None,
    }
}

/// Whether the app sends this write: a hard check on top of the opcode
/// allowlist. Nothing is written to a model that is not `Supported`. And
/// because the custom profile shares `02 06` with the charging mode, the
/// custom profile is allowed only as travel mode uses it (protocol doc
/// §16): mode value 2, the one confirmed on hardware, with every port at 0
/// or 15–140 W and at most 160 W in total. Travel mode writes its limits
/// this way and, when it ends, writes the user's stored profile (status
/// `AB`) back the same way. The charger acknowledges this write with 0x04
/// even when it applies it, so travel mode confirms it from status instead.
pub fn app_sends(support: SupportLevel, w: &Write) -> bool {
    if !support.allows_writes() {
        return false;
    }
    match w {
        Write::CustomPower(c) => {
            c.mode == CustomPower::MODE && CustomPower::check_watts(&c.watts).is_ok()
        }
        _ => true,
    }
}

/// Why the app will not open a session with a model, or `None` if it will.
/// Only a supported model gets a session: the app has no read-only view.
pub fn connect_refusal(model: Option<&str>) -> Option<String> {
    let known = model.and_then(Model::by_code);
    match (known, support_of(model)) {
        (_, SupportLevel::Supported) => None,
        (Some(m), _) => Some(format!(
            "The {} ({}) is not supported yet. Only the A2687 has been tested; this app sends \
             nothing to other models.",
            m.name, m.code
        )),
        (None, _) => {
            Some("This device's model is not recognised, so the app does not connect to it.".into())
        }
    }
}

/// Country sent in bind success (the official app's default).
const BIND_COUNTRY: &str = "US";
const SCAN_TIME: Duration = Duration::from_secs(6);
/// Re-poll when no frame arrived for this long.
const POLL_AFTER: Duration = Duration::from_secs(5);
/// Give up when no frame arrived for this long.
const LOST_AFTER: Duration = Duration::from_secs(20);

#[derive(Debug)]
pub enum Cmd {
    /// Load the saved session, guest ID state and app state.
    Restore,
    SignIn {
        email: String,
        password: String,
        region: Region,
    },
    SignOut,
    EnableGuest,
    /// Reload the account's devices and scan for chargers nearby.
    Refresh,
    /// `session` is chosen by the UI; events carry it back.
    /// `model` is the list entry's model code; only a supported model is
    /// connected to ([`connect_refusal`]).
    Connect {
        session: u64,
        mac: String,
        identity: IdentityKind,
        name: Option<String>,
        model: Option<String>,
    },
    /// Bind a (reset) charger to the guest ID, then connect. Supported
    /// models only, as `Connect`.
    Pair {
        session: u64,
        mac: String,
        name: Option<String>,
        model: Option<String>,
    },
    Disconnect,
    /// Change one setting on the connected charger.
    Write(Write),
    SetDetectThisComputer(bool),
    SetShowHistory(bool),
    /// The Screen Picture group's contact card, as the user left it.
    SetContactCard(ContactCard),
    /// Travel mode's switch and amounts.
    SetTravel {
        enabled: bool,
        limits: TravelLimits,
    },
    /// A Wi-Fi reading from NetworkManager.
    Wifi(WifiScan),
    /// Mark (or unmark) a Wi-Fi network as an airplane network.
    MarkAirplane {
        ssid: String,
        on: bool,
    },
    /// The user's own airplane networks and the built-in names switched
    /// off, from the airplane network editor.
    SetAirplaneNetworks(UserLists),
    /// From a session: the load test matched this port for a charger.
    RememberThisComputer {
        key: String,
        port: CachedPort,
    },
    /// From a session: this computer runs on battery, so drop the port
    /// remembered for this charger.
    ForgetThisComputer {
        key: String,
    },
    /// Check which port is this computer's now: the switch test with one
    /// port supplying power, else the load test.
    CheckThisComputer,
    /// Run the switch test now, on every port supplying power in turn
    /// ("Find This Computer's Port").
    FindThisComputer,
    /// Stop the running load test or switch test.
    CancelDetection,
    /// The window was hidden (closed while running in the background) or
    /// shown again. While hidden, a charger session stays open only until
    /// travel mode has nothing left to write or confirm.
    SetHidden(bool),
    /// The "Run in Background" preference: asks the Background portal for
    /// permission and autostart (on), or drops autostart (off).
    SetRunInBackground(bool),
    /// The Background portal's answer; `switched_on`: the user just turned
    /// the preference on (rather than the app checking it at start).
    BackgroundAnswered {
        switched_on: bool,
        result: Result<(), String>,
    },
    /// Ask Anker whether it offers newer firmware for the open charger
    /// (signed in only). `installed`: the version the charger reports.
    CheckFirmware {
        serial: String,
        installed: String,
        mac: Option<String>,
    },
    /// From the check's task: Anker's answer, kept for the download.
    FirmwareFound {
        serial: String,
        updates: Vec<OtaUpdate>,
    },
    /// Download and verify the update found, then check it against the
    /// charger's serial and version.
    DownloadFirmware {
        serial: String,
        installed: String,
    },
    /// From the download's task: the verified update is in `dir`.
    FirmwareDownloaded {
        serial: String,
        dir: PathBuf,
    },
    /// Install the downloaded update. The user typed `typed_serial` in the
    /// confirmation; it must be the serial the charger reports on the
    /// transfer's own session. `session`: the id of the operation's events
    /// and of the session opened again after it.
    InstallFirmware {
        session: u64,
        typed_serial: String,
    },
    /// Upload `jpeg` (already converted to 240×240) as the charger's screen
    /// picture. `session` as for [`Cmd::InstallFirmware`].
    UploadPicture {
        session: u64,
        jpeg: Vec<u8>,
    },
    /// Stop the transfer under way.
    CancelTransfer,
    /// From an operation's task: it is over; connect again as `session`.
    OpFinished {
        session: u64,
    },
}

#[derive(Debug)]
pub enum Event {
    Restored {
        account: Option<AccountSummary>,
        state: AppState,
    },
    SignInFinished(Result<AccountSummary, String>),
    SignedOut,
    GuestEnabled(Result<(), String>),
    Devices(Result<Vec<AccountDevice>, String>),
    Nearby(Result<Vec<NearbyCharger>, String>),
    RefreshFinished,
    /// The saved state changed (a charger was paired, a preference set).
    State(AppState),
    /// Something to show briefly.
    Toast(String),
    /// The Wi-Fi network this computer is on, and whether it counts as an
    /// airplane network.
    Wifi {
        connected: Option<String>,
        kind: Option<airplane::Kind>,
    },
    /// Travel mode was turned on because of this airplane network.
    TravelAutoOn(String),
    /// This computer left the airplane network that turned travel mode on,
    /// so it was turned off again.
    TravelAutoOff(String),
    /// An airplane network is around: offer travel mode.
    TravelOffer(String),
    /// What the Background portal answered: allowed, or why not.
    Background(Result<(), String>),
    /// Travel mode could not be put on (or taken off) the charger while the
    /// window was closed.
    BackgroundTravelProblem(String),
    /// Checking for and downloading a firmware update.
    Firmware(FirmwareEvent),
    /// About the session with id `session` (older sessions' events are stale).
    Charger {
        session: u64,
        event: ChargerEvent,
    },
}

#[derive(Debug)]
pub enum ChargerEvent {
    Progress(String),
    Pairing,
    Connected {
        serial: Option<String>,
    },
    Status(Box<Status>),
    /// Readings from before the session, oldest first, each with its age
    /// (only demo mode has any).
    Backfill(Vec<(Duration, Box<Status>)>),
    /// The charger acknowledged a setting write (`ok` = success status).
    WriteAck {
        setting: &'static str,
        ok: bool,
    },
    /// What is known about which port powers this computer.
    ThisComputer(Placement),
    /// The "this computer" load test: sent when it starts, with every
    /// reading and step during it, and when it finishes or is canceled.
    LoadTest(Box<RunView>),
    /// The switch test: sent when it starts, at each step, and when it
    /// ends.
    SwitchTest(SwitchView),
    /// What the switch test offers while no port is labeled.
    SwitchOffer(Offer),
    /// Where travel mode stands on this charger.
    Travel(TravelView),
    /// Travel mode ended and the user's own setup is back (described).
    TravelRestored(String),
    /// A firmware update or picture upload: its progress and result.
    Op(OpEvent),
    Ended(EndReason),
}

pub type EventTx = async_channel::Sender<Event>;

/// Start the backend thread.
pub fn spawn() -> (mpsc::UnboundedSender<Cmd>, async_channel::Receiver<Event>) {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (ev_tx, ev_rx) = async_channel::unbounded();
    let own_tx = cmd_tx.clone();
    let wifi_tx = cmd_tx.clone();
    crate::wifi::spawn(move |scan| wifi_tx.send(Cmd::Wifi(scan)).is_ok());
    std::thread::Builder::new()
        .name("backend".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("tokio runtime");
            rt.block_on(Backend::new(ev_tx, own_tx).run(cmd_rx));
        })
        .expect("backend thread");
    (cmd_tx, ev_rx)
}

fn now_secs() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0)
}

enum SessCmd {
    Write(Write),
    Detect(bool),
    /// Check which port is this computer's now.
    Check,
    /// Run the switch test on every port supplying power.
    Find,
    /// Stop the load test or the switch test.
    Cancel,
    Travel(TravelConfig),
    /// The window is hidden: end the session once travel mode is settled.
    Hidden(bool),
    Close,
}

struct Running {
    tx: mpsc::UnboundedSender<SessCmd>,
    task: JoinHandle<()>,
    /// The connected model's support level; writes need `Supported`.
    support: SupportLevel,
    /// Opened by the backend for travel mode with the window closed, not
    /// by the charger page.
    background: bool,
}

/// The session id of sessions the backend opens itself with the window
/// closed; the window never uses it, so it ignores their events.
const BACKGROUND_SESSION: u64 = u64::MAX;

/// The longest a session opened with the window closed may stay connected.
const BACKGROUND_LIMIT: Duration = Duration::from_secs(120);

/// Why the Background portal is asked for permission.
const BACKGROUND_REASON: &str = "Power Manager keeps watching for airplane Wi-Fi with its window \
                                 closed, and turns travel mode on the charger on or off.";

/// What a session needs for "this computer" detection.
struct DetectSetup {
    enabled: bool,
    cache: BTreeMap<String, CachedPort>,
    /// Sends [`Cmd::RememberThisComputer`] back to the backend.
    cmd: mpsc::UnboundedSender<Cmd>,
}

/// What a session needs for travel mode.
struct TravelSetup {
    config: TravelConfig,
    /// Where the user's saved charging setups are kept.
    dir: PathBuf,
}

/// How the charger page's session was opened, to open it again after a
/// firmware update or picture upload.
#[derive(Clone)]
struct LinkParams {
    mac: String,
    user_id: Option<String>,
    name: Option<String>,
    model: Option<String>,
}

/// What Anker offered for a charger, and where the verified download is.
#[derive(Clone)]
struct FirmwareFound {
    serial: String,
    updates: Vec<OtaUpdate>,
    dir: Option<PathBuf>,
}

/// A firmware update or picture upload under way. No charger session runs
/// beside it: writes, travel mode and the load test wait until it ends.
struct OpRunning {
    cancel: watch::Sender<bool>,
    task: JoinHandle<()>,
}

/// What an operation's task needs to open its own session.
struct OpLink {
    addr: prime_ble::Address,
    user_id: String,
    /// Becomes true when the user cancels.
    cancelled: watch::Receiver<bool>,
}

/// Sends a charger page event for one session.
type ChargerSender = std::sync::Arc<dyn Fn(ChargerEvent) + Send + Sync>;

fn charger_sender(ev: &EventTx, session: u64) -> ChargerSender {
    let ev = ev.clone();
    std::sync::Arc::new(move |event| {
        let _ = ev.try_send(Event::Charger { session, event });
    })
}

struct Backend {
    ev: EventTx,
    own: mpsc::UnboundedSender<Cmd>,
    dir: PathBuf,
    state: AppState,
    account: Option<AccountSession>,
    guest: Option<String>,
    session: Option<Running>,
    link: Option<LinkParams>,
    firmware: Option<FirmwareFound>,
    op: Option<OpRunning>,
    /// Airplane networks: the built-in list plus the user's marks.
    matcher: Matcher,
    watch: Watch,
    /// The last Wi-Fi reading.
    wifi: Option<WifiScan>,
    /// The last Wi-Fi state sent to the UI.
    wifi_shown: Option<(Option<String>, Option<airplane::Kind>)>,
    /// The window is hidden (the app runs in the background).
    hidden: bool,
}

impl Backend {
    fn new(ev: EventTx, own: mpsc::UnboundedSender<Cmd>) -> Self {
        let dir = store::config_dir();
        let state = store::load_state(&dir);
        Backend {
            ev,
            own,
            matcher: Matcher::new(&airplane::builtin(), &state.airplane),
            state,
            dir,
            account: None,
            guest: None,
            session: None,
            link: None,
            firmware: None,
            op: None,
            watch: Watch::default(),
            wifi: None,
            wifi_shown: None,
            hidden: false,
        }
    }

    /// The charger session, if one is open.
    fn open_session(&self) -> Option<&Running> {
        self.session.as_ref().filter(|r| !r.task.is_finished())
    }

    /// A firmware update or picture upload holds the charger.
    fn busy(&self) -> bool {
        self.op.as_ref().is_some_and(|o| !o.task.is_finished())
    }

    /// Send travel mode's settings to the charger session, if one is open.
    /// With the window hidden and no session, connect to the charger opened
    /// last just long enough to apply them (or put the user's setup back).
    /// Nothing is sent during a firmware update or picture upload; the
    /// session opened after it starts from the saved settings.
    async fn travel_to_session(&mut self) {
        if self.busy() {
            return;
        }
        if let Some(r) = self.open_session() {
            let _ = r.tx.send(SessCmd::Travel(self.state.travel.config()));
        } else if self.hidden {
            self.start_background_session().await;
        }
    }

    /// Connect to the charger opened last, for travel mode only: the session
    /// ends by itself once the limits are confirmed (or the user's own setup
    /// is back), so no status session stays open with the window closed.
    async fn start_background_session(&mut self) {
        let Some(c) = self.state.travel.charger.clone() else {
            self.emit(Event::BackgroundTravelProblem(
                "Open the charger in Power Manager once, so travel mode knows which charger to \
                 look after."
                    .into(),
            ));
            return;
        };
        let id = match c.identity {
            IdentityKind::Account => self.account.as_ref().map(|a| a.user_id.clone()),
            IdentityKind::Guest => self.guest_id().await,
        };
        self.start_session(BACKGROUND_SESSION, c.mac, id, false, c.name, c.model)
            .await;
        if let Some(r) = self.session.as_mut() {
            r.background = true;
            let _ = r.tx.send(SessCmd::Hidden(true));
        }
    }

    /// Act on a Wi-Fi reading: turn travel mode on or off for an airplane
    /// network, or offer it.
    async fn on_wifi(&mut self, scan: WifiScan) {
        let today = airplane::day(u64::from(now_secs()));
        let actions = self.watch.on_scan(
            &self.matcher,
            &scan,
            self.state.travel.enabled,
            self.state.travel.auto_ssid.as_deref(),
            &self.state.airplane_offers,
            today,
        );
        let shown = (
            scan.connected.clone(),
            scan.connected.as_deref().and_then(|c| self.matcher.find(c)),
        );
        if self.wifi_shown.as_ref() != Some(&shown) {
            self.emit(Event::Wifi {
                connected: shown.0.clone(),
                kind: shown.1,
            });
            self.wifi_shown = Some(shown);
        }
        self.wifi = Some(scan);
        if actions.is_empty() {
            return;
        }
        let mut events = Vec::new();
        for a in actions {
            match a {
                WifiAction::EnableAuto(s) => {
                    self.state.travel.enabled = true;
                    self.state.travel.auto_ssid = Some(s.clone());
                    events.push(Event::TravelAutoOn(s));
                }
                WifiAction::DisableAuto(s) => {
                    self.state.travel.enabled = false;
                    self.state.travel.auto_ssid = None;
                    events.push(Event::TravelAutoOff(s));
                }
                WifiAction::Offer(s) => {
                    airplane::offered(&mut self.state.airplane_offers, &s, today);
                    events.push(Event::TravelOffer(s));
                }
            }
        }
        self.save_state();
        self.travel_to_session().await;
        for e in events {
            self.emit(e);
        }
    }

    /// The user's airplane networks changed: save them, and act on the
    /// Wi-Fi again with the new list.
    async fn set_airplane(&mut self, lists: UserLists) {
        self.state.airplane = lists;
        self.matcher = Matcher::new(&airplane::builtin(), &self.state.airplane);
        self.save_state();
        if let Some(scan) = self.wifi.clone() {
            self.on_wifi(scan).await;
        }
    }

    fn emit(&self, e: Event) {
        let _ = self.ev.try_send(e);
    }

    fn save_state(&self) {
        if let Err(e) = store::save_state(&self.dir, &self.state) {
            self.emit(Event::Toast(format!("Could not save settings: {e}")));
        }
        self.emit(Event::State(self.state.clone()));
    }

    async fn run(mut self, mut rx: mpsc::UnboundedReceiver<Cmd>) {
        while let Some(cmd) = rx.recv().await {
            self.handle(cmd).await;
        }
        self.stop_session().await;
    }

    async fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Restore => {
                self.account = match store::load_account().await {
                    Ok(a) => a,
                    Err(e) => {
                        self.emit(Event::Toast(format!("Keyring: {e}")));
                        None
                    }
                };
                if self.state.guest_enabled {
                    self.guest = store::guest_id().await.ok();
                }
                self.emit(Event::Restored {
                    account: self.account.as_ref().map(AccountSession::summary),
                    state: self.state.clone(),
                });
                if self.state.prefs.run_in_background {
                    // Granted before: this answers at once, and confirms the
                    // permission still holds. The preference stays on, so a
                    // portal that is briefly unavailable changes nothing.
                    self.ask_background(false);
                }
            }
            Cmd::SignIn {
                email,
                password,
                region,
            } => {
                let r = sign_in(&email, &password, region).await;
                match r {
                    Ok(s) => {
                        if let Err(e) = store::save_account(&s).await {
                            self.emit(Event::Toast(format!(
                                "Signed in, but the session could not be saved: {e}"
                            )));
                        }
                        let summary = s.summary();
                        self.account = Some(s);
                        self.emit(Event::SignInFinished(Ok(summary)));
                    }
                    Err(e) => self.emit(Event::SignInFinished(Err(e))),
                }
            }
            Cmd::SignOut => {
                if self
                    .session
                    .as_ref()
                    .is_some_and(|_| self.account.is_some())
                {
                    self.stop_session().await;
                }
                self.account = None;
                if let Err(e) = store::delete_account().await {
                    self.emit(Event::Toast(format!("Keyring: {e}")));
                }
                self.emit(Event::SignedOut);
            }
            Cmd::EnableGuest => match store::guest_id().await {
                Ok(id) => {
                    self.guest = Some(id);
                    self.state.guest_enabled = true;
                    self.save_state();
                    self.emit(Event::GuestEnabled(Ok(())));
                }
                Err(e) => self.emit(Event::GuestEnabled(Err(e))),
            },
            Cmd::Refresh => {
                // Runs on its own so a slow scan does not hold up connecting.
                let account = self.account.clone();
                // Scanning while connected could disturb the session.
                let scan =
                    self.session.as_ref().is_none_or(|r| r.task.is_finished()) && !self.busy();
                let ev = self.ev.clone();
                tokio::spawn(async move {
                    if let Some(a) = account {
                        let _ = ev.try_send(Event::Devices(account_devices(&a).await));
                    }
                    if scan {
                        let _ = ev.try_send(Event::Nearby(scan_nearby().await));
                    }
                    let _ = ev.try_send(Event::RefreshFinished);
                });
            }
            // The charger page cannot be left during an operation, and the
            // session comes back by itself after it.
            Cmd::Connect { .. } | Cmd::Pair { .. } | Cmd::Disconnect if self.busy() => {}
            Cmd::Connect {
                session,
                mac,
                identity,
                name,
                model,
            } => {
                let id = match identity {
                    IdentityKind::Account => self.account.as_ref().map(|a| a.user_id.clone()),
                    IdentityKind::Guest => self.guest_id().await,
                };
                if connect_refusal(model.as_deref()).is_none() {
                    self.remember_travel_charger(TravelCharger {
                        mac: mac.clone(),
                        identity,
                        name: name.clone(),
                        model: model.clone(),
                    });
                }
                self.start_session(session, mac, id, false, name, model)
                    .await;
            }
            Cmd::Pair {
                session,
                mac,
                name,
                model,
            } => {
                if connect_refusal(model.as_deref()).is_none() {
                    self.remember_travel_charger(TravelCharger {
                        mac: mac.clone(),
                        identity: IdentityKind::Guest,
                        name: name.clone(),
                        model: model.clone(),
                    });
                }
                let id = self.guest_id().await;
                self.start_session(session, mac, id, true, name, model)
                    .await;
            }
            Cmd::Disconnect => self.stop_session().await,
            Cmd::Write(w) => {
                if let Some(r) = self.session.as_ref().filter(|r| app_sends(r.support, &w)) {
                    let _ = r.tx.send(SessCmd::Write(w));
                }
            }
            Cmd::SetDetectThisComputer(on) => {
                self.state.prefs.detect_this_computer = on;
                self.save_state();
                if let Some(r) = &self.session {
                    let _ = r.tx.send(SessCmd::Detect(on));
                }
            }
            Cmd::SetShowHistory(on) => {
                self.state.prefs.show_history = on;
                self.save_state();
            }
            Cmd::SetContactCard(card) => {
                if self.state.contact_card != card {
                    self.state.contact_card = card;
                    self.save_state();
                }
            }
            Cmd::SetTravel { enabled, limits } => {
                let t = &mut self.state.travel;
                let mut changed = (t.enabled, t.limits) != (enabled, limits);
                t.enabled = enabled;
                t.limits = limits;
                if !enabled {
                    // Turned off (or undone) while an airplane network had
                    // turned it on: stay off until that network is left.
                    if let Some(a) = t.auto_ssid.take() {
                        self.watch.dismiss(&a);
                        changed = true;
                    }
                }
                if changed {
                    self.save_state();
                }
                self.travel_to_session().await;
            }
            Cmd::Wifi(scan) => self.on_wifi(scan).await,
            Cmd::MarkAirplane { ssid, on } => {
                let mut lists = self.state.airplane.clone();
                lists.mark(&ssid, on);
                self.set_airplane(lists).await;
            }
            Cmd::SetAirplaneNetworks(lists) => self.set_airplane(lists).await,
            Cmd::RememberThisComputer { key, port } => {
                if self.state.this_computer.get(&key) != Some(&port) {
                    self.state.this_computer.insert(key, port);
                    self.save_state();
                }
            }
            Cmd::ForgetThisComputer { key } => {
                if self.state.this_computer.remove(&key).is_some() {
                    self.save_state();
                }
            }
            Cmd::CheckThisComputer => {
                if let Some(r) = self.open_session() {
                    let _ = r.tx.send(SessCmd::Check);
                }
            }
            Cmd::FindThisComputer => {
                if let Some(r) = self.open_session() {
                    let _ = r.tx.send(SessCmd::Find);
                }
            }
            Cmd::CancelDetection => {
                if let Some(r) = self.open_session() {
                    let _ = r.tx.send(SessCmd::Cancel);
                }
            }
            Cmd::SetHidden(hidden) => {
                self.hidden = hidden;
                // A background session ends by itself; the charger page's
                // own session goes on (shown) or winds down (hidden).
                if let Some(r) = self.open_session().filter(|r| !r.background) {
                    let _ = r.tx.send(SessCmd::Hidden(hidden));
                }
            }
            Cmd::SetRunInBackground(true) => self.ask_background(true),
            Cmd::SetRunInBackground(false) => {
                self.state.prefs.run_in_background = false;
                self.save_state();
                // Stop starting at login; nothing to tell the user.
                tokio::spawn(request_background(false));
            }
            Cmd::BackgroundAnswered {
                switched_on,
                result,
            } => {
                if switched_on {
                    self.state.prefs.run_in_background = result.is_ok();
                    self.save_state();
                }
                self.emit(Event::Background(result));
            }
            Cmd::CheckFirmware {
                serial,
                installed,
                mac,
            } => self.check_firmware(serial, installed, mac),
            Cmd::FirmwareFound { serial, updates } => {
                self.firmware = Some(FirmwareFound {
                    serial,
                    updates,
                    dir: None,
                });
            }
            Cmd::DownloadFirmware { serial, installed } => {
                self.download_firmware(serial, installed);
            }
            Cmd::FirmwareDownloaded { serial, dir } => {
                if let Some(f) = self.firmware.as_mut().filter(|f| f.serial == serial) {
                    f.dir = Some(dir);
                }
            }
            Cmd::InstallFirmware {
                session,
                typed_serial,
            } => self.install_firmware(session, typed_serial).await,
            Cmd::UploadPicture { session, jpeg } => self.upload_picture(session, jpeg).await,
            Cmd::CancelTransfer => {
                if let Some(o) = &self.op {
                    let _ = o.cancel.send(true);
                }
            }
            Cmd::OpFinished { session } => {
                self.op = None;
                if let Some(l) = self.link.clone() {
                    self.start_session(session, l.mac, l.user_id, false, l.name, l.model)
                        .await;
                }
            }
        }
    }

    /// Ask Anker on a task of its own; the answer comes back as
    /// [`Event::Firmware`] (and the offer as [`Cmd::FirmwareFound`]).
    fn check_firmware(&self, serial: String, installed: String, mac: Option<String>) {
        let done = |r| Event::Firmware(FirmwareEvent::Checked(r));
        let Some(account) = self.account.clone() else {
            self.emit(done(Err(update::GUEST_CHECK.into())));
            return;
        };
        let (ev, own) = (self.ev.clone(), self.own.clone());
        tokio::spawn(async move {
            let r = ota_updates(&account, &serial, &installed, mac).await;
            let r = r.map(|updates| {
                let offer = update::offer_of(&updates, &installed);
                let _ = own.send(Cmd::FirmwareFound { serial, updates });
                offer
            });
            let _ = ev.try_send(done(r));
        });
    }

    /// Download the update found into the app's data directory, verify it
    /// (size and MD5, then again as the flash will read it) and check it
    /// against the charger.
    fn download_firmware(&self, serial: String, installed: String) {
        let done = |r| Event::Firmware(FirmwareEvent::Downloaded(r));
        let found = self.firmware.clone().filter(|f| f.serial == serial);
        let (Some(account), Some(found)) = (self.account.clone(), found) else {
            self.emit(done(Err("Check for updates first.".into())));
            return;
        };
        if !serial.chars().all(|c| c.is_ascii_alphanumeric()) || serial.is_empty() {
            self.emit(done(Err(format!("“{serial}” is not a serial number."))));
            return;
        }
        let dir = store::data_dir().join("firmware").join(&serial);
        let (ev, own) = (self.ev.clone(), self.own.clone());
        tokio::spawn(async move {
            let r = download(&account, &serial, &found.updates, &dir, &ev).await;
            let r = r.and_then(|()| {
                let fw = firmware::load(&dir)?;
                let facts = ChargerFacts {
                    serial: Some(serial.clone()),
                    firmware: Some(installed),
                    module: None,
                };
                let checked = firmware::check(&fw, &facts, Policy::APP);
                Ok(Readiness {
                    problems: checked.problems,
                })
            });
            if r.is_ok() {
                let _ = own.send(Cmd::FirmwareDownloaded { serial, dir });
            }
            let _ = ev.try_send(done(r));
        });
    }

    /// Start the confirmed firmware update: the charger page's session ends,
    /// and a session with [`FIRMWARE_ALLOWLIST`] is opened for the transfer
    /// only. Refused unless the model is Supported and an update was
    /// downloaded; the transfer's task checks serial, model and version
    /// again on its own session.
    async fn install_firmware(&mut self, session: u64, typed_serial: String) {
        let Some(dir) = self.firmware.as_ref().and_then(|f| f.dir.clone()) else {
            if !self.busy() {
                op_finished(
                    &*charger_sender(&self.ev, session),
                    Op::Firmware,
                    false,
                    "Download the update first.",
                );
            }
            return;
        };
        self.start_op(Op::Firmware, session, move |link, send| async move {
            let send = |e| send(e);
            flash(
                link.addr,
                &link.user_id,
                &dir,
                typed_serial.trim(),
                link.cancelled,
                &send,
            )
            .await
        })
        .await;
    }

    /// Upload a screen picture the user chose: the charger page's session
    /// ends, and a session with [`PICTURE_ALLOWLIST`] is opened for the
    /// upload only. Refused unless the model is Supported.
    async fn upload_picture(&mut self, session: u64, jpeg: Vec<u8>) {
        self.start_op(Op::Picture, session, move |link, send| async move {
            let send = |e| send(e);
            send_picture(link.addr, &link.user_id, jpeg, link.cancelled, &send).await
        })
        .await;
    }

    /// Run `work` as operation `op` on a task of its own, after ending the
    /// charger page's session; when it ends, report its result and connect
    /// again as `session`. Refused while another operation runs, and unless
    /// the charger is a Supported model with a user id.
    async fn start_op<F, Fut>(&mut self, op: Op, session: u64, work: F)
    where
        F: FnOnce(OpLink, ChargerSender) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<String, String>> + Send,
    {
        if self.busy() {
            return;
        }
        let send = charger_sender(&self.ev, session);
        let refused = |send: &ChargerSender| op_finished(&**send, op, false, NOT_SUPPORTED);
        let Some(l) = self.link.clone() else {
            op_finished(&*send, op, false, "The charger is not connected.");
            return;
        };
        if connect_refusal(l.model.as_deref()).is_some()
            || !support_of(l.model.as_deref()).allows_writes()
        {
            refused(&send);
            return;
        }
        let (Some(user_id), Some(addr)) = (l.user_id.clone(), prime_ble::parse_address(&l.mac))
        else {
            refused(&send);
            return;
        };
        self.stop_session().await;
        let (cancel, cancelled) = watch::channel(false);
        let own = self.own.clone();
        let link = OpLink {
            addr,
            user_id,
            cancelled,
        };
        let task = tokio::spawn(async move {
            let (ok, message) = match work(link, send.clone()).await {
                Ok(m) => (true, m),
                Err(m) => (false, m),
            };
            op_finished(&*send, op, ok, &message);
            let _ = own.send(Cmd::OpFinished { session });
        });
        self.op = Some(OpRunning { cancel, task });
    }

    /// Ask the Background portal on a task of its own (the user may take a
    /// while to answer); the answer comes back as
    /// [`Cmd::BackgroundAnswered`].
    fn ask_background(&self, switched_on: bool) {
        let own = self.own.clone();
        tokio::spawn(async move {
            let result = request_background(true).await;
            let _ = own.send(Cmd::BackgroundAnswered {
                switched_on,
                result,
            });
        });
    }

    /// Remember the charger the user opened, for travel mode with the
    /// window closed.
    fn remember_travel_charger(&mut self, c: TravelCharger) {
        if self.state.travel.charger.as_ref() != Some(&c) {
            self.state.travel.charger = Some(c);
            self.save_state();
        }
    }

    async fn guest_id(&mut self) -> Option<String> {
        if self.guest.is_none() {
            match store::guest_id().await {
                Ok(id) => self.guest = Some(id),
                Err(e) => self.emit(Event::Toast(format!("Keyring: {e}"))),
            }
        }
        self.guest.clone()
    }

    async fn stop_session(&mut self) {
        if let Some(r) = self.session.take() {
            let _ = r.tx.send(SessCmd::Close);
            let abort = r.task.abort_handle();
            if tokio::time::timeout(Duration::from_secs(5), r.task)
                .await
                .is_err()
            {
                abort.abort();
            }
        }
    }

    async fn start_session(
        &mut self,
        id: u64,
        mac: String,
        user_id: Option<String>,
        pair: bool,
        name: Option<String>,
        model: Option<String>,
    ) {
        self.stop_session().await;
        if id != BACKGROUND_SESSION {
            self.link = Some(LinkParams {
                mac: mac.clone(),
                user_id: user_id.clone(),
                name: name.clone(),
                model: model.clone(),
            });
        }
        let ev = self.ev.clone();
        let send = move |event: ChargerEvent| {
            // The window ignores a background session's events; only what
            // went wrong is passed on, for a notification.
            if id == BACKGROUND_SESSION {
                if let Some(why) = background_problem(&event) {
                    let _ = ev.try_send(Event::BackgroundTravelProblem(why));
                }
            }
            let _ = ev.try_send(Event::Charger { session: id, event });
        };
        // Nothing, not even the handshake, goes to a model that is not
        // supported.
        if let Some(why) = connect_refusal(model.as_deref()) {
            send(ChargerEvent::Ended(EndReason::Failed(why)));
            return;
        }
        let support = support_of(model.as_deref());
        let Some(allowlist) = allowlist_for(support) else {
            send(ChargerEvent::Ended(EndReason::Failed(
                "This model is not supported yet.".into(),
            )));
            return;
        };
        let Some(user_id) = user_id else {
            send(ChargerEvent::Ended(EndReason::Failed(
                "Sign in, or use the app without an account, first.".into(),
            )));
            return;
        };
        let Some(addr) = prime_ble::parse_address(&mac) else {
            send(ChargerEvent::Ended(EndReason::Failed(format!(
                "{mac} is not a Bluetooth address."
            ))));
            return;
        };
        if pair {
            // Remember the charger before trying: a half-finished pairing
            // still leaves it bound to the guest ID.
            self.state.add_paired(&addr.to_string(), name, model);
            self.save_state();
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let detect = DetectSetup {
            enabled: self.state.prefs.detect_this_computer,
            cache: self.state.this_computer.clone(),
            cmd: self.own.clone(),
        };
        let travel = TravelSetup {
            config: self.state.travel.config(),
            dir: self.dir.clone(),
        };
        let link = Link {
            addr,
            allowlist,
            support,
        };
        let task = tokio::spawn(run_session(link, user_id, pair, detect, travel, rx, send));
        self.session = Some(Running {
            tx,
            task,
            support,
            background: false,
        });
    }
}

/// What to tell the user about a background session's event, if anything.
fn background_problem(event: &ChargerEvent) -> Option<String> {
    let why = match event {
        ChargerEvent::Travel(v) => match &v.phase {
            travel::Phase::Failed(why) => why.clone(),
            _ => return None,
        },
        ChargerEvent::Ended(EndReason::Closed) => return None,
        ChargerEvent::Ended(EndReason::OutOfRange) => {
            "The charger was not found nearby. Travel mode is applied when Power Manager next \
             connects to it."
                .into()
        }
        ChargerEvent::Ended(EndReason::Refused) => {
            "The charger did not accept this computer's ID. Open it in Power Manager to see why."
                .into()
        }
        ChargerEvent::Ended(EndReason::Failed(why) | EndReason::Lost(why)) => why.clone(),
        _ => return None,
    };
    Some(why)
}

/// Ask the Background portal to let the app run with its window closed and
/// start it at login (`enable`), or to stop starting it at login.
async fn request_background(enable: bool) -> Result<(), String> {
    use ashpd::desktop::background::Background;
    use ashpd::desktop::ResponseError;
    let unavailable = |e: ashpd::Error| match e {
        ashpd::Error::Response(ResponseError::Cancelled) => {
            "Running in the background was not allowed, so closing the window quits Power \
             Manager. It can be allowed in Settings, under Apps."
                .to_string()
        }
        e => format!(
            "Running in the background is not available here ({e}), so closing the window quits \
             Power Manager."
        ),
    };
    let answer = Background::request()
        .reason(BACKGROUND_REASON)
        .auto_start(enable)
        .command(["power-manager", "--background"])
        .dbus_activatable(false)
        .send()
        .await
        .map_err(unavailable)?
        .response()
        .map_err(unavailable)?;
    if enable && !answer.run_in_background() {
        return Err(unavailable(ashpd::Error::Response(
            ResponseError::Cancelled,
        )));
    }
    Ok(())
}

async fn account_devices(a: &AccountSession) -> Result<Vec<AccountDevice>, String> {
    let c = AnkerClient::new(a.client_info()).map_err(|e| cloud_message(&e))?;
    c.with_credentials(a.credentials())
        .devices()
        .await
        .map(|(d, _)| d.iter().map(AccountDevice::from).collect())
        .map_err(|e| cloud_message(&e))
}

const NOT_SUPPORTED: &str = "Only a supported charger (the A2687) can be updated from this app.";

/// Anker's answer for one charger, as the app's own OTA page asks it.
async fn ota_updates(
    a: &AccountSession,
    serial: &str,
    installed: &str,
    mac: Option<String>,
) -> Result<Vec<OtaUpdate>, String> {
    let c = AnkerClient::new(a.client_info())
        .map_err(|e| cloud_message(&e))?
        .with_credentials(a.credentials());
    let params = OtaCheckParams {
        device_mac: mac,
        ..OtaCheckParams::default()
    };
    c.ota_check(serial, &update::cloud_version(installed), &params)
        .await
        .map(|(u, _)| u)
        .map_err(|e| cloud_message(&e))
}

/// Download every image Anker offered into `dir`, verified against its
/// size and MD5, and write the manifest the flash reads (the same as
/// `anker-fw download`'s).
async fn download(
    a: &AccountSession,
    serial: &str,
    updates: &[OtaUpdate],
    dir: &Path,
    ev: &EventTx,
) -> Result<(), String> {
    let images = update::downloads(updates);
    if images.is_empty() {
        return Err("Anker listed nothing to download.".into());
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not save the update: {e}"))?;
    let c = AnkerClient::new(a.client_info())
        .map_err(|e| cloud_message(&e))?
        .with_credentials(a.credentials());
    let total = images
        .iter()
        .map(|i| i.size)
        .sum::<Option<u64>>()
        .filter(|t| *t > 0);
    let mut before = 0;
    let mut entries = Vec::new();
    let mut failed = None;
    for img in &images {
        let dest = dir.join(anker_cloud::image_filename(img));
        let r = anker_cloud::download_verified(
            c.http(),
            img.url.as_deref().unwrap_or_default(),
            img.md5.as_deref(),
            img.size,
            &dest,
            |received, _| {
                let _ = ev.try_send(Event::Firmware(FirmwareEvent::Downloading {
                    received: before + received,
                    total,
                }));
            },
        )
        .await;
        before += img.size.unwrap_or(0);
        let meta = serde_json::to_value(img).unwrap_or_default();
        let result = match r {
            Ok(o) => Ok(serde_json::to_value(&o).unwrap_or_default()),
            Err(e) => {
                let why = format!("The download of {} failed: {e}", img.component);
                failed.get_or_insert(why);
                Err(e.to_string())
            }
        };
        entries.push(firmware::manifest_entry(meta, result));
    }
    let m = firmware::manifest(
        serial,
        &now_secs().to_string(),
        concat!("power-manager ", env!("CARGO_PKG_VERSION")),
        entries,
    );
    let data = serde_json::to_vec_pretty(&m).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("manifest.json"), data)
        .map_err(|e| format!("Could not save the update: {e}"))?;
    failed.map_or(Ok(()), Err)
}

fn op_progress(
    send: &dyn Fn(ChargerEvent),
    op: Op,
    title: &str,
    fraction: Option<f64>,
    left: Option<Duration>,
) {
    send(ChargerEvent::Op(OpEvent::Progress {
        op,
        title: title.into(),
        fraction,
        left,
    }));
}

fn op_finished(send: &dyn Fn(ChargerEvent), op: Op, ok: bool, message: &str) {
    send(ChargerEvent::Op(OpEvent::Finished {
        op,
        ok,
        message: message.into(),
    }));
}

/// How long the charger is given to install and restart when it names no
/// time.
const DEFAULT_REBOOT: Duration = Duration::from_secs(60);
/// Attempts to read the version after the restart, and the pause between.
const RECONNECTS: u32 = 6;
const RECONNECT_PAUSE: Duration = Duration::from_secs(15);

/// The firmware update itself, on a session of its own with
/// [`FIRMWARE_ALLOWLIST`]: the files verified again, the serial typed and
/// the charger's serial, model and version checked again on this session,
/// the transfer (prime-ctl's driver), then the restart and the version read
/// back. `Ok` only if the charger reports a new version afterwards.
async fn flash(
    addr: prime_ble::Address,
    user_id: &str,
    dir: &Path,
    typed_serial: &str,
    cancelled: watch::Receiver<bool>,
    send: &(impl Fn(ChargerEvent) + Send + Sync),
) -> Result<String, String> {
    let progress =
        |title: &str, fraction, left| op_progress(send, Op::Firmware, title, fraction, left);
    let cancel = || {
        let mut c = cancelled.clone();
        async move {
            let _ = c.wait_for(|c| *c).await;
        }
    };
    progress("Checking the downloaded update", None, None);
    let fw = firmware::load(dir).map_err(|e| format!("The download did not verify: {e}"))?;
    progress("Connecting to the charger", None, None);
    let mut s = Session::establish(
        addr,
        user_id,
        FIRMWARE_ALLOWLIST,
        &ConnectOptions::default(),
        |_| {},
    )
    .await
    .map_err(|e| format!("{} Nothing was sent.", ble_message(&e)))?;
    let r = async {
        let snap = readback::read_snapshot(&mut s)
            .await
            .map_err(|e| ble_message(&e))?
            .ok_or("The charger did not report its status.")?;
        let before = readback::facts_of(&s, &snap.status);
        let identity =
            prime_proto::models::identify_device(None, before.serial.as_deref(), s.advert_name());
        if identity.names_other_than(firmware::MODEL) {
            return Err(NOT_SUPPORTED.to_string());
        }
        if before.serial.as_deref() != Some(typed_serial) {
            return Err(
                "The serial number typed is not this charger's. Nothing was sent.".to_string(),
            );
        }
        let checked = firmware::check(&fw, &before, Policy::APP);
        if !checked.problems.is_empty() {
            return Err(format!(
                "Not installed: {}. Nothing was sent.",
                checked.problems.join("; ")
            ));
        }
        let images: Vec<_> = checked.images.into_iter().map(|c| c.image).collect();
        let cfg = OtaConfig::a2687(s.att_mtu());
        let planned: Duration = ota::plan(&images, &cfg)
            .map_err(|e| format!("{e}. Nothing was sent."))?
            .iter()
            .map(|p| p.min_time)
            .sum();
        let mut t = Transfer::new(images, user_id, readback::now(), cfg)
            .map_err(|e| format!("{e}. Nothing was sent."))?;
        while s
            .recv(Duration::ZERO)
            .await
            .map_err(|e| ble_message(&e))?
            .is_some()
        {}
        progress("Sending the update", Some(0.0), Some(planned));
        let start = Instant::now();
        let outcome = drive::drive(&mut s, &mut t, cancel(), |e, _| {
            if let ota::Event::Acked { next, total, .. } = e {
                let left = update::time_left(start.elapsed(), *next, *total, planned);
                progress(
                    "Sending the update",
                    Some(f64::from(*next) / f64::from((*total).max(1))),
                    Some(left),
                );
            }
        })
        .await
        .map_err(|b| {
            format!(
                "The connection broke at packet {} of {}. {}",
                b.acked,
                b.total,
                update::AFTER_STOP
            )
        })?;
        let p = t.progress();
        match outcome {
            ota::Outcome::Aborted => Err(format!(
                "Cancelled at packet {} of {}. {}",
                p.acked,
                p.total,
                update::AFTER_STOP
            )),
            ota::Outcome::Failed(e) if !p.started => Err(format!(
                "The charger did not start the update: {e}. It is unchanged."
            )),
            ota::Outcome::Failed(e) => {
                Err(format!("The update failed: {e}. {}", update::AFTER_STOP))
            }
            ota::Outcome::Transferred { conditions, .. } => Ok((before, conditions)),
        }
    }
    .await;
    s.close().await;
    let (before, conditions) = r?;

    let reboot = conditions
        .reboot_secs
        .map(|s| Duration::from_secs(u64::from(s).clamp(10, 300)))
        .unwrap_or(DEFAULT_REBOOT);
    progress("Installing: the charger restarts", None, Some(reboot));
    let stopped = |c: &watch::Receiver<bool>| *c.borrow();
    tokio::select! {
        _ = tokio::time::sleep(reboot) => {}
        _ = cancel() => {}
    }
    let mut after = None;
    for attempt in 1..=RECONNECTS {
        if stopped(&cancelled) {
            break;
        }
        progress(
            &format!("Reading the new version (attempt {attempt} of {RECONNECTS})"),
            None,
            None,
        );
        if let Ok(mut s) = Session::establish(
            addr,
            user_id,
            READ_ONLY_ALLOWLIST,
            &ConnectOptions::default(),
            |_| {},
        )
        .await
        {
            let snap = readback::read_snapshot(&mut s).await;
            let facts = snap
                .ok()
                .flatten()
                .map(|snap| readback::facts_of(&s, &snap.status));
            s.close().await;
            if facts.is_some() {
                after = facts;
                break;
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(RECONNECT_PAUSE) => {}
            _ = cancel() => {}
        }
    }
    let was = before.firmware.as_deref().unwrap_or("?");
    match after.and_then(|a| a.firmware) {
        None => Err(
            "The update was sent, but the charger could not be read afterwards. Leave \
                     it plugged in, then open it again to see its version."
                .into(),
        ),
        Some(now) if now != was => Ok(format!(
            "The charger now runs firmware {now} (it had {was}). The update worked."
        )),
        Some(now) => Err(format!(
            "The charger still reports firmware {now}: the update did not take, and the \
             charger kept its firmware."
        )),
    }
}

/// How long status is watched for the new picture after the upload, before
/// and after selecting it.
const PICTURE_CONFIRM_WITHIN: Duration = Duration::from_secs(8);

/// The screen picture upload, on a session of its own with
/// [`PICTURE_ALLOWLIST`]: the picture on screen read first, the upload
/// (prime-ctl's driver), then status read back until `E1` shows the new
/// picture, selecting it if needed. `Ok` only if `E1` shows it.
async fn send_picture(
    addr: prime_ble::Address,
    user_id: &str,
    jpeg: Vec<u8>,
    cancelled: watch::Receiver<bool>,
    send: &(impl Fn(ChargerEvent) + Send + Sync),
) -> Result<String, String> {
    let progress =
        |title: &str, fraction, left| op_progress(send, Op::Picture, title, fraction, left);
    let picture = Picture::new(jpeg).map_err(|e| format!("{e}. Nothing was sent."))?;
    let (id, crc) = (screensaver::default_id(picture.crc()), picture.crc());
    progress("Connecting to the charger", None, None);
    let mut s = Session::establish(
        addr,
        user_id,
        PICTURE_ALLOWLIST,
        &ConnectOptions::default(),
        |_| {},
    )
    .await
    .map_err(|e| format!("{} Nothing was sent.", ble_message(&e)))?;
    let r = async {
        let snap = readback::read_snapshot(&mut s)
            .await
            .map_err(|e| ble_message(&e))?
            .ok_or("The charger did not report its status. Nothing was sent.")?;
        let identity =
            prime_proto::models::identify_device(None, s.info().serial.as_deref(), s.advert_name());
        if identity.names_other_than(firmware::MODEL) {
            return Err(NOT_SUPPORTED.to_string());
        }
        let before = Current::from_tlvs(&snap.tlvs);
        let old_module = s
            .info()
            .module_version
            .as_deref()
            .and_then(prime_update::screensaver::module_older_than_tested)
            == Some(true);
        let cfg = UploadConfig::a2687(s.att_mtu());
        let planned = cfg.min_time(picture.chunks());
        let mut u = Upload::new(picture, id, readback::now(), cfg)
            .map_err(|e| format!("{e}. Nothing was sent."))?;
        while s
            .recv(Duration::ZERO)
            .await
            .map_err(|e| ble_message(&e))?
            .is_some()
        {}
        progress("Sending the picture", Some(0.0), Some(planned));
        let start = Instant::now();
        let mut cancelled = cancelled.clone();
        let cancel = async move {
            let _ = cancelled.wait_for(|c| *c).await;
        };
        let outcome = drive::drive(&mut s, &mut u, cancel, |e, _| {
            if let screensaver::Event::Acked { next, total } = e {
                let left = update::time_left(start.elapsed(), *next, *total, planned);
                progress(
                    "Sending the picture",
                    Some(f64::from(*next) / f64::from((*total).max(1))),
                    Some(left),
                );
            }
        })
        .await
        .map_err(|b| {
            format!(
                "The connection broke at chunk {} of {}. {}",
                b.acked,
                b.total,
                update::PICTURE_AFTER_STOP
            )
        })?;
        let p = u.progress();
        match outcome {
            screensaver::Outcome::Aborted => {
                return Err(format!(
                    "Cancelled at chunk {} of {}. {}",
                    p.acked,
                    p.total,
                    update::PICTURE_AFTER_STOP
                ))
            }
            screensaver::Outcome::Failed(
                e @ (UploadError::Refused { .. } | UploadError::NoReply { .. }),
            ) if p.acked == 0 => {
                return Err(format!(
                    "The upload failed: {e}. No picture data was stored; the charger is unchanged."
                ))
            }
            screensaver::Outcome::Failed(e) => {
                return Err(format!(
                    "The upload failed: {e}. {}",
                    update::PICTURE_AFTER_STOP
                ))
            }
            screensaver::Outcome::Stored { .. } => {}
        }
        progress("Checking the charger's screen", None, None);
        let after = readback::confirm_picture(&mut s, id, crc, PICTURE_CONFIRM_WITHIN, |_| {})
            .await
            .map_err(|e| {
                format!(
                    "The picture was sent, but status could not be read back: {}",
                    ble_message(&e)
                )
            })?;
        Ok((
            prime_update::screensaver::verdict(id, &before, &after),
            old_module,
        ))
    }
    .await;
    s.close().await;
    let (verdict, old_module) = r?;
    update::picture_result(&verdict, old_module)
}

async fn scan_nearby() -> Result<Vec<NearbyCharger>, String> {
    prime_ble::scan::chargers(SCAN_TIME)
        .await
        .map(|found| {
            found
                .into_iter()
                .map(|f| NearbyCharger {
                    mac: f.address.to_string(),
                    model: f.advert().model().map(|m| m.code.to_string()),
                    name: f.name,
                })
                .collect()
        })
        .map_err(|e| ble_message(&e))
}

async fn sign_in(email: &str, password: &str, region: Region) -> Result<AccountSession, String> {
    let openudid: String = {
        use rand::RngCore;
        let mut b = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut b);
        b.iter().map(|x| format!("{x:02x}")).collect()
    };
    let country = region.default_country().to_string();
    let mut client = AnkerClient::new(ClientInfo::new(region, &country, &openudid))
        .map_err(|e| cloud_message(&e))?;
    let (info, _) = client
        .login(email.trim(), password)
        .await
        .map_err(|e| cloud_message(&e))?;
    Ok(AccountSession {
        region,
        country,
        email: info.email.unwrap_or_else(|| email.trim().to_string()),
        user_id: info.user_id,
        auth_token: info.auth_token,
        token_expires_at: info.token_expires_at,
        nick_name: info.nick_name,
        openudid,
    })
}

/// A sentence for the UI from a cloud error.
pub fn cloud_message(e: &anker_cloud::Error) -> String {
    if let Some(api) = e.api() {
        match api.code {
            26108 | 26156 => {
                return "Wrong email or password. If they are right, the account may be in the \
                        other region."
                    .into()
            }
            26050..=26055 => {
                return "Anker asks to verify this sign-in by email. Sign in once in the Anker \
                        app, then try again."
                    .into()
            }
            401 | 403 | 26084 => {
                return "The Anker session has expired. Sign out and sign in again.".into()
            }
            100053 | 429 => return "Too many attempts. Wait a few minutes and try again.".into(),
            _ => {}
        }
    }
    match e {
        anker_cloud::Error::Transport { .. } => {
            "Could not reach Anker's servers. Check the internet connection.".into()
        }
        anker_cloud::Error::Http {
            status: 401 | 403, ..
        } => "The Anker session has expired. Sign out and sign in again.".into(),
        other => format!("Anker's servers answered with an error: {other}"),
    }
}

pub fn ble_message(e: &prime_ble::Error) -> String {
    use prime_ble::Error as E;
    match e {
        E::AdapterOff => "Bluetooth is off. Switch it on in Settings.".into(),
        E::Bluetooth(s) if s.to_lowercase().contains("org.bluez") => {
            "The Bluetooth service is not available.".into()
        }
        _ => {
            let mut s = e.to_string();
            if let Some(c) = s.get(..1) {
                s = c.to_uppercase() + &s[1..];
            }
            if !s.ends_with('.') {
                s.push('.');
            }
            s
        }
    }
}

fn end_reason(e: &prime_ble::Error) -> EndReason {
    if e.is_account_refusal() {
        EndReason::Refused
    } else if e.is_out_of_range() {
        EndReason::OutOfRange
    } else {
        EndReason::Failed(ble_message(e))
    }
}

/// The charger a session talks to, and what it may send it.
#[derive(Clone, Copy)]
struct Link {
    addr: prime_ble::Address,
    /// From [`allowlist_for`] the model's support level.
    allowlist: Allowlist,
    support: SupportLevel,
}

async fn establish(
    link: &Link,
    user_id: &str,
    opts: &ConnectOptions,
    send: &(impl Fn(ChargerEvent) + Send),
) -> Result<Session, prime_ble::Error> {
    Session::establish(link.addr, user_id, link.allowlist, opts, |step| {
        send(ChargerEvent::Progress(step.describe().to_string()))
    })
    .await
}

/// Bind a reset charger to `user_id`: a handshake that tolerates the identity
/// refusal an unbound charger may give, then bind success.
async fn pair(
    link: &Link,
    user_id: &str,
    send: &(impl Fn(ChargerEvent) + Send),
) -> Result<(), prime_ble::Error> {
    let opts = ConnectOptions {
        tolerate_identity_refusal: true,
        ..ConnectOptions::default()
    };
    let mut s = establish(link, user_id, &opts, send).await?;
    let r = s
        .request(
            FUNCTION_TELEMETRY,
            BIND_SUCCESS,
            &requests::bind_success(now_secs(), user_id, BIND_COUNTRY),
            Duration::from_secs(6),
        )
        .await;
    // Let the charger settle before dropping the link.
    let _ = s.recv(Duration::from_secs(2)).await;
    s.close().await;
    r.map(|_| ())
}

/// Ask for a status snapshot and send bind success, as the official app does
/// on connect and when the charger goes quiet.
async fn poll(s: &Session, user_id: &str) -> Result<(), prime_ble::Error> {
    let t = now_secs();
    s.send(
        FUNCTION_TELEMETRY,
        GET_ALL_INFO,
        &requests::get_all_info(StatusBody::Public, t),
    )
    .await?;
    s.send(
        FUNCTION_TELEMETRY,
        BIND_SUCCESS,
        &requests::bind_success(t, user_id, BIND_COUNTRY),
    )
    .await
}

/// "This computer" detection during one session.
struct Detection {
    detector: Detector,
    key: String,
    cmd: mpsc::UnboundedSender<Cmd>,
    /// The load test under way (or the last one).
    run: Option<Run>,
    /// The processor load while a step is on; dropping it stops it.
    load: Option<Load>,
    /// The switch test under way (or the last one).
    switch: Option<switch_test::Run>,
    /// The switch test as last sent to the window.
    switch_shown: Option<SwitchView>,
    /// The last load test's scores, to order the switch test's ports.
    scores: Option<[PortScore; PORT_COUNT]>,
    /// The switch test's offer as last sent to the window.
    offer: Offer,
    /// The charger's status, merged.
    status: Status,
    /// This computer's power source, read with every status (and every
    /// tick while a switch test runs).
    power: PowerState,
    /// The port last shown as this computer's (kept while a new test runs).
    port: Option<usize>,
}

/// Where this computer's power supplies are described.
const POWER_SUPPLY: &str = "/sys/class/power_supply";

/// The write switching `port` on or off.
fn port_switch(port: usize, on: bool) -> Option<Write> {
    Port::new(port).map(|port| Write::PortSwitch { port, on })
}

impl Detection {
    /// `can_write`: the app writes to this charger (the switch test needs
    /// to).
    fn new(setup: DetectSetup, key: String, can_write: bool) -> Self {
        let cached = setup.cache.get(&key).map(|c| ThisComputer {
            port: c.port,
            percent: c.percent,
            steps_risen: c.steps_risen,
            checked_at: c.checked_at,
            confirmed: c.switch_confirmed,
        });
        let mut detector = Detector::new(setup.enabled, cached);
        detector.set_can_write(can_write);
        Detection {
            detector,
            key,
            cmd: setup.cmd,
            run: None,
            load: None,
            switch: None,
            switch_shown: None,
            scores: None,
            offer: Offer::None,
            status: Status::default(),
            power: PowerState::default(),
            port: None,
        }
    }

    fn read_power(&mut self) {
        self.power = this_computer::read_power(Path::new(POWER_SUPPLY));
    }

    /// `attempt`: the attempt number a load test started now would have.
    fn apply(&mut self, a: Action, attempt: u8, send: &impl Fn(ChargerEvent)) {
        let now = std::time::Instant::now();
        match a {
            Action::Nothing => {}
            Action::Show(p) => {
                // Anything else shown ends a load test still running.
                self.load = None;
                if let Some(r) = self.run.as_mut() {
                    if r.cancel(now) {
                        send(ChargerEvent::LoadTest(Box::new(r.view(now))));
                    }
                }
                self.port = p.port().map(|t| t.port);
                match p {
                    Placement::Port(t) => {
                        let _ = self.cmd.send(Cmd::RememberThisComputer {
                            key: self.key.clone(),
                            port: CachedPort {
                                port: t.port,
                                percent: t.percent,
                                steps_risen: t.steps_risen,
                                checked_at: t.checked_at,
                                switch_confirmed: t.confirmed,
                            },
                        });
                    }
                    Placement::OnBattery => {
                        let _ = self.cmd.send(Cmd::ForgetThisComputer {
                            key: self.key.clone(),
                        });
                    }
                    _ => {}
                }
                send(ChargerEvent::ThisComputer(p));
            }
            Action::Test => {
                let run = Run::new(now, attempt);
                send(ChargerEvent::LoadTest(Box::new(run.view(now))));
                self.run = Some(run);
                send(ChargerEvent::ThisComputer(Placement::Checking));
            }
            Action::Switch { order, auto } => {
                self.switch = Some(switch_test::Run::new(order, auto, now));
                self.send_switch(now, send);
                send(ChargerEvent::ThisComputer(Placement::Switching));
            }
        }
        self.update_offer(send);
    }

    /// Send the switch test's view if it changed.
    fn send_switch(&mut self, now: std::time::Instant, send: &impl Fn(ChargerEvent)) {
        if let Some(v) = self.switch.as_ref().map(|r| r.view(now)) {
            if self.switch_shown != Some(v) {
                self.switch_shown = Some(v);
                send(ChargerEvent::SwitchTest(v));
            }
        }
    }

    /// Offer the switch test (or say why it can't run) while no port is
    /// labeled.
    fn update_offer(&mut self, send: &impl Fn(ChargerEvent)) {
        let plan = switch_test::plan(
            &self.status,
            &self.power,
            self.detector.can_write(),
            self.scores.as_ref(),
        );
        let offer = this_computer::switch_offer(self.detector.shown(), self.switching(), plan);
        if offer != self.offer {
            self.offer = offer;
            send(ChargerEvent::SwitchOffer(offer));
        }
    }

    /// A switch test runs (a port may be off, or about to be).
    fn switching(&self) -> bool {
        self.switch.as_ref().is_some_and(|r| r.active())
    }

    /// A port the switch test switched off and hasn't confirmed back on.
    fn port_off(&self) -> Option<usize> {
        self.switch.as_ref().and_then(|r| r.port_off())
    }

    /// Read this computer's power every [`switch_test::SAMPLE`].
    fn watching(&self) -> bool {
        self.switch.as_ref().is_some_and(|r| r.watching())
    }

    /// A status arrived: `new` as it came, `status` merged.
    fn on_status(&mut self, new: &Status, status: &Status, send: &impl Fn(ChargerEvent)) {
        let now = std::time::Instant::now();
        self.status = status.clone();
        if let Some(r) = self.switch.as_mut() {
            r.observe(now, new);
        }
        if !new.ports.iter().any(Option::is_some) {
            return;
        }
        self.read_power();
        if let Some(r) = self.run.as_mut().filter(|r| r.active()) {
            r.push(now, load_test::sample(status));
            send(ChargerEvent::LoadTest(Box::new(r.view(now))));
        }
        let a = self.detector.on_status(status, &self.power, now);
        self.apply(a, 1, send);
    }

    /// Move the load test and the switch test on. `hold`: travel mode is
    /// writing, so no port is switched off yet. Returns a port switch write
    /// to send.
    fn tick(&mut self, hold: bool, send: &impl Fn(ChargerEvent)) -> Option<Write> {
        self.tick_load(send);
        self.tick_switch(hold, send)
    }

    fn tick_load(&mut self, send: &impl Fn(ChargerEvent)) {
        let Some(run) = self.run.as_mut() else {
            return;
        };
        let now = std::time::Instant::now();
        let step = run.tick(now);
        if step.is_some() {
            send(ChargerEvent::LoadTest(Box::new(run.view(now))));
        }
        match step {
            None => {}
            Some(Step::LoadOn) => self.load = Some(Load::start()),
            Some(Step::LoadOff) => self.load = None,
            Some(Step::Finished(outcome)) => {
                self.load = None;
                let scores = run.scores();
                self.scores = Some(scores);
                let next = run.attempt() + 1;
                let a = self
                    .detector
                    .on_result(outcome, &scores, now, u64::from(now_secs()));
                self.apply(a, next, send);
            }
        }
    }

    fn tick_switch(&mut self, hold: bool, send: &impl Fn(ChargerEvent)) -> Option<Write> {
        if !self.switching() {
            return None;
        }
        let now = std::time::Instant::now();
        self.read_power();
        let r = self.switch.as_mut()?;
        if hold {
            r.hold(now);
        }
        let step = r.tick(now, &self.status, &self.power);
        self.send_switch(now, send);
        match step? {
            switch_test::Step::Write { port, on } => port_switch(port, on),
            switch_test::Step::Ended => {
                self.switch_ended(send);
                None
            }
        }
    }

    fn switch_ended(&mut self, send: &impl Fn(ChargerEvent)) {
        let now = std::time::Instant::now();
        self.send_switch(now, send);
        let Some(v) = self.switch.as_ref().map(|r| r.view(now)) else {
            return;
        };
        let a =
            self.detector
                .on_switch_result(&v, &self.status, &self.power, u64::from(now_secs()));
        self.apply(a, 1, send);
    }

    /// Every write switching the port back on failed to send.
    fn restore_failed(&mut self, send: &impl Fn(ChargerEvent)) {
        if let Some(r) = self.switch.as_mut() {
            r.restore_failed();
            self.switch_ended(send);
        }
    }

    /// The user asked for a check now.
    fn check(&mut self, send: &impl Fn(ChargerEvent)) {
        self.read_power();
        let a = self
            .detector
            .check_now(&self.status, &self.power, std::time::Instant::now());
        self.apply(a, 1, send);
    }

    /// The user asked for the switch test.
    fn find(&mut self, send: &impl Fn(ChargerEvent)) {
        self.read_power();
        let plan = switch_test::plan(
            &self.status,
            &self.power,
            self.detector.can_write(),
            self.scores.as_ref(),
        );
        let a = self.detector.find_now(plan, std::time::Instant::now());
        self.apply(a, 1, send);
    }

    /// The user canceled: the load stops at once, and a port the switch
    /// test switched off goes back on (the write returned).
    fn cancel(&mut self, send: &impl Fn(ChargerEvent)) -> Option<Write> {
        self.load = None;
        if self.switching() {
            let now = std::time::Instant::now();
            let step = self.switch.as_mut()?.cancel(now);
            self.send_switch(now, send);
            return match step? {
                switch_test::Step::Write { port, on } => port_switch(port, on),
                switch_test::Step::Ended => {
                    self.switch_ended(send);
                    None
                }
            };
        }
        let a = self.detector.on_cancel();
        self.apply(a, 1, send);
        None
    }

    /// Detection switched on or off; off cancels a switch test (the write
    /// switching its port back on is returned).
    fn set_enabled(&mut self, on: bool, send: &impl Fn(ChargerEvent)) -> Option<Write> {
        let w = if on { None } else { self.cancel(send) };
        let a = self.detector.set_enabled(on);
        self.apply(a, 1, send);
        w
    }

    /// No test starts while the window is hidden.
    fn set_visible(&mut self, visible: bool) {
        self.detector.set_visible(visible);
    }
}

/// Send a port switch write for the switch test. Switching a port back on
/// is tried [`RESTORE_ATTEMPTS`] times before giving up.
async fn send_port_switch(
    s: &Session,
    support: SupportLevel,
    w: &Write,
    written: &mut BTreeMap<u16, Option<&'static str>>,
) -> Result<(), prime_ble::Error> {
    let tries = if matches!(w, Write::PortSwitch { on: true, .. }) {
        RESTORE_ATTEMPTS
    } else {
        1
    };
    let mut r = Ok(());
    for _ in 0..tries {
        r = send_write(s, support, w, written).await;
        if r.is_ok() {
            break;
        }
    }
    r
}

/// How often status is read back while a travel-mode write is unconfirmed.
const TRAVEL_READBACK: Duration = Duration::from_secs(2);

/// Send one setting write, if the app sends it at all ([`app_sends`]). The
/// custom profile's acknowledgement is not reported: the charger answers it
/// with 0x04 even when it applies it, and travel mode reads status instead.
async fn send_write(
    s: &Session,
    support: SupportLevel,
    w: &Write,
    written: &mut BTreeMap<u16, Option<&'static str>>,
) -> Result<(), prime_ble::Error> {
    if !app_sends(support, w) {
        return Ok(());
    }
    let report = (!matches!(w, Write::CustomPower(_))).then(|| w.setting());
    written.insert(w.opcode(), report);
    s.send(FUNCTION_TELEMETRY, w.opcode(), &w.body(now_secs()))
        .await
}

async fn run_session(
    link: Link,
    user_id: String,
    pairing: bool,
    setup: DetectSetup,
    travel_setup: TravelSetup,
    mut rx: mpsc::UnboundedReceiver<SessCmd>,
    send: impl Fn(ChargerEvent) + Send + Sync + 'static,
) {
    if pairing {
        send(ChargerEvent::Pairing);
        if let Err(e) = pair(&link, &user_id, &send).await {
            send(ChargerEvent::Ended(end_reason(&e)));
            return;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    let mut s = match establish(&link, &user_id, &ConnectOptions::default(), &send).await {
        Ok(s) => s,
        Err(e) => {
            send(ChargerEvent::Ended(end_reason(&e)));
            return;
        }
    };
    send(ChargerEvent::Connected {
        serial: s.info().serial.clone(),
    });
    let key = s
        .info()
        .serial
        .clone()
        .unwrap_or_else(|| link.addr.to_string());
    let can_write = link.support == SupportLevel::Supported;
    let mut detection = Detection::new(setup, key.clone(), can_write);
    let saved = store::load_saved_profiles(&travel_setup.dir).remove(&key);
    let mut travel = Controller::new(travel_setup.config, saved);
    let mut travel_shown: Option<TravelView> = None;
    let end = async {
        poll(&s, &user_id).await?;
        let mut status = Status::default();
        let mut last_rx = Instant::now();
        let mut last_poll = Instant::now();
        let mut last_readback = Instant::now();
        // The write last sent per opcode, to name it in its ack (`None`: the
        // ack is not reported, because status decides).
        let mut written: BTreeMap<u16, Option<&'static str>> = BTreeMap::new();
        // Since when the window has been hidden, if it is.
        let mut hidden_since: Option<Instant> = None;
        // Send the switch test's port switch write, if any. If switching a
        // port back on fails every time, the window is told the port is off
        // before the session ends.
        macro_rules! switch_write {
            ($w:expr) => {
                if let Some(w) = $w {
                    if let Err(e) = send_port_switch(&s, link.support, &w, &mut written).await {
                        if matches!(w, Write::PortSwitch { on: true, .. }) {
                            detection.restore_failed(&send);
                        }
                        return Err(e);
                    }
                }
            };
        }
        loop {
            loop {
                match rx.try_recv() {
                    // The switch test owns the port switches while it runs.
                    Ok(SessCmd::Write(Write::PortSwitch { .. })) if detection.switching() => {}
                    Ok(SessCmd::Write(w)) => {
                        send_write(&s, link.support, &w, &mut written).await?;
                    }
                    Ok(SessCmd::Detect(on)) => switch_write!(detection.set_enabled(on, &send)),
                    Ok(SessCmd::Check) => detection.check(&send),
                    Ok(SessCmd::Find) => detection.find(&send),
                    Ok(SessCmd::Cancel) => switch_write!(detection.cancel(&send)),
                    Ok(SessCmd::Travel(c)) => travel.set_config(c),
                    Ok(SessCmd::Hidden(h)) => {
                        hidden_since = h.then(Instant::now);
                        detection.set_visible(!h);
                    }
                    Ok(SessCmd::Close) | Err(mpsc::error::TryRecvError::Disconnected) => {
                        // Never leave a port the switch test switched off.
                        if let Some(p) = detection.port_off() {
                            switch_write!(port_switch(p, true));
                        }
                        return Ok(EndReason::Closed);
                    }
                    Err(mpsc::error::TryRecvError::Empty) => break,
                }
            }
            // No port is switched off while travel mode writes, and travel
            // mode waits while the switch test runs.
            let travel_busy = !travel.phase().settled();
            switch_write!(detection.tick(travel_busy, &send));

            // Travel mode: at most one write at a time, confirmed from status.
            let step = if detection.switching() {
                None
            } else {
                travel.step(&status, detection.port, std::time::Instant::now())
            };
            match step {
                Some(travel::Action::Write(w)) => {
                    send_write(&s, link.support, &w, &mut written).await?;
                    last_readback = Instant::now();
                }
                Some(travel::Action::Persist(p)) => {
                    travel.persisted(store::save_saved_profile(
                        &travel_setup.dir,
                        &key,
                        p.as_ref(),
                    ));
                }
                None => {}
            }
            if let Some(p) = travel.take_restored() {
                send(ChargerEvent::TravelRestored(p.describe()));
            }
            let v = travel.view();
            if travel_shown.as_ref() != Some(&v) {
                send(ChargerEvent::Travel(v.clone()));
                travel_shown = Some(v);
            }
            // With the window hidden, stay connected only while travel mode
            // still has something to write or confirm.
            if let Some(since) = hidden_since {
                if travel.phase().settled() && !detection.switching() {
                    return Ok(EndReason::Closed);
                }
                if since.elapsed() > BACKGROUND_LIMIT {
                    return Ok(EndReason::Lost(
                        "Travel mode could not finish with the charger in time; it tries again \
                         the next time it connects."
                            .into(),
                    ));
                }
            }
            // While a travel write waits for confirmation, read status back
            // every few seconds in case no push carries the fields.
            if matches!(
                travel.phase(),
                travel::Phase::Writing | travel::Phase::Restoring
            ) && last_readback.elapsed() > TRAVEL_READBACK
            {
                last_readback = Instant::now();
                s.send(
                    FUNCTION_TELEMETRY,
                    GET_ALL_INFO,
                    &requests::get_all_info(StatusBody::Public, now_secs()),
                )
                .await?;
            }

            // While a port is off, this computer's power is read every
            // 200 ms.
            let wait = if detection.watching() {
                switch_test::SAMPLE
            } else {
                Duration::from_millis(250)
            };
            match s.recv(wait).await? {
                Some(i) => {
                    last_rx = Instant::now();
                    let acked = i
                        .frame
                        .is_response()
                        .then(|| written.remove(&i.opcode()))
                        .flatten();
                    if let Some(setting) = acked {
                        if let Some(setting) = setting {
                            send(ChargerEvent::WriteAck {
                                setting,
                                ok: i.status.is_some_and(|st| st.is_success()),
                            });
                        }
                        // Read back at once rather than waiting for a push.
                        last_readback = Instant::now();
                        s.send(
                            FUNCTION_TELEMETRY,
                            GET_ALL_INFO,
                            &requests::get_all_info(StatusBody::Public, now_secs()),
                        )
                        .await?;
                    }
                    if let Some(st) = i.a2687_status() {
                        status.merge(&st);
                        send(ChargerEvent::Status(Box::new(status.clone())));
                        detection.on_status(&st, &status, &send);
                    }
                }
                None => {
                    let quiet = last_rx.elapsed();
                    if quiet > LOST_AFTER {
                        return Ok(EndReason::Lost("The charger stopped sending data.".into()));
                    }
                    if quiet > POLL_AFTER && last_poll.elapsed() > POLL_AFTER {
                        last_poll = Instant::now();
                        poll(&s, &user_id).await?;
                    }
                }
            }
        }
    }
    .await;
    s.close().await;
    send(ChargerEvent::Ended(match end {
        Ok(r) => r,
        Err(prime_ble::Error::Disconnected) => {
            EndReason::Lost("The charger closed the connection.".into())
        }
        Err(e) => EndReason::Lost(ble_message(&e)),
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use prime_proto::Frame;

    #[test]
    fn allowlist_is_minimal() {
        let ok = |f: u8, op: u16| {
            ALLOWLIST
                .check(&Frame::request(f, op, vec![1], true))
                .is_ok()
        };
        assert!(ok(FUNCTION_TELEMETRY, GET_ALL_INFO));
        assert!(ok(FUNCTION_TELEMETRY, BIND_SUCCESS));
        for op in [
            SET_BRIGHTNESS,
            SET_SCREEN_OFF_TIME,
            SET_CHARGING_MODE,
            SET_PORT_SWITCH,
            SET_SCREEN_ORIENTATION,
            SET_AUTO_ROTATE,
        ] {
            assert!(ok(FUNCTION_TELEMETRY, op), "{op:04x}");
            assert!(!ok(0x01, op), "{op:04x} with the handshake function");
        }
        // no legacy bind, no reset, no language, port priority, timers,
        // protocol management, OTA or screensaver
        for op in [
            0x0023, 0x0201, 0x0202, 0x0205, 0x0208, 0x0209, 0x020C, 0x020F, 0x0210, 0x021D, 0x0220,
            0x0221, 0x0063, 0x0064, 0x0089, 0x0300,
        ] {
            assert!(!ok(FUNCTION_TELEMETRY, op), "{op:04x}");
            assert!(!ok(0x01, op), "{op:04x}");
        }
        assert_eq!(ALLOWLIST.entries().count(), 15);
    }

    /// The normal, read-only and firmware lists refuse every screensaver
    /// request: only an upload's own session can send one.
    #[test]
    fn other_lists_refuse_screensaver() {
        for list in [&ALLOWLIST, &READ_ONLY_ALLOWLIST, &FIRMWARE_ALLOWLIST] {
            for op in screensaver::REQUESTS {
                for f in [0x01, FUNCTION_TELEMETRY, 0x11] {
                    assert!(
                        list.check(&Frame::request(f, op, vec![1], true)).is_err(),
                        "{op:04x} fn {f:#04x}"
                    );
                }
            }
        }
    }

    /// The picture upload's list holds the handshake, the status read and
    /// the three upload requests, and nothing else: not the unverified
    /// on/off `02 22`, no firmware request, no setting write, no bind.
    #[test]
    fn picture_list_holds_only_the_upload() {
        let l = &PICTURE_ALLOWLIST;
        for op in screensaver::UPLOAD_REQUESTS {
            assert!(allows(l, FUNCTION_TELEMETRY, op), "{op:04x}");
            assert!(!allows(l, 0x01, op), "{op:04x} with the handshake function");
            assert!(!allows(l, 0x11, op), "{op:04x} fn 0x11");
        }
        assert!(allows(l, FUNCTION_TELEMETRY, GET_ALL_INFO));
        for op in [screensaver::SWITCH, BIND_SUCCESS, 0x0201]
            .into_iter()
            .chain(every_write().iter().map(Write::opcode))
            .chain(ota::REQUESTS)
        {
            for f in [0x01, FUNCTION_TELEMETRY, 0x11] {
                assert!(!allows(l, f, op), "{op:04x} fn {f:#04x}");
            }
        }
        assert_eq!(l.entries().count(), 7 + 4);
    }

    fn allows(list: &Allowlist, function: u8, op: u16) -> bool {
        list.check(&Frame::request(function, op, vec![1], true))
            .is_ok()
    }

    /// The firmware update's list holds the handshake, the status read and
    /// the MCU path of the update, and nothing else: no module image, no
    /// setting write, no bind, no screensaver request.
    #[test]
    fn firmware_list_holds_only_the_mcu_update() {
        let l = &FIRMWARE_ALLOWLIST;
        for op in [ota::CHECK_CONDITIONS, ota::MCU_START, ota::MCU_DATA] {
            assert!(allows(l, FUNCTION_TELEMETRY, op), "{op:04x}");
            assert!(!allows(l, 0x01, op), "{op:04x} with the handshake function");
            assert!(!allows(l, 0x11, op), "{op:04x} fn 0x11");
        }
        assert!(allows(l, FUNCTION_TELEMETRY, GET_ALL_INFO));
        for op in [
            ota::MODULE_START,
            ota::MODULE_DATA,
            BIND_SUCCESS,
            0x0201,
            0x008A,
        ]
        .into_iter()
        .chain(every_write().iter().map(Write::opcode))
        .chain(prime_proto::screensaver::REQUESTS)
        {
            for f in [0x01, FUNCTION_TELEMETRY, 0x11] {
                assert!(!allows(l, f, op), "{op:04x} fn {f:#04x}");
            }
        }
        assert_eq!(l.entries().count(), 7 + 4);
    }

    /// The app's normal and read-only lists refuse every firmware-update
    /// request: only the confirmed transfer's own session can send one.
    #[test]
    fn normal_lists_refuse_ota() {
        for list in [&ALLOWLIST, &READ_ONLY_ALLOWLIST] {
            for op in ota::REQUESTS {
                for f in [0x01, FUNCTION_TELEMETRY, 0x11] {
                    assert!(!allows(list, f, op), "{op:04x} fn {f:#04x}");
                }
            }
        }
    }

    const S: SupportLevel = SupportLevel::Supported;

    fn every_write() -> Vec<Write> {
        use prime_proto::requests::Brightness;
        use prime_proto::settings::{ChargingMode, CustomPower, Orientation, Port, ScreenOffTime};
        vec![
            Write::Brightness(Brightness::new(40).unwrap()),
            Write::PortSwitch {
                port: Port::new(2).unwrap(),
                on: false,
            },
            Write::ChargingMode(ChargingMode::Standard),
            Write::ChargingMode(ChargingMode::Intelligent),
            Write::ScreenOff(ScreenOffTime::Min30),
            Write::Orientation(Orientation::Left),
            Write::AutoRotate(true),
            Write::CustomPower(CustomPower::new(2, [45, 20, 0]).unwrap()),
        ]
    }

    /// No write reaches a model that is not `Supported`: `app_sends`
    /// refuses it, the read-only allowlist has no write opcode (nor bind
    /// success), and a detect-only model gets no allowlist at all.
    #[test]
    fn untested_models_get_no_write() {
        for level in [SupportLevel::ReadOnlyUntested, SupportLevel::DetectOnly] {
            for w in every_write() {
                assert!(!app_sends(level, &w), "{level:?} {w:?}");
            }
        }
        assert!(allowlist_for(SupportLevel::DetectOnly).is_none());
        let ro = allowlist_for(SupportLevel::ReadOnlyUntested).unwrap();
        assert_eq!(ro.entries().count(), 8, "handshake + read all info");
        for w in every_write() {
            for f in [0x01, FUNCTION_TELEMETRY, 0x11] {
                let frame = Frame::request(f, w.opcode(), w.body(1), true);
                assert!(ro.check(&frame).is_err(), "{w:?} fn {f:#04x}");
            }
        }
        for op in [BIND_SUCCESS, 0x0201, 0x0220, 0x0221, 0x0063, 0x0064, 0x0089] {
            for f in [0x01, FUNCTION_TELEMETRY] {
                assert!(ro.check(&Frame::request(f, op, vec![1], true)).is_err());
            }
        }
        assert!(ro
            .check(&Frame::request(
                FUNCTION_TELEMETRY,
                GET_ALL_INFO,
                vec![1],
                true
            ))
            .is_ok());
        // Every model in the registry but the A2687 is refused everything.
        for m in prime_proto::models::MODELS {
            let level = support_of(Some(m.code));
            for w in every_write() {
                assert_eq!(app_sends(level, &w), m.code == "A2687", "{} {w:?}", m.code);
            }
        }
    }

    #[test]
    fn only_supported_models_are_connected_to() {
        assert_eq!(connect_refusal(Some("A2687")), None);
        assert_eq!(connect_refusal(Some("a2687")), None);
        for code in ["A2345", "A91B2", "A1340", "A120J", "A25X7", "A1903"] {
            let why = connect_refusal(Some(code)).unwrap();
            assert!(
                why.contains(code) && why.contains("not supported yet"),
                "{why}"
            );
        }
        assert!(connect_refusal(None).unwrap().contains("not recognised"));
        assert!(connect_refusal(Some("A1722"))
            .unwrap()
            .contains("not recognised"));
    }

    #[test]
    fn every_app_write_is_allowed() {
        use prime_proto::requests::Brightness;
        use prime_proto::settings::{ChargingMode, CustomPower, Orientation, Port, ScreenOffTime};
        let writes = [
            Write::Brightness(Brightness::new(40).unwrap()),
            Write::PortSwitch {
                port: Port::new(2).unwrap(),
                on: false,
            },
            Write::ChargingMode(ChargingMode::Standard),
            Write::ScreenOff(ScreenOffTime::Min30),
            Write::Orientation(Orientation::Left),
            Write::AutoRotate(true),
        ];
        for w in writes {
            assert!(app_sends(S, &w));
            let f = Frame::request(FUNCTION_TELEMETRY, w.opcode(), w.body(1), true);
            assert!(ALLOWLIST.check(&f).is_ok(), "{w:?}");
        }
        // Travel mode's custom profile: mode 2 with valid limits only.
        let custom = Write::CustomPower(CustomPower::new(2, [45, 20, 0]).unwrap());
        assert!(app_sends(S, &custom));
        let f = Frame::request(FUNCTION_TELEMETRY, custom.opcode(), custom.body(1), true);
        assert!(ALLOWLIST.check(&f).is_ok());
        let mode4 = Write::CustomPower(CustomPower::new(4, [45, 20, 0]).unwrap());
        assert!(!app_sends(S, &mode4), "4 is not custom mode on the A2687");
        let mut bad = CustomPower::new(2, [45, 20, 0]).unwrap();
        bad.watts = [150, 20, 0];
        assert!(
            !app_sends(S, &Write::CustomPower(bad)),
            "over a port's 140 W"
        );
        bad.watts = [140, 15, 15];
        assert!(
            !app_sends(S, &Write::CustomPower(bad)),
            "over 160 W in total"
        );
    }

    #[test]
    fn ble_messages_read_as_sentences() {
        assert_eq!(
            ble_message(&prime_ble::Error::Disconnected),
            "The charger disconnected."
        );
        assert!(ble_message(&prime_ble::Error::AdapterOff).contains("Settings"));
        let a = prime_ble::parse_address("11:22:33:44:55:66").unwrap();
        assert_eq!(
            end_reason(&prime_ble::Error::NotFound(a)),
            EndReason::OutOfRange
        );
    }
}
