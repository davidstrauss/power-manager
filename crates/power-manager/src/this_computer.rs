//! Which charger port powers this computer.
//!
//! Nothing is assumed. First, is this computer on external power at all
//! ([`read_power`]: a mains or USB supply online, or a battery charging, not
//! charging or full)? On battery it is not on this charger: no port is shown,
//! no load test runs, and the port remembered for this charger is dropped.
//! On external power it may still be on another charger, so a port is
//! labelled only from a test:
//!
//! * the **switch test** ([`crate::switch_test`]), the primary one: a port
//!   switched off for about a second, and this computer seen going onto
//!   battery. It confirms a port outright. With one port supplying power it
//!   runs on its own after a notice; with several, only when the user asks.
//!   Never without a battery, under [`LOW_BATTERY`] %, or when sysfs can't
//!   show the drop.
//! * the **load test** ([`crate::load_test`]), the secondary one: it
//!   labels a port only when one rose and fell with every load step, at
//!   [`LABEL_AT`] confidence or more. It runs when the switch test may not
//!   run on its own, and ranks the ports for it.
//!
//! The power source is read with every status (1 Hz), so unplugging and
//! plugging back in is noticed within a second and checked again.
//!
//! [`Detector`] is pure and takes time as an argument.

use crate::load_test::{self, Outcome, PortScore, LABEL_AT, STEPS};
use crate::model::ThisComputer;
#[cfg(test)]
use crate::switch_test::Offer;
use crate::switch_test::{
    self, Outcome as SwitchOutcome, Plan, PortOrder, Refusal, Stage as SwitchStage, SwitchView,
};
use prime_proto::a2687::{Status, PORT_COUNT, PORT_NAMES};
use std::path::Path;
use std::time::{Duration, Instant};

/// At most one automatic test per this long (a retry and a test the user
/// asks for excepted).
pub const MIN_TEST_INTERVAL: Duration = Duration::from_secs(180);
/// Below this battery percentage, no automatic test.
pub const LOW_BATTERY: u8 = 20;
/// Under this, a best match is not worth naming.
const WORTH_NAMING: u8 = 10;

/// This computer's power state from sysfs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PowerState {
    /// `Some(true)` when any mains or USB supply reports `online=1`;
    /// `None` when there is no such supply.
    pub ac_online: Option<bool>,
    /// The supplies reporting `online=1`, by name (`AC`,
    /// `ucsi-source-psy-USBC000:002`): the switch test watches each.
    pub online: Vec<String>,
    /// `Some(true)` when a present system battery reports `Charging`, `Not
    /// charging` (held at its charge limit) or `Full`; `Some(false)` when
    /// it reports anything else; `None` without a battery.
    pub battery_external: Option<bool>,
    /// A present system battery reports `Discharging`.
    pub discharging: bool,
    /// Lowest battery capacity in percent, when there is a battery.
    pub battery_percent: Option<u8>,
}

impl PowerState {
    /// On external power: some supply is online, or a battery says it is
    /// charging, held (not charging) or full.
    pub fn on_external(&self) -> bool {
        self.ac_online == Some(true) || self.battery_external == Some(true)
    }

    /// sysfs says anything about the power source: some supply reports
    /// `online`, or a battery reports its status.
    pub fn known(&self) -> bool {
        self.ac_online.is_some() || self.battery_external.is_some()
    }

    /// Possibly on external power: on it, or nothing is known (so the load
    /// test may run, but never the switch test).
    pub fn maybe_external(&self) -> bool {
        self.on_external() || !self.known()
    }

    /// An automatic test is allowed: possibly on external power, and the
    /// battery is not low.
    pub fn test_allowed(&self) -> bool {
        self.maybe_external() && self.battery_percent.is_none_or(|b| b >= LOW_BATTERY)
    }
}

fn read_trim(p: &Path) -> Option<String> {
    std::fs::read_to_string(p)
        .ok()
        .map(|s| s.trim().to_string())
}

/// Read `dir` (normally `/sys/class/power_supply`, which the Flatpak
/// sandbox can read without extra permissions).
///
/// On some laptops (the ThinkPad T16, for one) the UCSI supply reports a
/// fixed 5 V / 3 A whatever is negotiated, and the battery's `power_now`
/// reads 0 when full, so only `online`, `status`, `present` and `capacity`
/// are used. On the T16 on a USB-C charger, `AC/online`, the port's own
/// `ucsi-source-psy-USBC000:00N/online` and the battery's `Discharging` all
/// change within a second or two of unplugging.
pub fn read_power(dir: &Path) -> PowerState {
    let mut s = PowerState::default();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return s;
    };
    let mut entries: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        let kind = read_trim(&p.join("type"));
        match kind.as_deref() {
            // Mains, USB, and the USB_C / USB_PD kinds some drivers report.
            Some(k) if k == "Mains" || k.starts_with("USB") => {
                if let Some(o) = read_trim(&p.join("online")) {
                    let on = o == "1";
                    s.ac_online = Some(s.ac_online.unwrap_or(false) || on);
                    if on {
                        if let Some(name) = p.file_name() {
                            s.online.push(name.to_string_lossy().into_owned());
                        }
                    }
                }
            }
            Some("Battery") => {
                // Peripheral batteries (mice, headsets) say scope=Device; an
                // empty bay says present=0.
                if read_trim(&p.join("scope")).as_deref() == Some("Device")
                    || read_trim(&p.join("present")).as_deref() == Some("0")
                {
                    continue;
                }
                let status = read_trim(&p.join("status"));
                let external = matches!(
                    status.as_deref(),
                    Some("Charging" | "Not charging" | "Full")
                );
                s.battery_external = Some(s.battery_external.unwrap_or(false) || external);
                s.discharging |= status.as_deref() == Some("Discharging");
                if let Some(c) = read_trim(&p.join("capacity")).and_then(|c| c.parse::<u8>().ok()) {
                    s.battery_percent = Some(s.battery_percent.map_or(c, |b| b.min(c)));
                }
            }
            _ => {}
        }
    }
    s
}

/// Why no port is labelled although this computer is on external power.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Miss {
    /// No port changed with the load.
    NoChange,
    /// The best port scored under the threshold.
    Weak { port: usize, percent: u8 },
    /// Two ports changed with the load.
    Several(usize, usize),
    /// The user cancelled the test.
    Cancelled,
    /// The battery is too low for an automatic test.
    LowBattery,
    /// Not tested yet (the rate limit, or the window is hidden).
    NotYet,
    /// The switch test switched these ports off and this computer stayed
    /// on external power.
    NotOnSwitched(PortOrder),
    /// The charger didn't report this port switching off.
    SwitchUnclear(usize),
    /// The switch test stopped, or could not run, for this reason.
    SwitchStopped(Refusal),
    /// The port the switch test switched off didn't come back on.
    StuckOff(usize),
}

/// What is known about this computer and this charger.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Placement {
    /// No reading yet.
    #[default]
    Unknown,
    /// Detection is switched off.
    Off,
    /// A load test is running.
    Checking,
    /// A switch test is running.
    Switching,
    /// This computer runs on battery, so it is not on this charger.
    OnBattery,
    /// On external power, but no port of this charger delivers any.
    NoPortInUse,
    /// On external power; no port could be labelled.
    NotDetected(Miss),
    /// A test found this port.
    Port(ThisComputer),
}

impl Placement {
    pub fn port(&self) -> Option<ThisComputer> {
        match self {
            Placement::Port(t) => Some(*t),
            _ => None,
        }
    }

    /// A test runs.
    pub fn testing(&self) -> bool {
        matches!(self, Placement::Checking | Placement::Switching)
    }
}

/// What the session should do next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Nothing,
    /// Show this. `OnBattery` also forgets the port remembered for this
    /// charger; a `Port` is remembered.
    Show(Placement),
    /// Start a load test and report it with [`Detector::on_result`].
    Test,
    /// Start a switch test on these ports and report it with
    /// [`Detector::on_switch_result`]. `auto`: nobody asked for it.
    Switch {
        order: PortOrder,
        auto: bool,
    },
}

/// Decides when to test, how, and what to show, for one charger.
#[derive(Debug)]
pub struct Detector {
    enabled: bool,
    /// The window is shown: tests run only then.
    visible: bool,
    /// The app writes to this charger (the switch test needs to).
    can_write: bool,
    /// From an earlier test, trusted while its port stays in use and this
    /// computer stays on external power.
    cached: Option<ThisComputer>,
    shown: Placement,
    last_active: Option<[bool; PORT_COUNT]>,
    last_external: Option<bool>,
    last_test: Option<Instant>,
    testing: bool,
    /// A switch test runs: nothing else is decided until it reports, since
    /// it makes this computer go onto battery on purpose.
    switching: bool,
    retried: bool,
    /// A test is due but was held back.
    pending: bool,
    /// The user cancelled a test: no automatic one until they ask.
    cancelled: bool,
}

fn active_ports(status: &Status) -> [bool; PORT_COUNT] {
    std::array::from_fn(|i| status.ports[i].is_some_and(|p| p.active()))
}

impl Detector {
    pub fn new(enabled: bool, cached: Option<ThisComputer>) -> Self {
        Detector {
            enabled,
            visible: true,
            can_write: true,
            cached: cached.filter(|c| c.percent >= label_percent()),
            shown: Placement::Unknown,
            last_active: None,
            last_external: None,
            last_test: None,
            testing: false,
            switching: false,
            retried: false,
            pending: false,
            cancelled: false,
        }
    }

    pub fn shown(&self) -> Placement {
        self.shown
    }

    /// Whether the app writes to this charger; without writes there is no
    /// switch test.
    pub fn set_can_write(&mut self, on: bool) {
        self.can_write = on;
    }

    pub fn can_write(&self) -> bool {
        self.can_write
    }

    fn show(&mut self, v: Placement) -> Action {
        if self.shown == v {
            Action::Nothing
        } else {
            self.shown = v;
            Action::Show(v)
        }
    }

    fn may_test(&self, now: Instant) -> bool {
        self.last_test
            .is_none_or(|t| now.duration_since(t) >= MIN_TEST_INTERVAL)
    }

    fn start(&mut self, now: Instant) -> Action {
        self.testing = true;
        self.retried = false;
        self.pending = false;
        self.last_test = Some(now);
        self.shown = Placement::Checking;
        Action::Test
    }

    fn start_switch(&mut self, order: PortOrder, auto: bool, now: Instant) -> Action {
        self.switching = true;
        self.testing = false;
        self.pending = false;
        self.last_test = Some(now);
        self.shown = Placement::Switching;
        Action::Switch { order, auto }
    }

    /// Switch automatic detection on or off. Switching it off ends a
    /// running load test (the session stops the load when it sees `Off`,
    /// and switches back on a port a switch test switched off).
    pub fn set_enabled(&mut self, on: bool) -> Action {
        self.enabled = on;
        self.testing = false;
        // Look again from scratch on the next status.
        self.last_active = None;
        if on {
            self.cancelled = false;
            Action::Nothing
        } else {
            self.show(Placement::Off)
        }
    }

    /// The window was shown or hidden. No test starts while it is hidden.
    pub fn set_visible(&mut self, visible: bool) {
        if visible && !self.visible {
            self.last_active = None;
        }
        self.visible = visible;
    }

    /// A new status arrived.
    pub fn on_status(&mut self, status: &Status, power: &PowerState, now: Instant) -> Action {
        if self.switching {
            return Action::Nothing;
        }
        if self.testing {
            if power.maybe_external() {
                return Action::Nothing;
            }
            // Unplugged during the test: it ends, and nothing is labelled.
            self.testing = false;
        }
        let active = active_ports(status);
        let external = power.maybe_external();
        let changed = self.last_active != Some(active) || self.last_external != Some(external);
        let replugged = self.last_external == Some(false) && external;
        self.last_active = Some(active);
        self.last_external = Some(external);
        if !external {
            self.pending = false;
            self.cached = None;
            return self.show(Placement::OnBattery);
        }
        if !changed && !(self.pending && self.may_test(now)) {
            return Action::Nothing;
        }
        self.pending = false;
        if !active.iter().any(|&a| a) {
            return self.show(Placement::NoPortInUse);
        }
        // A port a test found stays while it is in use.
        if let Placement::Port(t) = self.shown {
            if active[t.port] && !replugged {
                return Action::Nothing;
            }
        }
        if let Some(c) = self.cached.filter(|c| active[c.port]) {
            return self.show(Placement::Port(c));
        }
        if !self.enabled {
            return self.show(Placement::Off);
        }
        if self.cancelled {
            return self.show(Placement::NotDetected(Miss::Cancelled));
        }
        if !power.test_allowed() {
            return self.show(Placement::NotDetected(Miss::LowBattery));
        }
        if self.visible && self.may_test(now) {
            return self.start_best(status, power, now);
        }
        self.pending = true;
        self.show(Placement::NotDetected(Miss::NotYet))
    }

    /// One port supplying power and the switch test allowed: the switch
    /// test. Otherwise the load test (with several ports it ranks them, and
    /// the user is offered the switch test afterwards).
    fn start_best(&mut self, status: &Status, power: &PowerState, now: Instant) -> Action {
        match switch_test::plan(status, power, self.can_write, None) {
            Plan::Auto(order) => self.start_switch(order, true, now),
            _ => self.start(now),
        }
    }

    /// The user asked for a check now ("Check Again").
    pub fn check_now(&mut self, status: &Status, power: &PowerState, now: Instant) -> Action {
        if self.testing || self.switching {
            return Action::Nothing;
        }
        if !power.maybe_external() {
            self.cached = None;
            return self.show(Placement::OnBattery);
        }
        self.cancelled = false;
        self.start_best(status, power, now)
    }

    /// The user asked for the switch test ("Find This Computer's Port"),
    /// on the ports `plan` gives.
    pub fn find_now(&mut self, plan: Plan, now: Instant) -> Action {
        if self.testing || self.switching {
            return Action::Nothing;
        }
        match plan {
            Plan::Auto(order) | Plan::Ask(order) => {
                self.cancelled = false;
                self.start_switch(order, false, now)
            }
            Plan::Refused(Refusal::NotOnExternal) => {
                self.cached = None;
                self.show(Placement::OnBattery)
            }
            Plan::Refused(r) => self.show(Placement::NotDetected(Miss::SwitchStopped(r))),
            Plan::NoCandidate => self.show(Placement::NoPortInUse),
        }
    }

    /// A load test finished. `now_unix`: seconds since 1970, for "checked
    /// … ago".
    pub fn on_result(
        &mut self,
        outcome: Outcome,
        scores: &[PortScore; PORT_COUNT],
        now: Instant,
        now_unix: u64,
    ) -> Action {
        self.testing = false;
        match outcome {
            Outcome::Port(p) => {
                let t = ThisComputer {
                    port: p,
                    percent: scores[p].percent(),
                    steps_risen: scores[p].steps_risen as u8,
                    checked_at: now_unix,
                    confirmed: false,
                };
                self.cached = Some(t);
                self.show(Placement::Port(t))
            }
            Outcome::Several(..) if !self.retried => {
                self.retried = true;
                self.testing = true;
                self.last_test = Some(now);
                self.shown = Placement::Checking;
                Action::Test
            }
            Outcome::Several(a, b) => {
                self.cached = None;
                self.show(Placement::NotDetected(Miss::Several(a, b)))
            }
            Outcome::NoMatch(best) => {
                self.cached = None;
                let miss = match best.map(|p| (p, scores[p].percent())) {
                    Some((port, percent)) if percent >= WORTH_NAMING => {
                        Miss::Weak { port, percent }
                    }
                    _ => Miss::NoChange,
                };
                self.show(Placement::NotDetected(miss))
            }
        }
    }

    /// A switch test ended (`view.stage` is done, cancelled or stuck off).
    /// `status` and `power` are as they are now, so the ports it switched
    /// and this computer's trip onto battery are not taken for changes.
    pub fn on_switch_result(
        &mut self,
        view: &SwitchView,
        status: &Status,
        power: &PowerState,
        now_unix: u64,
    ) -> Action {
        if view.active() {
            return Action::Nothing;
        }
        self.switching = false;
        self.last_active = Some(active_ports(status));
        self.last_external = Some(power.maybe_external());
        let miss = match view.stage {
            SwitchStage::Done(SwitchOutcome::Confirmed(p)) => {
                let t = ThisComputer {
                    port: p,
                    percent: 100,
                    steps_risen: 0,
                    checked_at: now_unix,
                    confirmed: true,
                };
                self.cached = Some(t);
                return self.show(Placement::Port(t));
            }
            SwitchStage::Done(SwitchOutcome::NotFound) => Miss::NotOnSwitched(view.order),
            SwitchStage::Done(SwitchOutcome::Unclear(p)) => Miss::SwitchUnclear(p),
            SwitchStage::Done(SwitchOutcome::Stopped(r)) => Miss::SwitchStopped(r),
            SwitchStage::StuckOff(p) => Miss::StuckOff(p),
            _ => {
                self.cancelled = true;
                Miss::Cancelled
            }
        };
        self.cached = None;
        if !self.enabled && !matches!(miss, Miss::StuckOff(_)) {
            return self.show(Placement::Off);
        }
        self.show(Placement::NotDetected(miss))
    }

    /// The user cancelled the load test (a switch test is cancelled by the
    /// session, and reports through [`Detector::on_switch_result`]).
    pub fn on_cancel(&mut self) -> Action {
        if !self.testing {
            return Action::Nothing;
        }
        self.testing = false;
        self.cancelled = true;
        self.show(Placement::NotDetected(Miss::Cancelled))
    }
}

/// What to offer about the switch test: only while "not detected" is shown
/// (not for a port left off, which has its own action) and no switch test
/// runs.
pub fn switch_offer(shown: Placement, switching: bool, plan: Plan) -> switch_test::Offer {
    let quiet =
        switching || !matches!(shown, Placement::NotDetected(m) if !matches!(m, Miss::StuckOff(_)));
    switch_test::offer(quiet, plan)
}

/// [`LABEL_AT`] in whole percent.
pub fn label_percent() -> u8 {
    (LABEL_AT * 100.0).round() as u8
}

/// "just now", "4 min ago", "2 h ago", "3 days ago".
pub fn ago_text(secs: u64) -> String {
    match secs {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86_399 => format!("{} h ago", secs / 3600),
        86_400..=172_799 => "1 day ago".into(),
        _ => format!("{} days ago", secs / 86_400),
    }
}

/// "This Computer · confirmed", "This Computer · 96% match".
pub fn port_label(t: &ThisComputer) -> String {
    if t.confirmed {
        "This Computer · confirmed".into()
    } else {
        format!("This Computer · {}% match", t.percent)
    }
}

/// "This laptop went onto battery when C1 was switched off; checked 2 min
/// ago." or "Rose with all 3 load steps; checked 2 min ago."
pub fn port_basis(t: &ThisComputer, now_unix: u64) -> String {
    let mut s = if t.confirmed {
        format!(
            "This laptop went onto battery when {} was switched off",
            PORT_NAMES[t.port]
        )
    } else {
        let steps = load_test::steps_text(usize::from(t.steps_risen));
        steps[..1].to_uppercase() + &steps[1..]
    };
    s.push_str(&format!(
        "; checked {}.",
        ago_text(now_unix.saturating_sub(t.checked_at))
    ));
    s
}

/// Why nothing is labelled, as a sentence.
pub fn miss_text(m: &Miss) -> String {
    match *m {
        Miss::NoChange => format!(
            "No port changed with the load. {}",
            load_test::WHY_IT_MAY_FAIL
        ),
        Miss::Weak { port, percent } => {
            format!(
                "Best match {}, {percent}%: too weak to tell.",
                PORT_NAMES[port]
            )
        }
        Miss::Several(a, b) => format!(
            "{} and {} both changed with the load, so it can't tell which is this computer.",
            PORT_NAMES[a.min(b)],
            PORT_NAMES[a.max(b)]
        ),
        Miss::Cancelled => "The check was cancelled.".into(),
        Miss::LowBattery => {
            format!("The battery is below {LOW_BATTERY}%, so the check waits.")
        }
        Miss::NotYet => "Not checked yet.".into(),
        Miss::NotOnSwitched(o) => format!(
            "This laptop stayed on external power with {} switched off, so it is on another \
             port or charger.",
            o.names()
        ),
        Miss::SwitchUnclear(p) => format!(
            "The charger didn't report {} switching off, so the test can't tell.",
            PORT_NAMES[p]
        ),
        Miss::SwitchStopped(r) => r.text(),
        Miss::StuckOff(p) => format!(
            "{0} is still off: switching it back on didn't work. Turn it on with Port {0}'s \
             switch.",
            PORT_NAMES[p]
        ),
    }
}

/// A title and a sentence for what is known.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlacementText {
    pub title: String,
    pub detail: String,
}

impl PlacementText {
    /// Both as one line: "Not detected. Best match C2, 41%: too weak to
    /// tell."
    pub fn line(&self) -> String {
        let sep = if self.title.ends_with('…') {
            " "
        } else {
            ". "
        };
        format!("{}{sep}{}", self.title, self.detail)
    }
}

pub fn placement_text(p: &Placement, now_unix: u64) -> PlacementText {
    let t = |title: &str, detail: String| PlacementText {
        title: title.into(),
        detail,
    };
    let not_here = "This computer isn't plugged into this charger";
    match p {
        Placement::Unknown => t(
            "Not checked yet",
            "Waiting for the charger's readings.".into(),
        ),
        Placement::Off => t(
            "Detection is off",
            "“Detect This Computer's Port” is off in Preferences. Check Again runs it once.".into(),
        ),
        Placement::Checking => t(
            "Checking…",
            format!("Loading the processor in {STEPS} short steps to see which port follows."),
        ),
        Placement::Switching => t(
            "Checking…",
            "Switching a port that supplies power off for about a second to see whether this \
             laptop goes onto battery."
                .into(),
        ),
        Placement::OnBattery => t(not_here, "It is running on battery.".into()),
        Placement::NoPortInUse => t(
            not_here,
            "No port on the charger is delivering power.".into(),
        ),
        Placement::NotDetected(m) => t("Not detected", miss_text(m)),
        Placement::Port(c) => PlacementText {
            title: if c.confirmed {
                format!("{} · confirmed", PORT_NAMES[c.port])
            } else {
                format!("{} · {}% match", PORT_NAMES[c.port], c.percent)
            },
            detail: port_basis(c, now_unix),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load_test::tests::{noise, planned, t16_run, trace};
    use crate::load_test::{decide, score};
    use crate::switch_test::tests::{plugged, switch_report, unplugged};
    use crate::switch_test::{Run, Step};
    use prime_proto::a2687::{PortControl, PortReading};

    fn port(mv: u16, w: f64) -> Option<PortReading> {
        Some(PortReading {
            mode: u8::from(w > 0.0),
            millivolts: if w > 0.0 { mv } else { 0 },
            milliamps: if mv > 0 && w > 0.0 {
                (w * 1e6 / f64::from(mv)) as u16
            } else {
                0
            },
            centiwatts: (w * 100.0) as u16,
        })
    }

    /// Port readings only (no switch states: no switch test candidates).
    fn status(p: [(u16, f64); 3]) -> Status {
        Status {
            ports: p.map(|(mv, w)| port(mv, w)),
            ..Default::default()
        }
    }

    /// Port readings and every port reported switched on.
    fn switched(p: [(u16, f64); 3]) -> Status {
        Status {
            controls: [Some(PortControl {
                on: true,
                ..PortControl::default()
            }); 3],
            ..status(p)
        }
    }

    const MAINS: PowerState = PowerState {
        ac_online: Some(true),
        online: Vec::new(),
        battery_external: Some(true),
        discharging: false,
        battery_percent: Some(80),
    };
    const BATTERY: PowerState = PowerState {
        ac_online: Some(false),
        online: Vec::new(),
        battery_external: Some(false),
        discharging: true,
        battery_percent: Some(80),
    };

    fn found(port: usize) -> ThisComputer {
        ThisComputer {
            port,
            percent: 95,
            steps_risen: 3,
            checked_at: 1000,
            confirmed: false,
        }
    }

    /// Run a whole test through the detector on traced readings.
    fn test_with(d: &mut Detector, f: impl Fn(usize, f64, usize) -> Option<f64>) -> Action {
        let s = score(&trace(f), &planned());
        d.on_result(decide(&s), &s, Instant::now(), 2000)
    }

    #[test]
    fn power_rules() {
        assert!(MAINS.on_external() && MAINS.test_allowed());
        assert!(!BATTERY.on_external() && !BATTERY.test_allowed());
        let low = PowerState {
            battery_percent: Some(10),
            ..MAINS
        };
        assert!(low.on_external() && !low.test_allowed());
        // A charging battery is enough, without any supply reporting.
        let charging = PowerState {
            ac_online: None,
            battery_external: Some(true),
            battery_percent: Some(50),
            ..MAINS
        };
        assert!(charging.on_external());
        // Nothing known: not on external power for certain, but possibly,
        // so the load test may run.
        let none = PowerState::default();
        assert!(!none.on_external() && !none.known());
        assert!(none.maybe_external() && none.test_allowed());
    }

    /// On battery: no port, no test, and the remembered port is dropped,
    /// even with ports busy and a cached port.
    #[test]
    fn on_battery() {
        let t0 = Instant::now();
        let busy = status([(20000, 60.0), (9000, 18.0), (0, 0.0)]);
        let mut d = Detector::new(true, Some(found(0)));
        assert_eq!(
            d.on_status(&busy, &BATTERY, t0),
            Action::Show(Placement::OnBattery)
        );
        assert_eq!(d.on_status(&busy, &BATTERY, t0), Action::Nothing);
        // Back on mains: the cached port is gone, so it tests again.
        assert_eq!(d.on_status(&busy, &MAINS, t0), Action::Test);
        // Unplugged during the test: it ends with nothing labelled.
        assert_eq!(
            d.on_status(&busy, &BATTERY, t0),
            Action::Show(Placement::OnBattery)
        );
        // The user's check on battery says the same and runs nothing.
        let mut d = Detector::new(true, None);
        assert_eq!(
            d.check_now(&busy, &BATTERY, t0),
            Action::Show(Placement::OnBattery)
        );
        // Detection switched off still never labels a port on battery.
        let mut d = Detector::new(false, Some(found(0)));
        assert_eq!(
            d.on_status(&busy, &BATTERY, t0),
            Action::Show(Placement::OnBattery)
        );
    }

    /// On mains, nothing in use, or nothing following the load: nothing
    /// is labelled, and no single busy port is ever guessed.
    #[test]
    fn on_mains_without_a_match() {
        let t0 = Instant::now();
        let idle = status([(0, 0.0), (0, 0.0), (0, 0.0)]);
        let mut d = Detector::new(true, None);
        assert_eq!(
            d.on_status(&idle, &MAINS, t0),
            Action::Show(Placement::NoPortInUse)
        );
        // One busy port (a phone) on a computer charging elsewhere, with
        // no switch state reported: the load test.
        let one = status([(0, 0.0), (9000, 18.0), (0, 0.0)]);
        assert_eq!(d.on_status(&one, &MAINS, t0), Action::Test);
        assert_eq!(d.shown(), Placement::Checking);
        assert_eq!(d.on_status(&one, &MAINS, t0), Action::Nothing, "testing");
        let a = test_with(&mut d, |p, _, i| {
            Some(if p == 1 {
                18.0 + 0.3 * noise(11, i)
            } else {
                0.0
            })
        });
        assert_eq!(a, Action::Show(Placement::NotDetected(Miss::NoChange)));
        // A port that follows weakly is named, with its score.
        let mut d = Detector::new(true, None);
        d.on_status(&one, &MAINS, t0);
        let a = test_with(&mut d, |p, x, _| {
            Some(if p == 1 { 18.0 + 3.5 * x } else { 0.0 })
        });
        let Action::Show(Placement::NotDetected(Miss::Weak { port: 1, percent })) = a else {
            panic!("{a:?}");
        };
        assert!((10..80).contains(&percent), "{percent}");
    }

    /// Two ports following the load: one retry, then "not detected".
    #[test]
    fn two_ports_changing() {
        let t0 = Instant::now();
        let two = status([(20000, 40.0), (15000, 30.0), (0, 0.0)]);
        let mut d = Detector::new(true, None);
        assert_eq!(d.on_status(&two, &MAINS, t0), Action::Test);
        let both = |p: usize, x: f64, i: usize| {
            Some(match p {
                0 => 40.0 + 7.0 * x + 0.2 * noise(12, i),
                1 => 30.0 + 7.0 * x + 0.2 * noise(13, i),
                _ => 0.0,
            })
        };
        assert_eq!(test_with(&mut d, both), Action::Test, "one retry");
        assert_eq!(
            test_with(&mut d, both),
            Action::Show(Placement::NotDetected(Miss::Several(0, 1)))
        );
    }

    /// One port clearly matching is labelled with its confidence, kept
    /// while in use, and remembered for the next session.
    #[test]
    fn one_port_clearly_matching() {
        let t0 = Instant::now();
        let two = status([(20000, 50.0), (9000, 18.0), (0, 0.0)]);
        let mut d = Detector::new(true, None);
        assert_eq!(d.on_status(&two, &MAINS, t0), Action::Test);
        let a = test_with(&mut d, |p, x, i| {
            Some(match p {
                0 => 50.0 + 9.0 * x + 0.3 * noise(14, i),
                1 => 18.0 + 0.2 * noise(15, i),
                _ => 0.0,
            })
        });
        let Action::Show(Placement::Port(t)) = a else {
            panic!("{a:?}")
        };
        assert_eq!((t.port, t.steps_risen, t.checked_at), (0, 3, 2000));
        assert!(t.percent >= 90 && !t.confirmed, "{t:?}");
        // A phone plugged into C3 changes nothing.
        let three = status([(20000, 50.0), (9000, 18.0), (5000, 10.0)]);
        assert_eq!(d.on_status(&three, &MAINS, t0), Action::Nothing);
        // Unplugged and plugged back in: dropped, then tested again.
        assert_eq!(
            d.on_status(&three, &BATTERY, t0),
            Action::Show(Placement::OnBattery)
        );
        let later = t0 + MIN_TEST_INTERVAL;
        assert_eq!(d.on_status(&three, &MAINS, later), Action::Test);

        // A remembered port is trusted at connect while it is in use ...
        let mut d = Detector::new(true, Some(found(0)));
        assert_eq!(
            d.on_status(&two, &MAINS, t0),
            Action::Show(Placement::Port(found(0)))
        );
        // ... and tested again when its port goes idle.
        let moved = status([(0, 0.0), (20000, 50.0), (0, 0.0)]);
        assert_eq!(d.on_status(&moved, &MAINS, t0), Action::Test);
        // A remembered port below the threshold (or from an older version)
        // is not trusted.
        let weak = ThisComputer {
            percent: 40,
            ..found(0)
        };
        let mut d = Detector::new(true, Some(weak));
        assert_eq!(d.on_status(&two, &MAINS, t0), Action::Test);
    }

    #[test]
    fn limits_cancel_and_visibility() {
        let t0 = Instant::now();
        let two = status([(20000, 30.0), (20000, 40.0), (0, 0.0)]);
        let three = status([(20000, 30.0), (20000, 40.0), (20000, 20.0)]);
        let mut d = Detector::new(true, None);
        assert_eq!(d.on_status(&two, &MAINS, t0), Action::Test);
        assert_eq!(
            d.on_cancel(),
            Action::Show(Placement::NotDetected(Miss::Cancelled))
        );
        assert_eq!(d.on_cancel(), Action::Nothing);
        // No automatic test after a cancel, even past the interval ...
        let later = t0 + MIN_TEST_INTERVAL * 2;
        assert_eq!(d.on_status(&three, &MAINS, later), Action::Nothing);
        // ... until the user asks.
        assert_eq!(d.check_now(&three, &MAINS, later), Action::Test);
        assert_eq!(
            d.check_now(&three, &MAINS, later),
            Action::Nothing,
            "already testing"
        );
        let s = [PortScore::default(); 3];
        d.on_result(Outcome::NoMatch(None), &s, later, 0);

        // The rate limit holds automatic tests back, then lets one through.
        let mut d = Detector::new(true, None);
        d.on_status(&two, &MAINS, t0);
        d.on_result(Outcome::NoMatch(None), &s, t0, 0);
        let t1 = t0 + Duration::from_secs(30);
        assert_eq!(
            d.on_status(&three, &MAINS, t1),
            Action::Show(Placement::NotDetected(Miss::NotYet))
        );
        assert_eq!(d.on_status(&three, &MAINS, t1), Action::Nothing);
        assert_eq!(
            d.on_status(&three, &MAINS, t0 + MIN_TEST_INTERVAL),
            Action::Test
        );

        // Hidden: no test; shown again: looks again.
        let mut d = Detector::new(true, None);
        d.set_visible(false);
        assert_eq!(
            d.on_status(&two, &MAINS, t0),
            Action::Show(Placement::NotDetected(Miss::NotYet))
        );
        d.set_visible(true);
        assert_eq!(d.on_status(&two, &MAINS, t0), Action::Test);

        // Low battery: no automatic test; switched off: nothing.
        let low = PowerState {
            battery_percent: Some(5),
            ..MAINS
        };
        let mut d = Detector::new(true, None);
        assert_eq!(
            d.on_status(&two, &low, t0),
            Action::Show(Placement::NotDetected(Miss::LowBattery))
        );
        let mut d = Detector::new(false, None);
        assert_eq!(d.on_status(&two, &MAINS, t0), Action::Show(Placement::Off));
        let mut d = Detector::new(true, Some(found(1)));
        d.on_status(&two, &MAINS, t0);
        assert_eq!(d.set_enabled(false), Action::Show(Placement::Off));
    }

    /// Drive a switch test to its end: `drop_on` is the port this laptop
    /// is on (it goes onto battery when that port is off).
    fn run_switch(
        d: &mut Detector,
        order: PortOrder,
        auto: bool,
        st: &Status,
        drop_on: Option<usize>,
    ) -> Action {
        let t0 = Instant::now();
        let mut r = Run::new(order, auto, t0);
        let mut st = st.clone();
        let mut off: Option<usize> = None;
        for tenth in 0..200u64 {
            let now = t0 + Duration::from_millis(tenth * 100);
            let power = match (off, drop_on) {
                (Some(o), Some(l)) if o == l => unplugged(),
                _ => plugged(),
            };
            match r.tick(now, &st, &power) {
                Some(Step::Write { port, on }) => {
                    st.controls[port].as_mut().unwrap().on = on;
                    off = (!on).then_some(port);
                    r.observe(now, &switch_report(port, on));
                }
                Some(Step::Ended) => {
                    let v = r.view(now);
                    return d.on_switch_result(&v, &st, &plugged(), 5000);
                }
                None => {}
            }
        }
        panic!("the switch test never ended: {:?}", r.stage());
    }

    /// The user's T16 alone on C1: the load test (their real readings)
    /// is inconclusive, and the switch test with the drop confirms C1.
    #[test]
    fn real_t16_case() {
        let t0 = Instant::now();
        // The load test with their real readings: nothing labelled.
        let (samples, intervals) = t16_run();
        let s = score(&samples, &intervals);
        let mut d = Detector::new(true, None);
        d.on_status(&status([(20000, 60.0), (0, 0.0), (0, 0.0)]), &MAINS, t0);
        assert_eq!(
            d.on_result(decide(&s), &s, t0, 2000),
            Action::Show(Placement::NotDetected(Miss::NoChange))
        );

        // With the switch reported and the T16's battery: the switch test
        // runs on its own, on C1 alone, and confirms it.
        let c1 = switched([(20000, 60.0), (0, 0.0), (0, 0.0)]);
        let mut d = Detector::new(true, None);
        let order = PortOrder::new(&[0]);
        assert_eq!(
            d.on_status(&c1, &plugged(), t0),
            Action::Switch { order, auto: true }
        );
        assert_eq!(d.shown(), Placement::Switching);
        // It going onto battery on purpose changes nothing meanwhile.
        assert_eq!(d.on_status(&c1, &unplugged(), t0), Action::Nothing);
        let a = run_switch(&mut d, order, true, &c1, Some(0));
        let Action::Show(Placement::Port(t)) = a else {
            panic!("{a:?}")
        };
        assert_eq!((t.port, t.percent, t.confirmed), (0, 100, true));
        let text = placement_text(&Placement::Port(t), 5000);
        assert_eq!(text.title, "C1 · confirmed");
        assert_eq!(port_label(&t), "This Computer · confirmed");
        assert_eq!(
            port_basis(&t, 5000),
            "This laptop went onto battery when C1 was switched off; checked just now."
        );
        // Kept while C1 is in use.
        assert_eq!(d.on_status(&c1, &plugged(), t0), Action::Nothing);
    }

    /// Several ports: never switched without asking. The load test runs,
    /// the switch test is offered, and runs when asked.
    #[test]
    fn several_ports_ask_first() {
        let t0 = Instant::now();
        let two = switched([(20000, 60.0), (9000, 18.0), (0, 0.0)]);
        let mut d = Detector::new(true, None);
        assert_eq!(d.on_status(&two, &plugged(), t0), Action::Test);
        let a = test_with(&mut d, |p, _, i| {
            Some([60.0 + 5.0 * noise(31, i), 18.0, 0.0][p])
        });
        assert!(
            matches!(a, Action::Show(Placement::NotDetected(_))),
            "{a:?}"
        );
        let plan = switch_test::plan(&two, &plugged(), true, None);
        let order = PortOrder::new(&[0, 1]);
        assert_eq!(plan, Plan::Ask(order));
        assert_eq!(switch_offer(d.shown(), false, plan), Offer::Find(order));
        assert_eq!(switch_offer(d.shown(), true, plan), Offer::None, "running");
        assert_eq!(
            switch_offer(Placement::Port(found(0)), false, plan),
            Offer::None
        );
        assert_eq!(
            switch_offer(Placement::NotDetected(Miss::StuckOff(0)), false, plan),
            Offer::None,
            "the port left off has its own action"
        );
        assert_eq!(d.find_now(plan, t0), Action::Switch { order, auto: false });
        // Laptop on C2: C1 goes off and back, then C2 confirms.
        let a = run_switch(&mut d, order, false, &two, Some(1));
        assert!(
            matches!(a, Action::Show(Placement::Port(t)) if t.port == 1 && t.confirmed),
            "{a:?}"
        );

        // Neither: "not detected", naming the ports tried.
        let mut d = Detector::new(true, None);
        d.find_now(plan, t0);
        let a = run_switch(&mut d, order, false, &two, None);
        assert_eq!(
            a,
            Action::Show(Placement::NotDetected(Miss::NotOnSwitched(order)))
        );
        assert!(miss_text(&Miss::NotOnSwitched(order)).contains("C1 and C2 switched off"));
    }

    /// Never a switch test without a battery, below 20%, read-only, or
    /// when sysfs says nothing: the load test instead.
    #[test]
    fn switch_test_refused() {
        let t0 = Instant::now();
        let c1 = switched([(20000, 60.0), (0, 0.0), (0, 0.0)]);
        let desktop = PowerState {
            battery_external: None,
            battery_percent: None,
            ..plugged()
        };
        let mut d = Detector::new(true, None);
        assert_eq!(d.on_status(&c1, &desktop, t0), Action::Test);
        let mut d = Detector::new(true, None);
        d.set_can_write(false);
        assert_eq!(d.on_status(&c1, &plugged(), t0), Action::Test);
        // Nothing in sysfs: the load test runs, and the reason is offered.
        let mut d = Detector::new(true, None);
        let none = PowerState::default();
        assert_eq!(d.on_status(&c1, &none, t0), Action::Test);
        let plan = switch_test::plan(&c1, &none, true, None);
        assert_eq!(
            switch_test::offer(false, plan),
            Offer::Unavailable(Refusal::NoSignal)
        );
        assert_eq!(
            d.find_now(Plan::Refused(Refusal::NoBattery), t0),
            Action::Nothing,
            "testing"
        );
        let mut d = Detector::new(true, None);
        assert_eq!(
            d.find_now(Plan::Refused(Refusal::NoBattery), t0),
            Action::Show(Placement::NotDetected(Miss::SwitchStopped(
                Refusal::NoBattery
            )))
        );
        // Check Again with one candidate runs the switch test.
        let mut d = Detector::new(true, None);
        assert!(matches!(
            d.check_now(&c1, &plugged(), t0),
            Action::Switch { auto: true, .. }
        ));
    }

    /// A port that never comes back on is reported, and cancelling counts
    /// as a cancel.
    #[test]
    fn switch_test_stuck_and_cancelled() {
        let t0 = Instant::now();
        let c1 = switched([(20000, 60.0), (0, 0.0), (0, 0.0)]);
        let order = PortOrder::new(&[0]);
        let mut d = Detector::new(true, None);
        d.on_status(&c1, &plugged(), t0);
        let mut r = Run::new(order, true, t0);
        r.tick(t0 + switch_test::NOTICE_AUTO, &c1, &plugged());
        r.tick(t0 + Duration::from_secs(4), &c1, &unplugged());
        r.restore_failed();
        let a = d.on_switch_result(&r.view(t0), &c1, &unplugged(), 0);
        assert_eq!(a, Action::Show(Placement::NotDetected(Miss::StuckOff(0))));
        assert!(miss_text(&Miss::StuckOff(0)).starts_with("C1 is still off"));

        let mut d = Detector::new(true, None);
        d.on_status(&c1, &plugged(), t0);
        let mut r = Run::new(order, true, t0);
        r.cancel(t0);
        let a = d.on_switch_result(&r.view(t0), &c1, &plugged(), 0);
        assert_eq!(a, Action::Show(Placement::NotDetected(Miss::Cancelled)));
        // No automatic test after it until the user asks.
        let later = t0 + MIN_TEST_INTERVAL * 2;
        d.set_visible(false);
        d.set_visible(true);
        assert_eq!(d.on_status(&c1, &plugged(), later), Action::Nothing);
    }

    #[test]
    fn texts() {
        assert_eq!(ago_text(5), "just now");
        assert_eq!(ago_text(150), "2 min ago");
        assert_eq!(ago_text(7300), "2 h ago");
        assert_eq!(ago_text(90_000), "1 day ago");
        assert_eq!(ago_text(3 * 86_400), "3 days ago");
        let t = found(0);
        assert_eq!(port_label(&t), "This Computer · 95% match");
        assert_eq!(
            port_basis(&t, 1130),
            "Rose with all 3 load steps; checked 2 min ago."
        );
        let p = placement_text(&Placement::Port(t), 1000);
        assert_eq!(p.title, "C1 · 95% match");
        let p = placement_text(&Placement::OnBattery, 0);
        assert_eq!(p.title, "This computer isn't plugged into this charger");
        let p = placement_text(
            &Placement::NotDetected(Miss::Weak {
                port: 1,
                percent: 41,
            }),
            0,
        );
        assert_eq!(
            (p.title.as_str(), p.detail.as_str()),
            ("Not detected", "Best match C2, 41%: too weak to tell.")
        );
        assert_eq!(
            p.line(),
            "Not detected. Best match C2, 41%: too weak to tell."
        );
        assert!(placement_text(&Placement::Checking, 0)
            .line()
            .starts_with("Checking… Loading"));
        assert!(placement_text(&Placement::Switching, 0)
            .line()
            .starts_with("Checking… Switching"));
        assert!(miss_text(&Miss::Several(2, 0)).starts_with("C1 and C3"));
        assert!(miss_text(&Miss::NoChange).contains("A charging laptop takes the same power"));
        for p in [
            Placement::Unknown,
            Placement::Off,
            Placement::Checking,
            Placement::NoPortInUse,
            Placement::NotDetected(Miss::NoChange),
        ] {
            let t = placement_text(&p, 0);
            assert!(!t.title.to_lowercase().contains("probabl"), "{t:?}");
            assert!(!t.detail.to_lowercase().contains("probabl"), "{t:?}");
        }
        assert_eq!(label_percent(), 80);
    }

    fn sysfs_dir(entries: &[(&str, &[(&str, &str)])]) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        for (name, files) in entries {
            let p = d.path().join(name);
            std::fs::create_dir(&p).unwrap();
            for (f, v) in *files {
                std::fs::write(p.join(f), format!("{v}\n")).unwrap();
            }
        }
        d
    }

    /// The user's ThinkPad T16 on the A2687, as read on the host, plugged
    /// in and a second or two after unplugging.
    #[test]
    fn sysfs_t16_plugged_and_unplugged() {
        let tree = |ac: &str, p1: &str, p2: &str, bat: &str| {
            sysfs_dir(&[
                ("AC", &[("type", "Mains"), ("online", ac)]),
                (
                    "ucsi-source-psy-USBC000:001",
                    &[("type", "USB"), ("online", p1), ("voltage_now", "5000000")],
                ),
                (
                    "ucsi-source-psy-USBC000:002",
                    &[("type", "USB"), ("online", p2), ("voltage_now", "5000000")],
                ),
                (
                    "BAT0",
                    &[
                        ("type", "Battery"),
                        ("present", "1"),
                        ("status", bat),
                        ("capacity", "80"),
                        ("power_now", "0"),
                    ],
                ),
            ])
        };
        let on = tree("1", "0", "1", "Not charging");
        let plugged = read_power(on.path());
        assert_eq!(
            plugged,
            PowerState {
                ac_online: Some(true),
                online: vec!["AC".into(), "ucsi-source-psy-USBC000:002".into()],
                battery_external: Some(true),
                discharging: false,
                battery_percent: Some(80),
            }
        );
        // Held at its charge limit on AC: external power, with a battery.
        assert!(plugged.on_external() && plugged.test_allowed());
        assert_eq!(switch_test::allowed(&plugged), Ok(()));

        let off = tree("0", "0", "0", "Discharging");
        let unplugged = read_power(off.path());
        assert!(!unplugged.on_external() && unplugged.discharging);
        assert!(unplugged.online.is_empty());
        assert!(switch_test::dropped(&plugged, &unplugged));
        // Each signal alone is the drop.
        for (ac, p2, bat) in [
            ("0", "1", "Not charging"),
            ("1", "0", "Not charging"),
            ("1", "1", "Discharging"),
        ] {
            let d = tree(ac, "0", p2, bat);
            assert!(
                switch_test::dropped(&plugged, &read_power(d.path())),
                "{ac} {p2} {bat}"
            );
        }
        // Below 20%: no switch test.
        let low = PowerState {
            battery_percent: Some(19),
            ..plugged
        };
        assert_eq!(switch_test::allowed(&low), Err(Refusal::LowBattery));
    }

    #[test]
    fn sysfs() {
        let d = sysfs_dir(&[
            ("AC", &[("type", "Mains"), ("online", "0")]),
            (
                "ucsi-source-psy-USBC000:001",
                &[("type", "USB"), ("online", "1"), ("voltage_now", "5000000")],
            ),
            (
                "BAT0",
                &[
                    ("type", "Battery"),
                    ("status", "Full"),
                    ("capacity", "100"),
                    ("power_now", "0"),
                ],
            ),
            (
                "hidpp_battery_0",
                &[
                    ("type", "Battery"),
                    ("scope", "Device"),
                    ("status", "Charging"),
                    ("capacity", "5"),
                ],
            ),
            // An empty second battery bay.
            (
                "BAT1",
                &[("type", "Battery"), ("present", "0"), ("capacity", "0")],
            ),
            ("usb_c", &[("type", "USB_C"), ("online", "0")]),
        ]);
        let s = read_power(d.path());
        assert_eq!(
            s,
            PowerState {
                ac_online: Some(true),
                online: vec!["ucsi-source-psy-USBC000:001".into()],
                battery_external: Some(true),
                discharging: false,
                battery_percent: Some(100)
            }
        );
        assert_eq!(read_power(&d.path().join("missing")), PowerState::default());

        // Unplugged: nothing online, the battery discharging. A charging
        // mouse does not count.
        let d = sysfs_dir(&[
            ("AC", &[("type", "Mains"), ("online", "0")]),
            (
                "BAT0",
                &[
                    ("type", "Battery"),
                    ("status", "Discharging"),
                    ("capacity", "64"),
                ],
            ),
            (
                "hidpp_battery_0",
                &[
                    ("type", "Battery"),
                    ("scope", "Device"),
                    ("status", "Charging"),
                ],
            ),
        ]);
        let s = read_power(d.path());
        assert!(!s.on_external() && s.discharging, "{s:?}");
        assert_eq!(s.battery_percent, Some(64));
    }
}
