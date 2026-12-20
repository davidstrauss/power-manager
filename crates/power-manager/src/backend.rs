//! The background thread: a tokio runtime doing all Bluetooth, HTTP and
//! keyring work. The UI sends [`Cmd`]s and receives [`Event`]s; nothing here
//! touches GTK.

use crate::airplane::{self, Matcher, UserLists, Watch, WifiAction, WifiScan};
use crate::load_test::{self, Load, Run, RunView, Step};
use crate::model::{
    support_of, AccountDevice, EndReason, IdentityKind, NearbyCharger, ThisComputer,
};
use crate::store::{self, AccountSession, AccountSummary, AppState, CachedPort, TravelCharger};
use crate::this_computer::{self, Action, Detector, Placement, PowerState};
use crate::travel::{self, Controller, TravelConfig, TravelLimits, TravelView};
use anker_cloud::{AnkerClient, ClientInfo, Region};
use prime_ble::allowlist::Entry;
use prime_ble::{Allowlist, ConnectOptions, Session};
use prime_proto::a2687::Status;
use prime_proto::frame::FUNCTION_TELEMETRY;
use prime_proto::models::{Model, SupportLevel};
use prime_proto::opcodes::{
    BIND_SUCCESS, GET_ALL_INFO, SET_AUTO_ROTATE, SET_BRIGHTNESS, SET_CHARGING_MODE,
    SET_PORT_SWITCH, SET_SCREEN_OFF_TIME, SET_SCREEN_ORIENTATION,
};
use prime_proto::requests::{self, StatusBody};
use prime_proto::settings::{CustomPower, Write};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;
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
    /// Run the "this computer" load test now.
    CheckThisComputer,
    /// Stop the running load test.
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
    /// reading and step during it, and when it finishes or is cancelled.
    LoadTest(Box<RunView>),
    /// Where travel mode stands on this charger.
    Travel(TravelView),
    /// Travel mode ended and the user's own setup is back (described).
    TravelRestored(String),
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
    /// Run the load test now.
    Check,
    /// Stop the load test.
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

struct Backend {
    ev: EventTx,
    own: mpsc::UnboundedSender<Cmd>,
    dir: PathBuf,
    state: AppState,
    account: Option<AccountSession>,
    guest: Option<String>,
    session: Option<Running>,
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

    /// Send travel mode's settings to the charger session, if one is open.
    /// With the window hidden and no session, connect to the charger opened
    /// last just long enough to apply them (or put the user's setup back).
    async fn travel_to_session(&mut self) {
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
                let scan = self.session.as_ref().is_none_or(|r| r.task.is_finished());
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
        }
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
    /// This computer's power source, read with every status.
    power: PowerState,
    /// The port last shown as this computer's (kept while a new test runs).
    port: Option<usize>,
}

/// Where this computer's power supplies are described.
const POWER_SUPPLY: &str = "/sys/class/power_supply";

impl Detection {
    fn new(setup: DetectSetup, key: String) -> Self {
        let cached = setup.cache.get(&key).map(|c| ThisComputer {
            port: c.port,
            percent: c.percent,
            steps_risen: c.steps_risen,
            checked_at: c.checked_at,
        });
        Detection {
            detector: Detector::new(setup.enabled, cached),
            key,
            cmd: setup.cmd,
            run: None,
            load: None,
            power: PowerState::default(),
            port: None,
        }
    }

    /// `attempt`: the attempt number a test started now would have.
    fn apply(&mut self, a: Action, attempt: u8, send: &impl Fn(ChargerEvent)) {
        let now = std::time::Instant::now();
        match a {
            Action::Nothing => {}
            Action::Show(p) => {
                // Anything else shown ends a test still running.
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
        }
    }

    fn on_status(&mut self, status: &Status, send: &impl Fn(ChargerEvent)) {
        let now = std::time::Instant::now();
        self.power = this_computer::read_power(Path::new(POWER_SUPPLY));
        if let Some(r) = self.run.as_mut().filter(|r| r.active()) {
            r.push(now, load_test::sample(status));
            send(ChargerEvent::LoadTest(Box::new(r.view(now))));
        }
        let a = self.detector.on_status(status, &self.power, now);
        self.apply(a, 1, send);
    }

    /// Move the load test on: steps on and off, and the result.
    fn tick(&mut self, send: &impl Fn(ChargerEvent)) {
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
                let next = run.attempt() + 1;
                let a = self
                    .detector
                    .on_result(outcome, &scores, now, u64::from(now_secs()));
                self.apply(a, next, send);
            }
        }
    }

    /// The user asked for a test now.
    fn check(&mut self, send: &impl Fn(ChargerEvent)) {
        self.power = this_computer::read_power(Path::new(POWER_SUPPLY));
        let a = self
            .detector
            .check_now(&self.power, std::time::Instant::now());
        self.apply(a, 1, send);
    }

    /// The user cancelled the test: the load stops at once.
    fn cancel(&mut self, send: &impl Fn(ChargerEvent)) {
        self.load = None;
        let a = self.detector.on_cancel();
        self.apply(a, 1, send);
    }

    fn set_enabled(&mut self, on: bool, send: &impl Fn(ChargerEvent)) {
        let a = self.detector.set_enabled(on);
        self.apply(a, 1, send);
    }

    /// No test starts while the window is hidden.
    fn set_visible(&mut self, visible: bool) {
        self.detector.set_visible(visible);
    }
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
    let mut detection = Detection::new(setup, key.clone());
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
        loop {
            loop {
                match rx.try_recv() {
                    Ok(SessCmd::Write(w)) => {
                        send_write(&s, link.support, &w, &mut written).await?;
                    }
                    Ok(SessCmd::Detect(on)) => detection.set_enabled(on, &send),
                    Ok(SessCmd::Check) => detection.check(&send),
                    Ok(SessCmd::Cancel) => detection.cancel(&send),
                    Ok(SessCmd::Travel(c)) => travel.set_config(c),
                    Ok(SessCmd::Hidden(h)) => {
                        hidden_since = h.then(Instant::now);
                        detection.set_visible(!h);
                    }
                    Ok(SessCmd::Close) | Err(mpsc::error::TryRecvError::Disconnected) => {
                        return Ok(EndReason::Closed)
                    }
                    Err(mpsc::error::TryRecvError::Empty) => break,
                }
            }
            detection.tick(&send);

            // Travel mode: at most one write at a time, confirmed from status.
            match travel.step(&status, detection.port, std::time::Instant::now()) {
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
                if travel.phase().settled() {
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

            match s.recv(Duration::from_millis(250)).await? {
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
                        if st.ports.iter().any(Option::is_some) {
                            detection.on_status(&status, &send);
                        }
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

    /// The app sends no screensaver request: the upload stays in prime-ctl
    /// until it has worked on a charger.
    #[test]
    fn allowlist_refuses_screensaver() {
        for op in prime_proto::screensaver::REQUESTS {
            for f in [0x01, FUNCTION_TELEMETRY, 0x11] {
                assert!(
                    ALLOWLIST
                        .check(&Frame::request(f, op, vec![1], true))
                        .is_err(),
                    "{op:04x} fn {f:#04x}"
                );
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
