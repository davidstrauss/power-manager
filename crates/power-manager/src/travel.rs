//! Travel mode (roadmap item 2): per-port limits that keep the charger under
//! an in-seat outlet's limit, set through the custom charging profile
//! (protocol doc §16.3). Pure logic, no GTK and no Bluetooth: the settings,
//! the per-port allocation, and the controller that picks the next write
//! from the charger's status.
//!
//! The charger has no total-power setting. Travel mode writes a custom
//! profile (`02 06` mode 2) whose port limits add up to the budget, and
//! confirms it from status (`AA` = 2 and `AB`'s watts), because the charger
//! acknowledges that write with 0x04 even when it applies it. Before the
//! first write it saves the user's own stored profile (`AA` and `AB`); when
//! travel mode ends it writes that profile back and restores the previous
//! charging mode, so `AB` holds the user's limits again.

use prime_proto::a2687::{CustomProfileGuess, Status, PORT_COUNT, PORT_NAMES};
use prime_proto::settings::{ChargingMode, Choice, CustomPower, Reflected, Write};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

const MIN_W: u8 = CustomPower::MIN_PORT_W;
const MAX_PORT_W: u8 = CustomPower::MAX_PORT_W;
const MAX_TOTAL_W: u8 = CustomPower::MAX_TOTAL_W as u8;

/// The two travel-mode amounts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TravelLimits {
    /// For the port powering this computer.
    pub laptop_w: u8,
    /// For the whole charger.
    pub budget_w: u8,
}

impl Default for TravelLimits {
    fn default() -> Self {
        TravelLimits {
            laptop_w: 45,
            budget_w: 65,
        }
    }
}

impl TravelLimits {
    /// The budget is 15–160 W; the laptop amount is at least 15 W and at
    /// most the budget (and at most 140 W, a port's limit).
    pub fn normalized(self) -> TravelLimits {
        let budget_w = self.budget_w.clamp(MIN_W, MAX_TOTAL_W);
        TravelLimits {
            budget_w,
            laptop_w: self.laptop_w.clamp(MIN_W, Self::max_laptop_w(budget_w)),
        }
    }

    /// The largest laptop amount a budget allows.
    pub fn max_laptop_w(budget_w: u8) -> u8 {
        budget_w.clamp(MIN_W, MAX_PORT_W)
    }
}

/// What a charger session needs to know about travel mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TravelConfig {
    pub enabled: bool,
    pub limits: TravelLimits,
}

/// Per-port watts under travel mode (0 = off, else 15–140 W).
///
/// * `laptop`: the port powering this computer, if known. It gets the laptop
///   amount, unless it is switched off; then it counts as not detected.
/// * The rest of the budget is split evenly between the other ports that are
///   switched on; a port switched off gets 0 W.
/// * If an even split would put a port under 15 W, the whole rest goes to one
///   port: the lowest-numbered one in use, or else the lowest-numbered one.
///   A rest under 15 W is left unused.
/// * No port gets more than 140 W, and the total never exceeds the budget.
pub fn allocate(
    limits: TravelLimits,
    laptop: Option<usize>,
    on: [bool; PORT_COUNT],
    in_use: [bool; PORT_COUNT],
) -> [u8; PORT_COUNT] {
    let l = limits.normalized();
    let mut watts = [0u8; PORT_COUNT];
    let laptop = laptop.filter(|&i| i < PORT_COUNT && on[i]);
    let rest = match laptop {
        Some(i) => {
            watts[i] = l.laptop_w;
            l.budget_w - l.laptop_w
        }
        None => l.budget_w,
    };
    let others: Vec<usize> = (0..PORT_COUNT)
        .filter(|&i| on[i] && Some(i) != laptop)
        .collect();
    if others.is_empty() {
        return watts;
    }
    let share = rest / others.len() as u8;
    if share >= MIN_W {
        for &i in &others {
            watts[i] = share.min(MAX_PORT_W);
        }
    } else if rest >= MIN_W {
        let i = others
            .iter()
            .copied()
            .find(|&i| in_use[i])
            .unwrap_or(others[0]);
        watts[i] = rest.min(MAX_PORT_W);
    }
    watts
}

/// The port limits as text, e.g. "C1 45 W (this computer) · C2 20 W · C3 off".
pub fn limits_text(watts: &[u8; PORT_COUNT], laptop: Option<usize>) -> String {
    watts
        .iter()
        .zip(PORT_NAMES)
        .enumerate()
        .map(|(i, (w, n))| {
            let this = if laptop == Some(i) {
                " (this computer)"
            } else {
                ""
            };
            match w {
                0 => format!("{n} off{this}"),
                w => format!("{n} {w} W{this}"),
            }
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The same for screen readers, e.g. "Port C1, this computer, 45 watts;
/// port C2 off".
pub fn limits_spoken(watts: &[u8; PORT_COUNT], laptop: Option<usize>) -> String {
    let parts: Vec<String> = watts
        .iter()
        .zip(PORT_NAMES)
        .enumerate()
        .map(|(i, (w, n))| {
            let this = if laptop == Some(i) {
                ", this computer,"
            } else {
                ""
            };
            match w {
                0 => format!("port {n}{this} off"),
                w => format!("port {n}{this} {w} watts"),
            }
        })
        .collect();
    let s = parts.join("; ");
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => s,
    }
}

/// The user's own charging setup, saved before travel mode's first write:
/// the charging mode (`AA`) and the stored custom profile (`AB`, raw).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedProfile {
    pub mode: u8,
    pub ab: Vec<u8>,
}

impl SavedProfile {
    /// "15/45/0 W, Intelligent mode"
    pub fn describe(&self) -> String {
        let watts = CustomProfileGuess::parse(&self.ab)
            .map(|g| g.watts_text())
            .unwrap_or_else(|| "unreadable".into());
        let mode = match ChargingMode::from_wire(self.mode) {
            Some(m) => format!("{} mode", m.label()),
            None if self.mode == CustomPower::MODE => "custom mode".into(),
            None => format!("mode {}", self.mode),
        };
        format!("{watts}, {mode}")
    }
}

/// Where travel mode stands on the connected charger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Off, and nothing of the user's is waiting to be restored.
    Off,
    /// Waiting for the charging mode, the stored profile, and the port
    /// switches to be reported.
    Waiting,
    /// Every port is switched off: there is nothing to limit.
    NothingToLimit,
    /// Limits chosen; waiting a moment for things to settle before writing.
    Pending,
    /// The limits were written and are being confirmed.
    Writing,
    /// The charger reports the limits.
    Applied,
    /// Putting the user's own profile and charging mode back.
    Restoring,
    /// Gave up; the reason is for the user.
    Failed(String),
}

impl Phase {
    /// One line for the user.
    pub fn describe(&self) -> String {
        match self {
            Phase::Off => "Off".into(),
            Phase::Waiting => "Waiting for the charger's settings…".into(),
            Phase::NothingToLimit => "Every port is off, so there is nothing to limit".into(),
            Phase::Pending => "About to apply the limits…".into(),
            Phase::Writing => "Applying the limits…".into(),
            Phase::Applied => "Applied".into(),
            Phase::Restoring => "Restoring your own charging setup…".into(),
            Phase::Failed(why) => why.clone(),
        }
    }

    /// Nothing more to write or confirm: a session kept open only for
    /// travel mode (with the window closed) can disconnect.
    pub fn settled(&self) -> bool {
        matches!(
            self,
            Phase::Off | Phase::NothingToLimit | Phase::Applied | Phase::Failed(_)
        )
    }
}

/// What the charger page shows about travel mode on the connected charger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TravelView {
    pub phase: Phase,
    /// The limits being applied or applied (`None` while off).
    pub limits: Option<[u8; PORT_COUNT]>,
    /// The user's own setup, saved until travel mode ends.
    pub saved: Option<SavedProfile>,
}

/// The travel-mode rows of the charger page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TravelRows {
    /// Under the switch.
    pub state: String,
    pub limits_title: &'static str,
    pub limits: String,
    pub limits_spoken: String,
    /// The user's saved setup, while it waits to be restored.
    pub saved: Option<String>,
}

/// What the travel rows show. `view` comes from the charger session (`None`
/// before the first report); the limits shown are the session's while
/// travel mode is on, else what it would apply now. `auto_ssid`: the
/// airplane network that turned travel mode on, if one did.
pub fn rows(
    config: TravelConfig,
    view: Option<&TravelView>,
    st: &Status,
    laptop: Option<usize>,
    auto_ssid: Option<&str>,
) -> TravelRows {
    let on = st.controls.map(|c| c.is_none_or(|c| c.on));
    let in_use = st.ports.map(|p| p.is_some_and(|p| p.active()));
    let preview = allocate(config.limits, laptop, on, in_use);
    let phase = view.map(|v| &v.phase);
    let (limits_title, watts) = match (config.enabled, view.and_then(|v| v.limits)) {
        (true, Some(w)) if phase == Some(&Phase::Applied) => ("Port Limits Applied", w),
        (true, Some(w)) => ("Port Limits", w),
        (true, None) => ("Port Limits", preview),
        (false, _) => ("Port Limits When On", preview),
    };
    let laptop_shown = laptop.filter(|&i| i < PORT_COUNT && on[i]);
    let state = match (config.enabled, phase) {
        (true, None) => Phase::Waiting.describe(),
        (true, Some(p)) => p.describe(),
        (false, Some(p @ (Phase::Restoring | Phase::Failed(_)))) => p.describe(),
        (false, _) => Phase::Off.describe(),
    };
    let state = match auto_ssid.filter(|_| config.enabled) {
        Some(s) => format!("Turned on by the airplane Wi-Fi “{s}”. {state}"),
        None => state,
    };
    TravelRows {
        state,
        limits_title,
        limits: limits_text(&watts, laptop_shown),
        limits_spoken: limits_spoken(&watts, laptop_shown),
        saved: view.and_then(|v| v.saved.as_ref()).map(|s| {
            format!(
                "Saved: {}. It comes back when travel mode ends.",
                s.describe()
            )
        }),
    }
}

/// What the controller wants done next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Save (or, with `None`, forget) the user's setup on disk, then call
    /// [`Controller::persisted`]. Nothing is written to the charger until then.
    Persist(Option<SavedProfile>),
    /// Send this write; the controller confirms it from status.
    Write(Write),
}

/// How long the inputs must rest before limits are written. Each write
/// makes the ports renegotiate, which briefly drops output to 0 W.
pub const SETTLE: Duration = Duration::from_secs(3);
/// How long a write may take to show in status.
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(8);
/// Writes that did not show in status before giving up.
pub const MAX_FAILED_WRITES: u8 = 3;
/// Writes for one set of inputs before giving up (the limits keep being
/// replaced, e.g. by the phone app).
pub const MAX_WRITES_PER_TARGET: u8 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Key {
    limits: TravelLimits,
    laptop: Option<usize>,
    on: [bool; PORT_COUNT],
}

#[derive(Clone, Copy, Debug)]
struct Target {
    key: Key,
    watts: [u8; PORT_COUNT],
    since: Instant,
    writes: u8,
}

#[derive(Clone, Copy, Debug)]
enum Expect {
    Profile(CustomPower),
    Mode(u8),
}

impl Expect {
    fn met(&self, st: &Status) -> bool {
        match self {
            Expect::Profile(c) => c.applied(st) == Reflected::Yes,
            Expect::Mode(m) => st.charging_mode == Some(*m),
        }
    }
}

/// Travel mode on one charger. Feed it every status and the "this computer"
/// port with [`Controller::step`]; it answers with at most one action.
#[derive(Debug)]
pub struct Controller {
    config: TravelConfig,
    saved: Option<SavedProfile>,
    awaiting_persist: bool,
    target: Option<Target>,
    in_flight: Option<(Expect, Instant)>,
    failed_writes: u8,
    failed: Option<String>,
    phase: Phase,
    restored: Option<SavedProfile>,
}

impl Controller {
    /// `saved`: the user's setup saved earlier for this charger (it survives
    /// a restart mid-flight and is never overwritten while it exists).
    pub fn new(config: TravelConfig, saved: Option<SavedProfile>) -> Self {
        Controller {
            config,
            saved,
            awaiting_persist: false,
            target: None,
            in_flight: None,
            failed_writes: 0,
            failed: None,
            phase: Phase::Off,
            restored: None,
        }
    }

    pub fn set_config(&mut self, config: TravelConfig) {
        if config != self.config {
            if config.enabled != self.config.enabled {
                self.failed_writes = 0;
                self.target = None;
            }
            self.config = config;
            self.failed = None;
        }
    }

    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    pub fn view(&self) -> TravelView {
        TravelView {
            phase: self.phase.clone(),
            limits: self.limits(),
            saved: self.saved.clone(),
        }
    }

    /// The limits travel mode is applying or has applied.
    pub fn limits(&self) -> Option<[u8; PORT_COUNT]> {
        self.target.filter(|_| self.config.enabled).map(|t| t.watts)
    }

    /// The user's setup waiting to be restored, if any.
    #[cfg(test)]
    pub fn saved(&self) -> Option<&SavedProfile> {
        self.saved.as_ref()
    }

    /// The user's setup, once, after it was put back.
    pub fn take_restored(&mut self) -> Option<SavedProfile> {
        self.restored.take()
    }

    /// The outcome of an [`Action::Persist`].
    pub fn persisted(&mut self, r: Result<(), String>) {
        self.awaiting_persist = false;
        if let Err(e) = r {
            if self.config.enabled {
                self.saved = None;
                self.fail(format!(
                    "Your charging setup could not be saved, so travel mode left the charger \
                     alone: {e}"
                ));
            }
        }
    }

    fn fail(&mut self, why: String) {
        self.phase = Phase::Failed(why.clone());
        self.failed = Some(why);
    }

    pub fn step(&mut self, st: &Status, laptop: Option<usize>, now: Instant) -> Option<Action> {
        if let Some((expect, at)) = self.in_flight {
            if expect.met(st) {
                self.in_flight = None;
                self.failed_writes = 0;
            } else if now.duration_since(at) >= CONFIRM_TIMEOUT {
                self.in_flight = None;
                self.failed_writes += 1;
                if self.failed_writes >= MAX_FAILED_WRITES {
                    self.fail(if self.config.enabled {
                        "The charger did not take the travel limits. Turn travel mode off and on \
                         to try again."
                            .into()
                    } else {
                        "Your own charging setup could not be restored yet; travel mode will try \
                         again next time it connects."
                            .into()
                    });
                }
            } else {
                return None;
            }
        }
        if self.awaiting_persist {
            return None;
        }
        if self.config.enabled {
            self.step_on(st, laptop, now)
        } else {
            self.step_off(st, now)
        }
    }

    fn step_on(&mut self, st: &Status, laptop: Option<usize>, now: Instant) -> Option<Action> {
        if let Some(why) = &self.failed {
            self.phase = Phase::Failed(why.clone());
            return None;
        }
        let (Some(aa), Some(ab), [Some(c1), Some(c2), Some(c3)]) =
            (st.charging_mode, st.custom_profile.as_ref(), st.controls)
        else {
            self.phase = Phase::Waiting;
            return None;
        };
        if self.saved.is_none() {
            if CustomProfileGuess::parse(ab).is_none() {
                self.fail(
                    "The charger's stored custom profile could not be read, so travel mode \
                     cannot keep it safe and left the charger alone."
                        .into(),
                );
                return None;
            }
            let s = SavedProfile {
                mode: aa,
                ab: ab.clone(),
            };
            self.saved = Some(s.clone());
            self.awaiting_persist = true;
            self.phase = Phase::Pending;
            return Some(Action::Persist(Some(s)));
        }
        let key = Key {
            limits: self.config.limits.normalized(),
            laptop,
            on: [c1.on, c2.on, c3.on],
        };
        if self.target.map(|t| t.key) != Some(key) {
            let in_use = st.ports.map(|p| p.is_some_and(|p| p.active()));
            self.target = Some(Target {
                key,
                watts: allocate(key.limits, laptop, key.on, in_use),
                since: now,
                writes: 0,
            });
            self.failed_writes = 0;
        }
        let t = self.target.as_mut().expect("set above");
        if t.watts == [0; PORT_COUNT] {
            self.phase = Phase::NothingToLimit;
            return None;
        }
        let c = CustomPower::new(CustomPower::MODE, t.watts).expect("allocate keeps limits valid");
        if c.applied(st) == Reflected::Yes {
            self.phase = Phase::Applied;
            return None;
        }
        if now.duration_since(t.since) < SETTLE {
            self.phase = Phase::Pending;
            return None;
        }
        if t.writes >= MAX_WRITES_PER_TARGET {
            self.fail(
                "The charger keeps leaving travel mode's limits (perhaps the Anker app changed \
                 its charging mode). Turn travel mode off and on to try again."
                    .into(),
            );
            return None;
        }
        t.writes += 1;
        self.in_flight = Some((Expect::Profile(c), now));
        self.phase = Phase::Writing;
        Some(Action::Write(Write::CustomPower(c)))
    }

    fn step_off(&mut self, st: &Status, now: Instant) -> Option<Action> {
        self.target = None;
        let Some(saved) = self.saved.clone() else {
            self.phase = Phase::Off;
            return None;
        };
        if let Some(why) = &self.failed {
            self.phase = Phase::Failed(why.clone());
            return None;
        }
        self.phase = Phase::Restoring;
        let (Some(aa), Some(ab_now)) = (st.charging_mode, st.custom_profile.as_ref()) else {
            return None;
        };
        let stored = CustomProfileGuess::parse(&saved.ab);
        let limits_back = match (stored, CustomProfileGuess::parse(ab_now)) {
            (Some(a), Some(b)) => a.watts == b.watts,
            _ => saved.ab == *ab_now,
        };
        let write_back = stored.and_then(|g| CustomPower::from_stored(&g).ok());
        if !limits_back || (saved.mode == CustomPower::MODE && aa != saved.mode) {
            if let Some(c) = write_back {
                self.in_flight = Some((Expect::Profile(c), now));
                return Some(Action::Write(Write::CustomPower(c)));
            }
        }
        if aa != saved.mode {
            if let Some(m) = ChargingMode::from_wire(saved.mode) {
                self.in_flight = Some((Expect::Mode(saved.mode), now));
                return Some(Action::Write(Write::ChargingMode(m)));
            }
        }
        self.restored = self.saved.take();
        self.awaiting_persist = true;
        self.phase = Phase::Off;
        Some(Action::Persist(None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prime_proto::a2687::{PortControl, PortReading};

    const L: TravelLimits = TravelLimits {
        laptop_w: 45,
        budget_w: 65,
    };
    const ALL_ON: [bool; 3] = [true; 3];
    const IDLE: [bool; 3] = [false; 3];

    fn limits(laptop_w: u8, budget_w: u8) -> TravelLimits {
        TravelLimits { laptop_w, budget_w }
    }

    fn total(w: [u8; 3]) -> u32 {
        w.iter().map(|w| u32::from(*w)).sum()
    }

    #[test]
    fn defaults_and_normalizing() {
        assert_eq!(TravelLimits::default(), L);
        assert_eq!(limits(10, 65).normalized(), limits(15, 65), "laptop ≥ 15 W");
        assert_eq!(
            limits(80, 65).normalized(),
            limits(65, 65),
            "laptop ≤ budget"
        );
        assert_eq!(
            limits(45, 200).normalized(),
            limits(45, 160),
            "budget ≤ 160 W"
        );
        assert_eq!(
            limits(150, 160).normalized(),
            limits(140, 160),
            "a port ≤ 140 W"
        );
        assert_eq!(limits(15, 5).normalized(), limits(15, 15));
        assert_eq!(TravelLimits::max_laptop_w(65), 65);
        assert_eq!(TravelLimits::max_laptop_w(160), 140);
    }

    #[test]
    fn a_hidden_session_waits_for_writes_to_settle() {
        for p in [
            Phase::Off,
            Phase::NothingToLimit,
            Phase::Applied,
            Phase::Failed("x".into()),
        ] {
            assert!(p.settled(), "{p:?}");
        }
        for p in [
            Phase::Waiting,
            Phase::Pending,
            Phase::Writing,
            Phase::Restoring,
        ] {
            assert!(!p.settled(), "{p:?}");
        }
    }

    #[test]
    fn laptop_gets_its_amount_and_the_rest_is_split() {
        assert_eq!(
            allocate(L, Some(0), ALL_ON, IDLE),
            [45, 20, 0],
            "20 W / 2 < 15"
        );
        assert_eq!(
            allocate(limits(45, 75), Some(0), ALL_ON, IDLE),
            [45, 15, 15]
        );
        assert_eq!(
            allocate(limits(40, 100), Some(1), ALL_ON, IDLE),
            [30, 40, 30]
        );
        // A remainder that splits unevenly rounds down.
        assert_eq!(
            allocate(limits(45, 80), Some(2), ALL_ON, IDLE),
            [17, 17, 45]
        );
    }

    #[test]
    fn remainder_under_15_w_goes_to_one_port() {
        // 20 W over two ports: all of it to the port in use ...
        assert_eq!(
            allocate(L, Some(0), ALL_ON, [true, false, true]),
            [45, 0, 20]
        );
        // ... or, with none in use, the lowest-numbered.
        assert_eq!(allocate(L, Some(0), ALL_ON, IDLE)[1..], [20, 0]);
        assert_eq!(allocate(L, Some(2), ALL_ON, IDLE), [20, 0, 45]);
        // A remainder under 15 W is left unused.
        assert_eq!(allocate(limits(55, 65), Some(0), ALL_ON, IDLE), [55, 0, 0]);
    }

    #[test]
    fn no_laptop_detected_splits_the_whole_budget() {
        assert_eq!(allocate(limits(45, 90), None, ALL_ON, IDLE), [30, 30, 30]);
        assert_eq!(allocate(L, None, ALL_ON, IDLE), [21, 21, 21]);
        assert_eq!(
            allocate(limits(45, 40), None, ALL_ON, [false, true, false]),
            [0, 40, 0]
        );
        // A port number that does not exist counts as not detected.
        assert_eq!(allocate(L, Some(7), ALL_ON, IDLE), [21, 21, 21]);
    }

    #[test]
    fn switched_off_ports_get_nothing() {
        // The laptop port is off: it gets 0 W and counts as not detected.
        assert_eq!(allocate(L, Some(0), [false, true, true], IDLE), [0, 32, 32]);
        // Every other port is off: the laptop amount alone.
        assert_eq!(allocate(L, Some(1), [false, true, false], IDLE), [0, 45, 0]);
        // One other port off: the remaining one gets the whole remainder.
        assert_eq!(
            allocate(limits(45, 75), Some(0), [true, false, true], IDLE),
            [45, 0, 30]
        );
        assert_eq!(allocate(L, None, [false; 3], IDLE), [0, 0, 0]);
    }

    #[test]
    fn budget_equal_to_laptop_amount() {
        assert_eq!(allocate(limits(65, 65), Some(1), ALL_ON, IDLE), [0, 65, 0]);
        assert_eq!(allocate(limits(15, 15), Some(0), ALL_ON, IDLE), [15, 0, 0]);
    }

    #[test]
    fn never_over_160_w_or_140_w_a_port() {
        assert_eq!(
            allocate(limits(140, 160), Some(0), ALL_ON, IDLE),
            [140, 20, 0]
        );
        assert_eq!(
            allocate(limits(45, 160), None, [true, false, false], IDLE),
            [140, 0, 0]
        );
        assert_eq!(allocate(limits(15, 255), None, ALL_ON, IDLE), [53, 53, 53]);
        // Every combination stays valid and within the budget.
        for budget in (15..=170).step_by(5) {
            for laptop_w in (10..=150).step_by(5) {
                for laptop in [None, Some(0), Some(1), Some(2)] {
                    for mask in 0..8u8 {
                        let on = [mask & 1 != 0, mask & 2 != 0, mask & 4 != 0];
                        let l = limits(laptop_w, budget);
                        let w = allocate(l, laptop, on, [false, true, false]);
                        assert!(CustomPower::check_watts(&w).is_ok(), "{l:?} {on:?} {w:?}");
                        assert!(total(w) <= u32::from(l.normalized().budget_w));
                        for i in 0..3 {
                            assert!(on[i] || w[i] == 0);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn texts() {
        assert_eq!(
            limits_text(&[45, 20, 0], None),
            "C1 45 W · C2 20 W · C3 off"
        );
        assert_eq!(
            limits_text(&[45, 20, 0], Some(0)),
            "C1 45 W (this computer) · C2 20 W · C3 off"
        );
        assert_eq!(
            limits_spoken(&[45, 0, 0], Some(0)),
            "Port C1, this computer, 45 watts; port C2 off; port C3 off"
        );
        assert_eq!(
            limits_spoken(&[0, 0, 65], None),
            "Port C1 off; port C2 off; port C3 65 watts"
        );
        let s = SavedProfile {
            mode: 0,
            ab: vec![4, 0, 0, 15, 45, 0, 2, 0x3B, 0],
        };
        assert_eq!(s.describe(), "15/45/0 W, Intelligent mode");
        assert!(Phase::Failed("x".into()).describe() == "x");
    }

    #[test]
    fn page_rows() {
        let st = status(0, &USER_AB, ALL_ON);
        let off_cfg = off();
        // Off: a preview of what it would apply, from the live status.
        let r = rows(off_cfg, None, &st, Some(0), None);
        assert_eq!(r.state, "Off");
        assert_eq!(r.limits_title, "Port Limits When On");
        assert_eq!(r.limits, "C1 45 W (this computer) · C2 20 W · C3 off");
        assert!(r
            .limits_spoken
            .starts_with("Port C1, this computer, 45 watts"));
        assert_eq!(r.saved, None);
        // Nothing reported yet: every port counts as on.
        let r = rows(off_cfg, None, &Status::default(), None, None);
        assert_eq!(r.limits, "C1 21 W · C2 21 W · C3 21 W");

        // On and applied: the session's limits.
        let saved = SavedProfile {
            mode: 0,
            ab: USER_AB.to_vec(),
        };
        let v = TravelView {
            phase: Phase::Applied,
            limits: Some([45, 20, 0]),
            saved: Some(saved.clone()),
        };
        let r = rows(on(L), Some(&v), &st, Some(0), None);
        assert_eq!(r.state, "Applied");
        let auto = rows(on(L), Some(&v), &st, Some(0), Some("DeltaWiFi"));
        assert_eq!(
            auto.state,
            "Turned on by the airplane Wi-Fi “DeltaWiFi”. Applied"
        );
        assert_eq!(
            rows(off_cfg, Some(&v), &st, Some(0), Some("DeltaWiFi")).state,
            "Off",
            "a stale network name is not shown while off"
        );
        assert_eq!(r.limits_title, "Port Limits Applied");
        assert_eq!(
            r.saved.as_deref(),
            Some("Saved: 15/45/0 W, Intelligent mode. It comes back when travel mode ends.")
        );
        let v = TravelView {
            phase: Phase::Pending,
            ..v
        };
        assert_eq!(
            rows(on(L), Some(&v), &st, Some(0), None).limits_title,
            "Port Limits"
        );
        assert_eq!(
            rows(on(L), None, &st, Some(0), None).state,
            "Waiting for the charger's settings…"
        );

        // Off while the user's setup is put back.
        let v = TravelView {
            phase: Phase::Restoring,
            limits: None,
            saved: Some(saved),
        };
        let r = rows(off_cfg, Some(&v), &st, Some(0), None);
        assert!(r.state.starts_with("Restoring"));
        assert!(r.saved.is_some());
        // The laptop port switched off is not marked.
        let mut st = st;
        st.controls[0] = Some(PortControl::default());
        let r = rows(off_cfg, None, &st, Some(0), None);
        assert_eq!(r.limits, "C1 off · C2 32 W · C3 32 W");
    }

    // -- the controller ---------------------------------------------------

    /// The user's real setup: AI mode with 15/45/0 W stored (§16).
    const USER_AB: [u8; 9] = [4, 0, 0, 15, 45, 0, 0x02, 0x3B, 0];

    fn status(aa: u8, ab: &[u8], on: [bool; 3]) -> Status {
        let control = |on| {
            Some(PortControl {
                on,
                ..PortControl::default()
            })
        };
        Status {
            charging_mode: Some(aa),
            custom_profile: Some(ab.to_vec()),
            controls: on.map(control),
            ports: [
                Some(PortReading {
                    mode: 1,
                    centiwatts: 3000,
                    ..PortReading::default()
                }),
                Some(PortReading::default()),
                Some(PortReading::default()),
            ],
            ..Status::default()
        }
    }

    /// What the charger reports after a custom-profile write.
    fn after_write(st: &Status, c: &CustomPower) -> Status {
        let mut s = st.clone();
        s.charging_mode = Some(c.mode);
        let mut ab = vec![4, 1, u8::from(c.auto_exit)];
        ab.extend_from_slice(&c.watts);
        ab.extend_from_slice(&c.masks);
        s.custom_profile = Some(ab);
        s
    }

    /// What the charger reports after a plain charging-mode write.
    fn after_mode(st: &Status, m: u8) -> Status {
        let mut s = st.clone();
        s.charging_mode = Some(m);
        if let Some(ab) = s.custom_profile.as_mut() {
            ab[1] = 0; // the active flag clears; the limits stay
        }
        s
    }

    fn on(limits: TravelLimits) -> TravelConfig {
        TravelConfig {
            enabled: true,
            limits,
        }
    }

    fn off() -> TravelConfig {
        TravelConfig {
            enabled: false,
            limits: L,
        }
    }

    fn custom(a: Option<Action>) -> CustomPower {
        match a {
            Some(Action::Write(Write::CustomPower(c))) => c,
            other => panic!("expected a custom-profile write, got {other:?}"),
        }
    }

    #[test]
    fn full_flight_preserves_the_users_profile() {
        let t0 = Instant::now();
        let mut c = Controller::new(on(L), None);
        let st = status(0, &USER_AB, ALL_ON);

        // Nothing is written before the user's setup is saved.
        let a = c.step(&st, Some(0), t0);
        let saved = SavedProfile {
            mode: 0,
            ab: USER_AB.to_vec(),
        };
        assert_eq!(a, Some(Action::Persist(Some(saved.clone()))));
        assert_eq!(c.step(&st, Some(0), t0), None, "waits for the save");
        c.persisted(Ok(()));

        // Then the limits, after the inputs have rested.
        assert_eq!(c.step(&st, Some(0), t0), None);
        assert_eq!(c.phase(), &Phase::Pending);
        assert_eq!(
            c.limits(),
            Some([45, 20, 0]),
            "C1 is the laptop; C2, the lowest-numbered, gets the 20 W"
        );
        let w = custom(c.step(&st, Some(0), t0 + SETTLE));
        assert_eq!((w.mode, w.watts), (2, [45, 20, 0]));
        assert_eq!(c.phase(), &Phase::Writing);
        // The ack (0x04) does not matter; status confirms it.
        assert_eq!(c.step(&st, Some(0), t0 + SETTLE), None);
        let st = after_write(&st, &w);
        assert_eq!(c.step(&st, Some(0), t0 + SETTLE * 2), None);
        assert_eq!(c.phase(), &Phase::Applied);
        // Nothing changed: no rewrite.
        assert_eq!(c.step(&st, Some(0), t0 + SETTLE * 10), None);

        // Travel mode ends: the user's profile is written back as stored ...
        c.set_config(off());
        let r = custom(c.step(&st, Some(0), t0 + SETTLE * 11));
        assert_eq!(c.phase(), &Phase::Restoring);
        assert_eq!(r.mode, 2);
        assert_eq!(r.watts, [15, 45, 0]);
        assert_eq!(r.masks, [0x02, 0x3B, 0], "masks as stored");
        let st = after_write(&st, &r);
        // ... then the previous charging mode.
        let a = c.step(&st, Some(0), t0 + SETTLE * 12);
        assert_eq!(
            a,
            Some(Action::Write(Write::ChargingMode(
                ChargingMode::Intelligent
            )))
        );
        let st = after_mode(&st, 0);
        assert_eq!(st.custom_profile.as_deref(), Some(&USER_AB[..]));
        // Done: the saved setup is forgotten.
        assert_eq!(
            c.step(&st, Some(0), t0 + SETTLE * 13),
            Some(Action::Persist(None))
        );
        c.persisted(Ok(()));
        assert_eq!(c.take_restored(), Some(saved));
        assert_eq!(c.take_restored(), None);
        assert_eq!(c.saved(), None);
        assert_eq!(c.step(&st, Some(0), t0 + SETTLE * 14), None);
        assert_eq!(c.phase(), &Phase::Off);
    }

    #[test]
    fn a_saved_profile_survives_a_restart_and_is_not_overwritten() {
        let t0 = Instant::now();
        let saved = SavedProfile {
            mode: 0,
            ab: USER_AB.to_vec(),
        };
        // Mid-flight: the charger already holds travel limits.
        let travel = CustomPower::new(2, [45, 20, 0]).unwrap();
        let st = after_write(&status(0, &USER_AB, ALL_ON), &travel);
        let mut c = Controller::new(on(L), Some(saved.clone()));
        assert_eq!(c.step(&st, Some(0), t0), None, "no new save, no rewrite");
        assert_eq!(c.phase(), &Phase::Applied);
        assert_eq!(c.saved(), Some(&saved));
        // Turned off later, in a new session: the saved profile comes back.
        let mut c = Controller::new(off(), Some(saved));
        assert_eq!(custom(c.step(&st, None, t0)).watts, [15, 45, 0]);
    }

    #[test]
    fn reapplies_when_inputs_change_but_not_when_use_changes() {
        let t0 = Instant::now();
        let saved = SavedProfile {
            mode: 0,
            ab: USER_AB.to_vec(),
        };
        let mut c = Controller::new(on(L), Some(saved));
        let st = status(0, &USER_AB, ALL_ON);
        c.step(&st, Some(0), t0);
        let w = custom(c.step(&st, Some(0), t0 + SETTLE));
        let mut st = after_write(&st, &w);
        c.step(&st, Some(0), t0 + SETTLE);
        assert_eq!(c.phase(), &Phase::Applied);

        // A device unplugged from C1: not an input, no rewrite.
        st.ports[0] = Some(PortReading::default());
        assert_eq!(c.step(&st, Some(0), t0 + SETTLE * 3), None);

        // The laptop port changes: recomputed, written after settling.
        let t1 = t0 + SETTLE * 4;
        assert_eq!(c.step(&st, Some(1), t1), None);
        assert_eq!(c.phase(), &Phase::Pending);
        let w = custom(c.step(&st, Some(1), t1 + SETTLE));
        assert_eq!(w.watts, [20, 45, 0]);
        let mut st = after_write(&st, &w);
        c.step(&st, Some(1), t1 + SETTLE);

        // C3 is switched off: no change to C1/C2, nothing to write.
        st.controls[2] = Some(PortControl::default());
        let t2 = t1 + SETTLE * 3;
        assert_eq!(c.step(&st, Some(1), t2), None);
        assert_eq!(c.step(&st, Some(1), t2 + SETTLE), None);
        assert_eq!(c.phase(), &Phase::Applied);

        // C1 too: the laptop alone.
        st.controls[0] = Some(PortControl::default());
        c.step(&st, Some(1), t2);
        assert_eq!(custom(c.step(&st, Some(1), t2 + SETTLE)).watts, [0, 45, 0]);

        // The settings change.
        let mut st = after_write(&st, &CustomPower::new(2, [0, 45, 0]).unwrap());
        st.controls = ALL_ON.map(|on| {
            Some(PortControl {
                on,
                ..PortControl::default()
            })
        });
        c.set_config(on(limits(30, 60)));
        let t3 = t2 + SETTLE * 5;
        c.step(&st, Some(1), t3);
        assert_eq!(
            custom(c.step(&st, Some(1), t3 + SETTLE)).watts,
            [15, 30, 15]
        );
    }

    #[test]
    fn settling_debounces_quick_changes() {
        let t0 = Instant::now();
        let saved = SavedProfile {
            mode: 0,
            ab: USER_AB.to_vec(),
        };
        let mut c = Controller::new(on(L), Some(saved));
        let st = status(0, &USER_AB, ALL_ON);
        let half = SETTLE / 2;
        assert_eq!(c.step(&st, None, t0), None);
        assert_eq!(c.step(&st, Some(0), t0 + half), None, "laptop found");
        assert_eq!(c.step(&st, Some(0), t0 + half * 2), None, "not settled");
        assert_eq!(
            custom(c.step(&st, Some(0), t0 + half * 3)).watts,
            [45, 20, 0]
        );
    }

    #[test]
    fn unconfirmed_writes_are_retried_then_given_up() {
        let t0 = Instant::now();
        let saved = SavedProfile {
            mode: 0,
            ab: USER_AB.to_vec(),
        };
        let mut c = Controller::new(on(L), Some(saved));
        let st = status(0, &USER_AB, ALL_ON);
        c.step(&st, Some(0), t0);
        let mut t = t0 + SETTLE;
        for _ in 0..MAX_FAILED_WRITES {
            custom(c.step(&st, Some(0), t));
            assert_eq!(c.step(&st, Some(0), t + CONFIRM_TIMEOUT / 2), None);
            t += CONFIRM_TIMEOUT;
        }
        assert_eq!(c.step(&st, Some(0), t), None);
        assert!(matches!(c.phase(), Phase::Failed(m) if m.contains("did not take")));
        assert_eq!(
            c.step(&st, Some(0), t + SETTLE * 10),
            None,
            "stays given up"
        );
        // Turning it off restores (nothing was changed, so nothing is written).
        c.set_config(off());
        assert_eq!(c.step(&st, Some(0), t), Some(Action::Persist(None)));
    }

    #[test]
    fn limits_replaced_from_elsewhere_are_reapplied_a_few_times() {
        let t0 = Instant::now();
        let saved = SavedProfile {
            mode: 0,
            ab: USER_AB.to_vec(),
        };
        let mut c = Controller::new(on(L), Some(saved));
        let base = status(0, &USER_AB, ALL_ON);
        c.step(&base, Some(0), t0);
        let mut t = t0 + SETTLE;
        for _ in 0..MAX_WRITES_PER_TARGET {
            let w = custom(c.step(&base, Some(0), t));
            c.step(&after_write(&base, &w), Some(0), t);
            assert_eq!(c.phase(), &Phase::Applied);
            t += SETTLE; // then something puts AI mode back
        }
        assert_eq!(c.step(&base, Some(0), t), None);
        assert!(matches!(c.phase(), Phase::Failed(m) if m.contains("keeps leaving")));
    }

    #[test]
    fn waits_for_a_full_status_and_refuses_an_unreadable_profile() {
        let t0 = Instant::now();
        let mut c = Controller::new(on(L), None);
        let mut st = status(0, &USER_AB, ALL_ON);
        st.custom_profile = None;
        assert_eq!(c.step(&st, None, t0), None);
        assert_eq!(c.phase(), &Phase::Waiting);
        let mut st = status(0, &USER_AB, ALL_ON);
        st.controls[1] = None;
        assert_eq!(c.step(&st, None, t0), None);
        assert_eq!(c.phase(), &Phase::Waiting);
        let st = status(0, &[4, 1, 2], ALL_ON);
        assert_eq!(c.step(&st, None, t0), None);
        assert!(matches!(c.phase(), Phase::Failed(m) if m.contains("could not be read")));
        assert_eq!(c.saved(), None);
    }

    #[test]
    fn a_failed_save_writes_nothing() {
        let t0 = Instant::now();
        let mut c = Controller::new(on(L), None);
        let st = status(0, &USER_AB, ALL_ON);
        assert!(matches!(
            c.step(&st, None, t0),
            Some(Action::Persist(Some(_)))
        ));
        c.persisted(Err("disk full".into()));
        assert_eq!(c.step(&st, None, t0 + SETTLE * 2), None);
        assert!(matches!(c.phase(), Phase::Failed(m) if m.contains("disk full")));
        assert_eq!(c.saved(), None);
    }

    #[test]
    fn every_port_off_writes_nothing() {
        let t0 = Instant::now();
        let saved = SavedProfile {
            mode: 0,
            ab: USER_AB.to_vec(),
        };
        let mut c = Controller::new(on(L), Some(saved));
        let st = status(0, &USER_AB, [false; 3]);
        assert_eq!(c.step(&st, Some(0), t0 + SETTLE * 2), None);
        assert_eq!(c.step(&st, Some(0), t0 + SETTLE * 4), None);
        assert_eq!(c.phase(), &Phase::NothingToLimit);
    }

    #[test]
    fn restoring_a_custom_mode_user_leaves_custom_mode_on() {
        let t0 = Instant::now();
        // The user was in custom mode with their own profile active.
        let user = [4, 1, 0, 15, 45, 0, 0x02, 0x3B, 0];
        let saved = SavedProfile {
            mode: 2,
            ab: user.to_vec(),
        };
        let travel = CustomPower::new(2, [45, 20, 0]).unwrap();
        let st = after_write(&status(2, &user, ALL_ON), &travel);
        let mut c = Controller::new(off(), Some(saved));
        let r = custom(c.step(&st, None, t0));
        assert_eq!(r.watts, [15, 45, 0]);
        let st = after_write(&st, &r);
        assert_eq!(
            c.step(&st, None, t0),
            Some(Action::Persist(None)),
            "no mode write"
        );
    }

    #[test]
    fn restore_skips_what_is_already_back() {
        let t0 = Instant::now();
        let saved = SavedProfile {
            mode: 1,
            ab: USER_AB.to_vec(),
        };
        // Travel mode was turned on and off before anything was written.
        let st = status(1, &USER_AB, ALL_ON);
        let mut c = Controller::new(off(), Some(saved.clone()));
        assert_eq!(c.step(&st, None, t0), Some(Action::Persist(None)));
        // The limits are back but the mode is not.
        let st = status(0, &USER_AB, ALL_ON);
        let mut c = Controller::new(off(), Some(saved));
        assert_eq!(
            c.step(&st, None, t0),
            Some(Action::Write(Write::ChargingMode(ChargingMode::Standard)))
        );
    }

    #[test]
    fn an_unwritable_saved_profile_still_gets_its_mode_back() {
        let t0 = Instant::now();
        // A stored profile the write cannot carry (C1 at 10 W).
        let odd = [4, 0, 0, 10, 0, 0, 0x3B, 0, 0];
        let saved = SavedProfile {
            mode: 0,
            ab: odd.to_vec(),
        };
        let travel = CustomPower::new(2, [45, 20, 0]).unwrap();
        let st = after_write(&status(0, &odd, ALL_ON), &travel);
        let mut c = Controller::new(off(), Some(saved));
        assert_eq!(
            c.step(&st, None, t0),
            Some(Action::Write(Write::ChargingMode(
                ChargingMode::Intelligent
            )))
        );
        let st = after_mode(&st, 0);
        assert_eq!(c.step(&st, None, t0), Some(Action::Persist(None)));
    }

    #[test]
    fn a_restore_that_does_not_take_is_kept_for_next_time() {
        let t0 = Instant::now();
        let saved = SavedProfile {
            mode: 0,
            ab: USER_AB.to_vec(),
        };
        let travel = CustomPower::new(2, [45, 20, 0]).unwrap();
        let st = after_write(&status(0, &USER_AB, ALL_ON), &travel);
        let mut c = Controller::new(off(), Some(saved.clone()));
        let mut t = t0;
        for _ in 0..MAX_FAILED_WRITES {
            custom(c.step(&st, None, t));
            t += CONFIRM_TIMEOUT;
        }
        assert_eq!(c.step(&st, None, t), None);
        assert!(matches!(c.phase(), Phase::Failed(m) if m.contains("next time")));
        assert_eq!(c.saved(), Some(&saved));
    }
}
