//! Demo mode: a fake backend with one made-up charger, for trying the app
//! without hardware and for the README screenshots.
//!
//! Started with the hidden `--demo` switch or `POWER_MANAGER_DEMO=1`
//! (`--demo=travel` or `POWER_MANAGER_DEMO=travel` starts with travel mode on
//! over an airplane Wi-Fi; `detect` has the laptop alone on C1, so the
//! "this computer" switch test runs on its own on connecting: C1 switches
//! off, the simulated laptop goes onto battery, and the real switch test
//! confirms C1. In the other scenarios Check Again runs the load test (a
//! phone is on C2), where the laptop's simulated draw rises while the
//! simulated load is on and the real scoring decides, and "Find This
//! Computer's Port" then runs the switch test on C1 and C2).
//! It answers the UI's [`Cmd`]s with [`Event`]s like
//! the real backend, but touches no Bluetooth, keyring, network,
//! NetworkManager or saved settings: every write only changes the fake state
//! in memory.

use crate::airplane::{self, Matcher};
use crate::backend::{ChargerEvent, Cmd, Event, EventTx};
use crate::contact_card::ContactCard;
use crate::load_test::{self, PortScore, Run, Step};
use crate::model::{AccountDevice, EndReason, IdentityKind, NearbyCharger, ThisComputer};
use crate::store::{AccountSummary, AppState};
use crate::switch_test::{self, Offer as SwitchOffer, SwitchView};
use crate::this_computer::{Action, Detector, Placement, PowerState};
use crate::travel::{self, Controller, SavedProfile, TravelLimits, TravelView};
use crate::update::{self, FirmwareEvent, Offer, Op, OpEvent, Readiness};
use prime_proto::a2687::{FirmwareVersion, PortControl, PortReading, Status, PORT_COUNT};
use prime_proto::settings::{Choice, CustomPower, Orientation, ScreenOffTime, Write};
use std::f64::consts::TAU;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// The command-line switch.
pub const SWITCH: &str = "--demo";
/// The environment variable.
pub const ENV: &str = "POWER_MANAGER_DEMO";

/// What the demo starts with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scenario {
    /// At a desk: travel mode off, no Wi-Fi shown.
    Desk,
    /// On a plane: travel mode turned on by an airplane Wi-Fi, 45 W for the
    /// laptop within a 65 W budget, already applied.
    Travel,
    /// At a desk, with the "this computer" load test running from the
    /// start (the laptop on C1 draws more while the simulated load is on).
    Detect,
}

impl Scenario {
    fn parse(s: &str) -> Option<Scenario> {
        match s.trim().to_ascii_lowercase().as_str() {
            "" | "0" | "false" | "no" | "off" => None,
            "travel" => Some(Scenario::Travel),
            "detect" => Some(Scenario::Detect),
            _ => Some(Scenario::Desk),
        }
    }
}

static SCENARIO: OnceLock<Option<Scenario>> = OnceLock::new();

/// Read the switch (taking it out of `args`, which GTK would refuse) and
/// the environment.
pub fn init(args: Vec<String>) -> Vec<String> {
    let (rest, from_args) = split_args(args);
    let from_env = std::env::var(ENV).ok().and_then(|v| Scenario::parse(&v));
    let _ = SCENARIO.set(from_args.or(from_env));
    rest
}

/// Take `--demo` (or `--demo=<scenario>`) out of `args`.
fn split_args(args: Vec<String>) -> (Vec<String>, Option<Scenario>) {
    let mut found = None;
    let rest = args
        .into_iter()
        .filter(|a| {
            let s = match a.strip_prefix(SWITCH) {
                Some("") => Some(Some(Scenario::Desk)),
                Some(v) => v.strip_prefix('=').map(Scenario::parse),
                None => None,
            };
            match s {
                Some(s) => {
                    found = s;
                    false
                }
                None => true,
            }
        })
        .collect();
    (rest, found)
}

/// The demo's scenario, or `None` outside demo mode.
pub fn scenario() -> Option<Scenario> {
    SCENARIO.get().copied().flatten()
}

/// The contact card's made-up details: demo mode never suggests the
/// user's own (every field is already filled, and the window asks for no
/// suggestions in demo mode).
pub fn demo_contact_card() -> ContactCard {
    ContactCard {
        name: Some("Alex Example".into()),
        email: Some("alex@example.com".into()),
        phone: "+1 555 0100".into(),
        ..ContactCard::default()
    }
}

pub const NAME: &str = "Prime Charger (160W)";
pub const SERIAL: &str = "DEMO0000000000000";
/// A locally administered (made-up) Bluetooth address.
pub const MAC: &str = "02:00:00:00:A2:87";
const MODEL: &str = "A2687";
const FIRMWARE: u16 = 1610;
const EMAIL: &str = "demo@example.com";
/// The airplane Wi-Fi of the travel scenario (in the built-in list).
const AIRPLANE_WIFI: &str = "United_Wi-Fi";
/// The user's own stored custom profile (status `AB`): 100/45/15 W.
const USER_PROFILE: [u8; 9] = [4, 0, 0, 100, 45, 15, 0x3B, 0x3B, 0x3B];
/// Readings before the session starts, so the history chart is full.
const BACKFILL: u64 = 599;
const TICK: Duration = Duration::from_secs(1);
/// The port the laptop (this computer) is on.
const LAPTOP: usize = 0;
/// How much more the laptop draws with the processor fully loaded.
const LAPTOP_RISE: f64 = 7.5;
/// How often the switch test is moved on (as the real session reads sysfs).
const FAST_TICK: Duration = Duration::from_millis(200);
/// How long after its port goes off the simulated laptop reports being on
/// battery.
const LAPTOP_DROP: Duration = Duration::from_millis(400);

/// The demo computer's power: on the charger's C1 and charging (named as on
/// a ThinkPad), or on battery.
fn demo_power(plugged: bool) -> PowerState {
    PowerState {
        ac_online: Some(plugged),
        online: if plugged {
            vec!["AC".into(), "ucsi-source-psy-USBC000:002".into()]
        } else {
            Vec::new()
        },
        battery_external: Some(plugged),
        discharging: !plugged,
        battery_percent: Some(76),
    }
}

/// The firmware the fake update offers and installs.
const NEW_FIRMWARE: u16 = 1700;
/// Seconds the fake download takes.
const DOWNLOAD_SECS: u32 = 2;
/// The fake transfer: seconds of sending, packets, and the restart.
const FLASH_SECS: u32 = 20;
const FLASH_PACKETS: u16 = 1639;
/// Seconds the fake picture upload takes.
const PICTURE_SECS: u32 = 8;
const REBOOT_SECS: u32 = 4;

/// The made-up update the demo offers.
fn demo_offer() -> Offer {
    Offer {
        version: FirmwareVersion(NEW_FIRMWARE).to_string(),
        size: Some(1_245_184),
        notes: Some(
            "Improves power sharing between the ports.\nFixes the screen staying on after \
             unplugging."
                .into(),
        ),
    }
}

/// A made-up 3:2 picture for the screen picture screenshot, as a BMP file
/// (24 bits, rows bottom up):
/// a sunset over hills, so that crop and letterbox differ.
pub fn sample_picture() -> Vec<u8> {
    const W: u32 = 360;
    const H: u32 = 240;
    let row = (W * 3).div_ceil(4) * 4;
    let size = 54 + row * H;
    let mut b = Vec::with_capacity(size as usize);
    b.extend_from_slice(b"BM");
    for v in [size, 0, 54, 40] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    b.extend_from_slice(&(W as i32).to_le_bytes());
    b.extend_from_slice(&(H as i32).to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&24u16.to_le_bytes());
    for v in [0u32, row * H, 2835, 2835, 0, 0] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    let mix = |a: f64, c: f64, t: f64| (a + (c - a) * t.clamp(0.0, 1.0)) as u8;
    // Rows are stored bottom up.
    for y in (0..H).rev() {
        let (fy, start) = (f64::from(y), b.len());
        for x in 0..W {
            let fx = f64::from(x);
            let t = fy / f64::from(H);
            let hill = 170.0 + 22.0 * (fx / 55.0).sin() + 10.0 * (fx / 23.0).cos();
            let far = 150.0 + 18.0 * (fx / 80.0 + 1.0).sin();
            let sun = ((fx - 250.0).powi(2) + (fy - 120.0).powi(2)).sqrt();
            let (r, g, bl) = if fy > hill {
                (30, 45, 60)
            } else if fy > far {
                (70, 60, 95)
            } else if sun < 34.0 {
                (255, 236, 170)
            } else {
                let glow = (1.0 - sun / 140.0).max(0.0) * 0.5;
                (
                    mix(f64::from(mix(60.0, 250.0, t * 1.6)), 255.0, glow),
                    mix(f64::from(mix(40.0, 140.0, t * 1.4)), 220.0, glow),
                    mix(120.0, 90.0, t),
                )
            };
            b.extend_from_slice(&[bl, g, r]);
        }
        b.resize(start + row as usize, 0);
    }
    b
}

fn op_event(session: u64, e: OpEvent) -> Event {
    Event::Charger {
        session,
        event: ChargerEvent::Op(e),
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The laptop's port as a load test two minutes ago found it.
fn demo_match() -> ThisComputer {
    ThisComputer {
        port: LAPTOP,
        percent: 96,
        steps_risen: 3,
        checked_at: unix_now().saturating_sub(120),
        confirmed: false,
    }
}

/// Start the demo backend thread.
pub fn spawn(scenario: Scenario) -> (mpsc::UnboundedSender<Cmd>, async_channel::Receiver<Event>) {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (ev_tx, ev_rx) = async_channel::unbounded();
    std::thread::Builder::new()
        .name("demo backend".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .expect("tokio runtime");
            rt.block_on(Demo::new(scenario, ev_tx).run(cmd_rx));
        })
        .expect("demo backend thread");
    (cmd_tx, ev_rx)
}

// -- the simulated load ------------------------------------------------------

/// A smooth, repeatable wobble in -1..=1 (no randomness: the screenshots
/// come out the same every time).
fn wobble(t: f64, period: f64, phase: f64) -> f64 {
    (TAU * t / period + phase).sin()
}

/// The laptop's draw at `t` seconds since the demo started: 45–65 W, with
/// small variation and now and then a busier spell (none in the first 40 s,
/// where the `detect` scenario's load test runs).
fn laptop_w(t: f64) -> f64 {
    let busy = if (0.5..0.62).contains(&(t / 97.0).rem_euclid(1.0)) {
        5.5
    } else {
        0.0
    };
    let w = 53.0
        + 4.0 * wobble(t, 150.0, 0.3)
        + 1.6 * wobble(t, 23.0, 1.0)
        + 0.7 * wobble(t, 7.3, 2.0)
        + busy;
    w.clamp(45.0, 65.0)
}

/// The phone's draw: about 18 W, tapering off as it fills.
fn phone_w(t: f64) -> f64 {
    const TAPER_FROM: f64 = -240.0;
    let base = if t < TAPER_FROM {
        18.4
    } else {
        6.0 + 12.4 * (-(t - TAPER_FROM) / 1200.0).exp()
    };
    base + 0.25 * wobble(t, 13.0, 0.5) + 0.1 * wobble(t, 3.1, 1.5)
}

fn reading(watts: f64, volts: f64) -> PortReading {
    if watts <= 0.0 {
        return PortReading::default();
    }
    PortReading {
        mode: 1,
        millivolts: (volts * 1000.0).round() as u16,
        milliamps: (watts / volts * 1000.0).round() as u16,
        centiwatts: (watts * 100.0).round() as u16,
    }
}

/// The port limits in force: the custom profile while custom mode is on.
fn caps(st: &Status) -> Option<[u8; PORT_COUNT]> {
    let ab = st.custom_profile.as_deref()?;
    let g = prime_proto::a2687::CustomProfileGuess::parse(ab)?;
    (st.charging_mode == Some(CustomPower::MODE)).then_some(g.watts)
}

/// The port readings at `t` for the switches and limits in `st`; `load`
/// (0..=1) is how much of the last second the processor was busy.
fn ports(t: f64, st: &Status, load: f64) -> [Option<PortReading>; PORT_COUNT] {
    let caps = caps(st);
    let want = [
        (
            laptop_w(t) + LAPTOP_RISE * load,
            20.0 + 0.04 * wobble(t, 5.0, 0.0),
        ),
        (phone_w(t), 9.0 + 0.03 * wobble(t, 4.0, 1.0)),
        (0.0, 0.0),
    ];
    std::array::from_fn(|i| {
        let on = st.controls[i].is_none_or(|c| c.on);
        // Cable class 3: nothing plugged in.
        let plugged = st.controls[i].is_none_or(|c| c.cable != 3);
        let (w, v) = want[i];
        let w = match caps.map(|c| c[i]) {
            _ if !on || !plugged => 0.0,
            // A port limited to 0 W is off in custom mode.
            Some(0) => 0.0,
            // Held a little under its limit, as a negotiated PD contract is.
            Some(cap) => w.min(f64::from(cap) - 0.6 - 0.3 * wobble(t, 9.0, 0.0).abs()),
            None => w,
        };
        Some(reading(w, v))
    })
}

fn control(cable: u8) -> PortControl {
    PortControl {
        on: true,
        countdown_running: false,
        countdown_secs: 300,
        remaining_secs: 300,
        cable,
        charging_info: 0,
    }
}

fn profile_bytes(c: &CustomPower) -> Vec<u8> {
    let mut v = vec![4, 1, u8::from(c.auto_exit)];
    v.extend(c.watts);
    v.extend(c.masks);
    v
}

/// The charger's settings at the start.
fn initial_status(scenario: Scenario, limits: TravelLimits) -> Status {
    let mut st = Status {
        firmware: Some(FirmwareVersion(FIRMWARE)),
        brightness: Some(60),
        screen_off: Some(ScreenOffTime::Min5.wire()),
        charging_mode: Some(0),
        orientation: Some(Orientation::Up.wire()),
        auto_rotate: Some(true),
        // C1 and C2 have cables in; C3 has none.
        controls: [Some(control(1)), Some(control(0)), Some(control(3))],
        custom_profile: Some(USER_PROFILE.to_vec()),
        ..Status::default()
    };
    if scenario == Scenario::Detect {
        // The laptop alone on the charger: no phone on C2.
        st.controls[1] = Some(control(3));
    }
    if scenario == Scenario::Travel {
        // Travel mode's limits are already on the charger.
        let watts = travel::allocate(
            limits,
            Some(LAPTOP),
            [true; PORT_COUNT],
            [true, true, false],
        );
        if let Ok(c) = CustomPower::new(CustomPower::MODE, watts) {
            st.charging_mode = Some(c.mode);
            st.custom_profile = Some(profile_bytes(&c));
        }
    }
    st
}

/// Apply a write to the fake charger.
fn apply(st: &mut Status, w: &Write) {
    match *w {
        Write::Brightness(b) => st.brightness = Some(b.percent()),
        Write::PortSwitch { port, on } => {
            if let Some(c) = st.controls[port.index()].as_mut() {
                c.on = on;
            }
        }
        Write::ChargingMode(m) => {
            st.charging_mode = Some(m.wire());
            if let Some(ab) = st.custom_profile.as_mut().filter(|ab| ab.len() > 1) {
                ab[1] = 0;
            }
        }
        Write::ScreenOff(s) => st.screen_off = Some(s.wire()),
        Write::Orientation(o) => st.orientation = Some(o.wire()),
        Write::AutoRotate(on) => st.auto_rotate = Some(on),
        Write::CustomPower(c) => {
            st.charging_mode = Some(c.mode);
            st.custom_profile = Some(profile_bytes(&c));
        }
    }
}

// -- the fake backend --------------------------------------------------------

struct Session {
    id: u64,
    status: Status,
    travel: Controller,
    travel_shown: Option<TravelView>,
    this_computer: Option<ThisComputer>,
    /// The real detector, deciding from the simulated tests.
    detector: Detector,
    run: Option<Run>,
    /// The last load test's scores, to order the switch test's ports.
    scores: Option<[PortScore; PORT_COUNT]>,
    /// The real switch test, against the fake charger and laptop.
    switch: Option<switch_test::Run>,
    switch_shown: Option<SwitchView>,
    offer: SwitchOffer,
    /// Since when the laptop's port has been off.
    laptop_off_since: Option<Instant>,
}

impl Session {
    /// The simulated laptop's power: on battery a moment after its port
    /// goes off.
    fn power(&mut self, now: Instant) -> PowerState {
        let off = self.status.controls[LAPTOP].is_some_and(|c| !c.on);
        if !off {
            self.laptop_off_since = None;
        } else if self.laptop_off_since.is_none() {
            self.laptop_off_since = Some(now);
        }
        let dropped = self
            .laptop_off_since
            .is_some_and(|t| now.duration_since(t) >= LAPTOP_DROP);
        demo_power(!dropped)
    }

    fn switching(&self) -> bool {
        self.switch.as_ref().is_some_and(|r| r.active())
    }
}

/// A simulated firmware update or picture upload, moved on every second.
struct DemoOp {
    op: Op,
    /// The session id of its events, and of the session opened after it.
    session: u64,
    /// Seconds since it started.
    step: u32,
    cancelled: bool,
    /// Packets (firmware) or chunks (picture) to send.
    total: u16,
}

struct Demo {
    ev: EventTx,
    scenario: Scenario,
    started: Instant,
    state: AppState,
    account: Option<AccountSummary>,
    matcher: Matcher,
    wifi: Option<String>,
    session: Option<Session>,
    /// The fake charger's firmware (it changes after the fake update).
    firmware: u16,
    /// Seconds into the fake download, while one runs.
    download: Option<u32>,
    op: Option<DemoOp>,
}

impl Demo {
    fn new(scenario: Scenario, ev: EventTx) -> Self {
        let mut state = AppState {
            contact_card: demo_contact_card(),
            ..AppState::default()
        };
        let mut wifi = None;
        if scenario == Scenario::Travel {
            state.travel.enabled = true;
            state.travel.limits = TravelLimits {
                laptop_w: 45,
                budget_w: 65,
            };
            state.travel.auto_ssid = Some(AIRPLANE_WIFI.into());
            wifi = Some(AIRPLANE_WIFI.to_string());
            // Something to show in the airplane network editor.
            state.airplane.mark("Condor WiFi", true);
            let _ = state.airplane.save(
                None,
                airplane::UserEntry {
                    name: "SkyLounge Guest".into(),
                    auto: false,
                },
            );
            state.airplane.set_builtin_enabled("Panasonic", false);
        }
        Demo {
            ev,
            scenario,
            started: Instant::now(),
            matcher: Matcher::new(&airplane::builtin(), &state.airplane),
            state,
            account: Some(AccountSummary {
                email: EMAIL.into(),
                nick_name: None,
            }),
            wifi,
            session: None,
            firmware: FIRMWARE,
            download: None,
            op: None,
        }
    }

    fn emit(&self, e: Event) {
        let _ = self.ev.try_send(e);
    }

    fn charger(&self, event: ChargerEvent) {
        if let Some(s) = &self.session {
            self.emit(Event::Charger {
                session: s.id,
                event,
            });
        }
    }

    fn state_changed(&self) {
        self.emit(Event::State(self.state.clone()));
    }

    fn airplane_changed(&mut self) {
        self.matcher = Matcher::new(&airplane::builtin(), &self.state.airplane);
        self.state_changed();
        self.show_wifi();
    }

    fn show_wifi(&self) {
        if let Some(ssid) = &self.wifi {
            self.emit(Event::Wifi {
                connected: Some(ssid.clone()),
                kind: self.matcher.find(ssid),
            });
        }
    }

    /// Seconds since the demo started.
    fn t(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    async fn run(mut self, mut rx: mpsc::UnboundedReceiver<Cmd>) {
        let mut next_tick = tokio::time::Instant::now() + TICK;
        let mut next_fast = tokio::time::Instant::now() + FAST_TICK;
        loop {
            let switching = self.session.as_ref().is_some_and(Session::switching);
            let deadline = if switching {
                next_tick.min(next_fast)
            } else {
                next_tick
            };
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                Ok(Some(cmd)) => self.handle(cmd),
                Ok(None) => break,
                Err(_) => {
                    let now = tokio::time::Instant::now();
                    if now >= next_fast {
                        next_fast = now + FAST_TICK;
                        self.tick_switch();
                    }
                    if now >= next_tick {
                        next_tick += TICK;
                        self.tick();
                    }
                }
            }
        }
    }

    fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Restore => {
                self.emit(Event::Restored {
                    account: self.account.clone(),
                    state: self.state.clone(),
                });
                self.show_wifi();
            }
            Cmd::SignIn { email, .. } => {
                let a = AccountSummary {
                    email: email.trim().to_string(),
                    nick_name: None,
                };
                self.account = Some(a.clone());
                self.emit(Event::SignInFinished(Ok(a)));
            }
            Cmd::SignOut => {
                self.account = None;
                if self.session.is_some() && !self.state.guest_enabled {
                    self.end_session();
                }
                self.emit(Event::SignedOut);
            }
            Cmd::EnableGuest => {
                self.state.guest_enabled = true;
                self.state_changed();
                self.emit(Event::GuestEnabled(Ok(())));
            }
            Cmd::Refresh => {
                if self.account.is_some() {
                    self.emit(Event::Devices(Ok(vec![AccountDevice {
                        sn: SERIAL.into(),
                        model: Some(MODEL.into()),
                        name: Some(NAME.into()),
                        firmware: Some(FirmwareVersion(self.firmware).to_string()),
                        mac: Some(MAC.into()),
                    }])));
                }
                self.emit(Event::Nearby(Ok(vec![NearbyCharger {
                    mac: MAC.into(),
                    name: Some(SERIAL.into()),
                    model: Some(MODEL.into()),
                }])));
                self.emit(Event::RefreshFinished);
            }
            Cmd::Connect { .. } | Cmd::Pair { .. } | Cmd::Disconnect if self.op.is_some() => {}
            Cmd::Connect {
                session, identity, ..
            } => {
                let allowed = match identity {
                    IdentityKind::Account => self.account.is_some(),
                    IdentityKind::Guest => true,
                };
                self.start_session(session, allowed);
            }
            Cmd::Pair { session, mac, .. } => {
                self.state
                    .add_paired(&mac, Some(SERIAL.into()), Some(MODEL.into()));
                self.state_changed();
                self.start_session(session, true);
            }
            Cmd::Disconnect => self.end_session(),
            // The switch test owns the port switches while it runs.
            Cmd::Write(Write::PortSwitch { .. })
                if self.session.as_ref().is_some_and(Session::switching) => {}
            Cmd::Write(w) => {
                if let Some(s) = self.session.as_mut() {
                    apply(&mut s.status, &w);
                    let setting = w.setting();
                    self.charger(ChargerEvent::WriteAck { setting, ok: true });
                    self.send_status();
                }
            }
            Cmd::SetDetectThisComputer(on) => {
                self.state.prefs.detect_this_computer = on;
                self.state_changed();
                if let Some(s) = self.session.as_mut() {
                    let a = s.detector.set_enabled(on);
                    self.apply(a, 1);
                    if on {
                        self.check();
                    }
                }
            }
            Cmd::CheckThisComputer => self.check(),
            Cmd::FindThisComputer => {
                if let Some(s) = self.session.as_mut() {
                    let power = s.power(Instant::now());
                    let plan = switch_test::plan(&s.status, &power, true, s.scores.as_ref());
                    let a = s.detector.find_now(plan, Instant::now());
                    self.apply(a, 1);
                }
            }
            Cmd::CancelDetection => {
                if let Some(s) = self.session.as_mut() {
                    if s.switching() {
                        let step = s.switch.as_mut().and_then(|r| r.cancel(Instant::now()));
                        self.switch_step(step);
                    } else {
                        let a = s.detector.on_cancel();
                        self.apply(a, 1);
                    }
                }
            }
            Cmd::ForgetThisComputer { .. } => {}
            Cmd::SetShowHistory(on) => {
                self.state.prefs.show_history = on;
                self.state_changed();
            }
            Cmd::SetContactCard(card) => {
                self.state.contact_card = card;
                self.state_changed();
            }
            Cmd::SetTravel { enabled, limits } => {
                let t = &mut self.state.travel;
                t.enabled = enabled;
                t.limits = limits;
                if !enabled {
                    t.auto_ssid = None;
                }
                self.state_changed();
                let config = self.state.travel.config();
                if let Some(s) = self.session.as_mut() {
                    s.travel.set_config(config);
                }
                self.step_travel();
            }
            Cmd::Wifi(_) => {}
            Cmd::MarkAirplane { ssid, on } => {
                self.state.airplane.mark(&ssid, on);
                self.airplane_changed();
            }
            Cmd::SetAirplaneNetworks(lists) => {
                self.state.airplane = lists;
                self.airplane_changed();
            }
            Cmd::RememberThisComputer { .. } => {}
            // The demo never runs hidden (the window does not hide in demo
            // mode) and asks no portal.
            Cmd::SetHidden(_) | Cmd::BackgroundAnswered { .. } => {}
            Cmd::SetRunInBackground(on) => {
                self.state.prefs.run_in_background = on;
                self.state_changed();
                if on {
                    self.emit(Event::Background(Ok(())));
                }
            }
            Cmd::CheckFirmware { .. } => {
                let r = match (&self.account, self.firmware < NEW_FIRMWARE) {
                    (None, _) => Err(update::GUEST_CHECK.into()),
                    (Some(_), true) => Ok(Some(demo_offer())),
                    (Some(_), false) => Ok(None),
                };
                self.emit(Event::Firmware(FirmwareEvent::Checked(r)));
            }
            Cmd::DownloadFirmware { .. } => self.download = Some(0),
            Cmd::InstallFirmware {
                session,
                typed_serial,
            } => {
                if self.op.is_some() {
                    return;
                }
                if typed_serial.trim() != SERIAL {
                    self.emit(op_event(
                        session,
                        OpEvent::Finished {
                            op: Op::Firmware,
                            ok: false,
                            message: "The serial number typed is not this charger's. Nothing \
                                      was sent."
                                .into(),
                        },
                    ));
                    return;
                }
                self.start_op(Op::Firmware, session, FLASH_PACKETS);
            }
            Cmd::UploadPicture { session, jpeg } => {
                if self.op.is_some() {
                    return;
                }
                let chunks = prime_proto::screensaver::chunk_count(jpeg.len());
                self.start_op(Op::Picture, session, chunks.max(1) as u16);
            }
            Cmd::CancelTransfer => {
                if let Some(o) = self.op.as_mut() {
                    o.cancelled = true;
                }
            }
            Cmd::FirmwareFound { .. } | Cmd::FirmwareDownloaded { .. } | Cmd::OpFinished { .. } => {
            }
        }
    }

    /// Start a simulated operation: the charger page's session ends, as in
    /// the real backend, and comes back when it is over.
    fn start_op(&mut self, op: Op, session: u64, total: u16) {
        self.end_session();
        self.op = Some(DemoOp {
            op,
            session,
            step: 0,
            cancelled: false,
            total,
        });
    }

    /// One second of the fake download and of the fake operation.
    fn tick_op(&mut self) {
        if let Some(t) = self.download.as_mut() {
            *t += 1;
            let t = *t;
            let total = demo_offer().size.unwrap_or(0);
            if t <= DOWNLOAD_SECS {
                self.emit(Event::Firmware(FirmwareEvent::Downloading {
                    received: total * u64::from(t) / u64::from(DOWNLOAD_SECS),
                    total: Some(total),
                }));
            } else {
                self.download = None;
                self.emit(Event::Firmware(FirmwareEvent::Downloaded(Ok(
                    Readiness::default(),
                ))));
            }
        }
        let Some(o) = self.op.as_mut() else { return };
        let (session, op, step, cancelled, total) = (o.session, o.op, o.step, o.cancelled, o.total);
        o.step += 1;
        let sending = match op {
            Op::Firmware => FLASH_SECS,
            Op::Picture => PICTURE_SECS,
        };
        let progress = |title: &str, fraction: Option<f64>, left: Option<u32>| {
            op_event(
                session,
                OpEvent::Progress {
                    op,
                    title: title.into(),
                    fraction,
                    left: left.map(|s| Duration::from_secs(u64::from(s))),
                },
            )
        };
        let sent = |s: u32| u32::from(total) * s.min(sending) / sending;
        let finished =
            |ok: bool, message: String| op_event(session, OpEvent::Finished { op, ok, message });
        let event = match step {
            _ if cancelled => {
                let what = match op {
                    Op::Firmware => update::AFTER_STOP,
                    Op::Picture => update::PICTURE_AFTER_STOP,
                };
                Some(finished(
                    false,
                    format!(
                        "Cancelled at {} of {total}. {what}",
                        sent(step.saturating_sub(1))
                    ),
                ))
            }
            0 => Some(progress("Connecting to the charger", None, None)),
            s if s <= sending => Some(progress(
                match op {
                    Op::Firmware => "Sending the update",
                    Op::Picture => "Sending the picture",
                },
                Some(f64::from(sent(s)) / f64::from(total)),
                Some(sending - s + 1),
            )),
            s if op == Op::Picture && s == sending + 1 => {
                Some(progress("Checking the charger's screen", None, None))
            }
            s if op == Op::Firmware && s <= sending + REBOOT_SECS => Some(progress(
                "Installing: the charger restarts",
                None,
                Some(sending + REBOOT_SECS - s),
            )),
            _ => {
                let message = match op {
                    Op::Firmware => {
                        let was = FirmwareVersion(self.firmware).to_string();
                        self.firmware = NEW_FIRMWARE;
                        format!(
                            "The charger now runs firmware {} (it had {was}). The update worked.",
                            FirmwareVersion(NEW_FIRMWARE)
                        )
                    }
                    Op::Picture => {
                        update::picture_result(&prime_update::screensaver::Verdict::Shows, false)
                            .unwrap_or_default()
                    }
                };
                Some(finished(true, message))
            }
        };
        let done = matches!(
            &event,
            Some(Event::Charger {
                event: ChargerEvent::Op(OpEvent::Finished { .. }),
                ..
            })
        );
        if let Some(e) = event {
            self.emit(e);
        }
        if done {
            self.op = None;
            self.start_session(session, true);
        }
    }

    fn start_session(&mut self, id: u64, allowed: bool) {
        self.end_session();
        if !allowed {
            let _ = self.ev.try_send(Event::Charger {
                session: id,
                event: ChargerEvent::Ended(EndReason::Failed(
                    "Sign in, or use the app without an account, first.".into(),
                )),
            });
            return;
        }
        let config = self.state.travel.config();
        let mut status = initial_status(self.scenario, config.limits);
        status.firmware = Some(FirmwareVersion(self.firmware));
        status.ports = ports(self.t(), &status, 0.0);
        // In the travel scenario the user's own setup was saved when travel
        // mode first applied its limits.
        let saved = (self.scenario == Scenario::Travel).then(|| SavedProfile {
            mode: 0,
            ab: USER_PROFILE.to_vec(),
        });
        let detect = self.state.prefs.detect_this_computer;
        let placement = match (detect, self.scenario) {
            (false, _) => Placement::Off,
            (true, Scenario::Detect) => Placement::Unknown,
            (true, _) => Placement::Port(demo_match()),
        };
        let this_computer = placement.port();
        self.session = Some(Session {
            id,
            status,
            travel: Controller::new(config, saved),
            travel_shown: None,
            this_computer,
            detector: Detector::new(detect, this_computer),
            run: None,
            scores: None,
            switch: None,
            switch_shown: None,
            offer: SwitchOffer::None,
            laptop_off_since: None,
        });
        self.charger(ChargerEvent::Progress("Connecting…".into()));
        self.charger(ChargerEvent::Connected {
            serial: Some(SERIAL.into()),
        });
        self.backfill();
        self.charger(ChargerEvent::ThisComputer(placement));
        if detect && self.scenario == Scenario::Detect {
            self.check();
        }
        self.tick();
    }

    /// Check which port is this computer's, as Check Again does.
    fn check(&mut self) {
        if let Some(s) = self.session.as_mut() {
            let now = Instant::now();
            let power = s.power(now);
            let a = s.detector.check_now(&s.status, &power, now);
            self.apply(a, 1);
        }
    }

    /// Move the switch test on (every [`FAST_TICK`] while it runs).
    fn tick_switch(&mut self) {
        let now = Instant::now();
        let Some(s) = self.session.as_mut() else {
            return;
        };
        let power = s.power(now);
        let Some(r) = s.switch.as_mut().filter(|r| r.active()) else {
            return;
        };
        let step = r.tick(now, &s.status, &power);
        self.switch_step(step);
    }

    /// Carry out a switch test step on the fake charger, as the real
    /// session does over Bluetooth.
    fn switch_step(&mut self, step: Option<switch_test::Step>) {
        let now = Instant::now();
        let t = self.t();
        let Some(s) = self.session.as_mut() else {
            return;
        };
        let mut events = Vec::new();
        let mut ended = false;
        match step {
            Some(switch_test::Step::Write { port, on }) => {
                if let Some(p) = prime_proto::settings::Port::new(port) {
                    apply(&mut s.status, &Write::PortSwitch { port: p, on });
                }
                // The fake charger reports the switch and the port's power
                // at once.
                let mut report = Status::default();
                report.controls[port] = s.status.controls[port];
                if let Some(r) = s.switch.as_mut() {
                    r.observe(now, &report);
                }
                s.status.ports = ports(t, &s.status, 0.0);
                events.push(ChargerEvent::Status(Box::new(s.status.clone())));
            }
            Some(switch_test::Step::Ended) => ended = true,
            None => {}
        }
        if let Some(v) = s.switch.as_ref().map(|r| r.view(now)) {
            if s.switch_shown != Some(v) {
                s.switch_shown = Some(v);
                events.push(ChargerEvent::SwitchTest(v));
            }
        }
        let action = match s.switch_shown.filter(|_| ended) {
            Some(v) => {
                let power = s.power(now);
                Some(
                    s.detector
                        .on_switch_result(&v, &s.status, &power, unix_now()),
                )
            }
            None => None,
        };
        for e in events {
            self.charger(e);
        }
        if let Some(a) = action {
            self.apply(a, 1);
        }
    }

    /// Offer the switch test while no port is labeled, as the real
    /// session does.
    fn update_offer(&mut self) {
        let Some(s) = self.session.as_mut() else {
            return;
        };
        let power = s.power(Instant::now());
        let plan = switch_test::plan(&s.status, &power, true, s.scores.as_ref());
        let offer = crate::this_computer::switch_offer(s.detector.shown(), s.switching(), plan);
        if offer != s.offer {
            s.offer = offer;
            self.charger(ChargerEvent::SwitchOffer(offer));
        }
    }

    /// Act on what the detector decided, as the real session does.
    /// `attempt`: the attempt number a test started now would have.
    fn apply(&mut self, a: Action, attempt: u8) {
        let Some(s) = self.session.as_mut() else {
            return;
        };
        let now = Instant::now();
        let mut events = Vec::new();
        match a {
            Action::Nothing => {}
            Action::Show(p) => {
                if let Some(r) = s.run.as_mut() {
                    if r.cancel(now) {
                        events.push(ChargerEvent::LoadTest(Box::new(r.view(now))));
                    }
                }
                s.this_computer = p.port();
                events.push(ChargerEvent::ThisComputer(p));
            }
            Action::Test => {
                let run = Run::new(now, attempt);
                events.push(ChargerEvent::LoadTest(Box::new(run.view(now))));
                events.push(ChargerEvent::ThisComputer(Placement::Checking));
                s.run = Some(run);
            }
            Action::Switch { order, auto } => {
                let run = switch_test::Run::new(order, auto, now);
                let v = run.view(now);
                s.switch = Some(run);
                s.switch_shown = Some(v);
                events.push(ChargerEvent::SwitchTest(v));
                events.push(ChargerEvent::ThisComputer(Placement::Switching));
            }
        }
        for e in events {
            self.charger(e);
        }
        self.update_offer();
        self.step_travel();
    }

    fn end_session(&mut self) {
        if self.session.is_some() {
            self.charger(ChargerEvent::Ended(EndReason::Closed));
            self.session = None;
        }
    }

    /// Readings for the ten minutes before the session.
    fn backfill(&self) {
        let Some(s) = &self.session else { return };
        let now = self.t();
        let readings = (1..=BACKFILL)
            .rev()
            .map(|age| {
                let mut st = s.status.clone();
                st.ports = ports(now - age as f64, &st, 0.0);
                (Duration::from_secs(age), Box::new(st))
            })
            .collect();
        self.charger(ChargerEvent::Backfill(readings));
    }

    fn send_status(&self) {
        if let Some(s) = &self.session {
            self.charger(ChargerEvent::Status(Box::new(s.status.clone())));
        }
    }

    /// One second passed: the load test's next step, new readings, and
    /// travel mode's next step.
    fn tick(&mut self) {
        self.tick_op();
        let t = self.t();
        let now = Instant::now();
        let Some(s) = self.session.as_mut() else {
            return;
        };
        let mut events = Vec::new();
        let mut finished = None;
        let mut load = 0.0;
        if let Some(r) = s.run.as_mut() {
            let step = r.tick(now);
            if let Some(Step::Finished(o)) = step {
                finished = Some((o, r.scores(), r.attempt() + 1));
            }
            // The laptop's draw follows the simulated load, as the
            // charger's reading over the last second would.
            load = load_test::load_share(r.intervals(), r.secs(now));
        }
        s.status.ports = ports(t, &s.status, load);
        s.status.device_time = Some(t as u32);
        if let Some(r) = s.run.as_mut().filter(|r| r.active()) {
            r.push(now, load_test::sample(&s.status));
        }
        if let Some(r) = s.run.as_ref().filter(|r| r.active() || finished.is_some()) {
            events.push(ChargerEvent::LoadTest(Box::new(r.view(now))));
        }
        if let Some((_, scores, _)) = finished {
            s.scores = Some(scores);
        }
        let action = finished
            .map(|(o, scores, next)| (s.detector.on_result(o, &scores, now, unix_now()), next));
        self.send_status();
        for e in events {
            self.charger(e);
        }
        match action {
            Some((a, next)) => self.apply(a, next),
            None => self.step_travel(),
        }
    }

    fn step_travel(&mut self) {
        let Some(s) = self.session.as_mut() else {
            return;
        };
        // Travel mode waits while the switch test owns the port switches.
        if s.switching() {
            return;
        }
        let laptop = s.this_computer.map(|t| t.port);
        let mut events = Vec::new();
        match s.travel.step(&s.status, laptop, Instant::now()) {
            Some(travel::Action::Write(w)) => apply(&mut s.status, &w),
            Some(travel::Action::Persist(_)) => s.travel.persisted(Ok(())),
            None => {}
        }
        if let Some(p) = s.travel.take_restored() {
            events.push(ChargerEvent::TravelRestored(p.describe()));
        }
        let v = s.travel.view();
        if s.travel_shown.as_ref() != Some(&v) {
            s.travel_shown = Some(v.clone());
            events.push(ChargerEvent::Travel(v));
        }
        for e in events {
            self.charger(e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_and_scenarios() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(Scenario::parse("1"), Some(Scenario::Desk));
        assert_eq!(Scenario::parse("travel"), Some(Scenario::Travel));
        assert_eq!(Scenario::parse("0"), None);
        assert_eq!(Scenario::parse(""), None);
        assert_eq!(
            split_args(args(&["app", "--demo", "--x"])),
            (args(&["app", "--x"]), Some(Scenario::Desk))
        );
        assert_eq!(
            split_args(args(&["app", "--demo=travel"])),
            (args(&["app"]), Some(Scenario::Travel))
        );
        assert_eq!(
            split_args(args(&["app", "--demonstrate"])),
            (args(&["app", "--demonstrate"]), None)
        );
    }

    #[test]
    fn load_stays_plausible() {
        let st = initial_status(Scenario::Desk, TravelLimits::default());
        for t in -600..1200 {
            let t = f64::from(t);
            let l = laptop_w(t);
            assert!((45.0..=65.0).contains(&l), "{t}: laptop {l}");
            let p = phone_w(t);
            assert!((5.0..=19.0).contains(&p), "{t}: phone {p}");
            let r = ports(t, &st, 0.0);
            assert!(r[0].unwrap().active() && r[1].unwrap().active());
            assert!(!r[2].unwrap().active(), "C3 is idle");
        }
        assert!(phone_w(0.0) < phone_w(-300.0), "the phone tapers");
        assert_eq!(Scenario::parse("detect"), Some(Scenario::Detect));
    }

    /// The simulated load test, ticked at 1 Hz as the demo does, finds the
    /// laptop on C1 with the real scoring, and nothing else.
    #[test]
    fn simulated_load_test_finds_the_laptop() {
        let st = initial_status(Scenario::Desk, TravelLimits::default());
        let t0 = Instant::now();
        let mut r = Run::new(t0, 1);
        let mut outcome = None;
        for i in 0..30u32 {
            let now = t0 + Duration::from_secs(u64::from(i)) + Duration::from_millis(3);
            if let Some(Step::Finished(o)) = r.tick(now) {
                outcome = Some(o);
                break;
            }
            let load = load_test::load_share(r.intervals(), r.secs(now));
            let mut s = st.clone();
            s.ports = ports(0.5 + f64::from(i), &s, load);
            r.push(now, load_test::sample(&s));
        }
        assert_eq!(outcome, Some(load_test::Outcome::Port(LAPTOP)));
        let scores = r.scores();
        assert!(scores[LAPTOP].percent() >= 90, "{:?}", scores[LAPTOP]);
        assert!(scores[1].percent() < 20, "{:?}", scores[1]);
        assert!(scores[2].idle);
    }

    /// The `detect` scenario: the laptop alone on C1, so the switch test
    /// runs on its own, and the simulated laptop going onto battery
    /// confirms C1.
    #[test]
    fn detect_scenario_confirms_c1() {
        let mut st = initial_status(Scenario::Detect, TravelLimits::default());
        st.ports = ports(0.0, &st, 0.0);
        let plan = switch_test::plan(&st, &demo_power(true), true, None);
        let switch_test::Plan::Auto(order) = plan else {
            panic!("{plan:?}")
        };
        assert_eq!(order.ports(), &[LAPTOP]);
        let t0 = Instant::now();
        let mut r = switch_test::Run::new(order, true, t0);
        let mut off_since: Option<Instant> = None;
        for i in 0..100u32 {
            let now = t0 + FAST_TICK * i;
            let dropped = off_since.is_some_and(|t| now.duration_since(t) >= LAPTOP_DROP);
            match r.tick(now, &st, &demo_power(!dropped)) {
                Some(switch_test::Step::Write { port, on }) => {
                    let p = prime_proto::settings::Port::new(port).unwrap();
                    apply(&mut st, &Write::PortSwitch { port: p, on });
                    st.ports = ports(0.0, &st, 0.0);
                    let mut report = Status::default();
                    report.controls[port] = st.controls[port];
                    r.observe(now, &report);
                    off_since = (!on).then_some(now);
                }
                Some(switch_test::Step::Ended) => break,
                None => {}
            }
        }
        let v = r.view(t0);
        assert_eq!(v.matched(), Some(LAPTOP), "{v:?}");
        assert!(st.controls[LAPTOP].unwrap().on, "back on");
        // The desk scenario has a phone on C2 too: ask first.
        let mut desk = initial_status(Scenario::Desk, TravelLimits::default());
        desk.ports = ports(0.0, &desk, 0.0);
        assert!(matches!(
            switch_test::plan(&desk, &demo_power(true), true, None),
            switch_test::Plan::Ask(_)
        ));
    }

    #[test]
    fn travel_limits_hold_the_load() {
        let limits = TravelLimits {
            laptop_w: 45,
            budget_w: 65,
        };
        let st = initial_status(Scenario::Travel, limits);
        assert_eq!(caps(&st), Some([45, 20, 0]));
        for t in 0..600 {
            let r = ports(f64::from(t), &st, 1.0);
            let total: f64 = r.iter().flatten().map(PortReading::watts).sum();
            assert!(r[0].unwrap().watts() < 45.0);
            assert!(total <= 65.0, "{t}: {total}");
        }
        // The real controller sees its limits as applied at once.
        let mut c = Controller::new(
            travel::TravelConfig {
                enabled: true,
                limits,
            },
            Some(SavedProfile {
                mode: 0,
                ab: USER_PROFILE.to_vec(),
            }),
        );
        let mut st = st;
        st.ports = ports(0.0, &st, 0.0);
        assert_eq!(c.step(&st, Some(LAPTOP), Instant::now()), None);
        assert_eq!(*c.phase(), travel::Phase::Applied);
    }

    #[test]
    fn writes_change_the_fake_charger() {
        let mut st = initial_status(Scenario::Desk, TravelLimits::default());
        let port = prime_proto::settings::Port::new(1).unwrap();
        apply(&mut st, &Write::PortSwitch { port, on: false });
        assert!(!st.controls[1].unwrap().on);
        assert!(!ports(0.0, &st, 0.0)[1].unwrap().active());
        apply(&mut st, &Write::AutoRotate(false));
        assert_eq!(st.auto_rotate, Some(false));
        let c = CustomPower::new(CustomPower::MODE, [30, 15, 0]).unwrap();
        apply(&mut st, &Write::CustomPower(c));
        assert_eq!(caps(&st), Some([30, 15, 0]));
    }
}
