//! The switch test: the primary way to confirm which charger port powers
//! this computer.
//!
//! A laptop on AC that is charging takes what its PD contract allows, so
//! extra processor load barely shows at the port (see [`crate::load_test`]).
//! Switching the port off does show: this computer goes onto battery. So,
//! when it is on external power **and** has a battery at [`LOW_BATTERY`] %
//! or more, a port that supplies power may be switched off for at most
//! [`WATCH`] with the verified port switch write (`02 07`), while this
//! computer's power supplies are read every [`SAMPLE`]. Any supply that was
//! online going offline, or the battery starting to discharge, is the drop:
//! that port is this computer, and it goes back on at once. No drop within
//! [`WATCH`]: it is not this computer, and it goes back on.
//!
//! Never without a battery, under [`LOW_BATTERY`] %, off external power, or
//! when sysfs reports nothing to watch: a desktop would lose power, and a
//! drop could not be seen. Only ports that supply power and that the
//! charger reports switched on are candidates (never one the user switched
//! off), highest watts first, then the load test's score. One candidate runs
//! automatically after a notice ([`Plan::Auto`]): switching it off can only
//! interrupt this laptop or the one other device. With more, the user is
//! asked first ([`Plan::Ask`]), and they are tried one at a time until the
//! first match.
//!
//! Switching back on is confirmed from the charger's status (`AC`–`AE`,
//! byte 1), and written again up to [`RESTORE_ATTEMPTS`] times; if it never
//! confirms, the run ends in [`Stage::StuckOff`] so the user can turn it on.
//!
//! Everything here is pure and takes time as an argument.

use crate::load_test::PortScore;
use crate::this_computer::{PowerState, LOW_BATTERY};
use prime_proto::a2687::{Status, PORT_COUNT, PORT_NAMES};
use std::time::{Duration, Instant};

/// The notice before an automatic run, with Cancel in the banner.
pub const NOTICE_AUTO: Duration = Duration::from_secs(3);
/// The notice before a run the user asked for.
pub const NOTICE_ASKED: Duration = Duration::from_secs(1);
/// The longest a port stays off, from the write switching it off.
pub const WATCH: Duration = Duration::from_secs(2);
/// How often this computer's power supplies are read while a port is off.
pub const SAMPLE: Duration = Duration::from_millis(200);
/// How long the charger has to report a port back on before the write is
/// sent again.
pub const RESTORE_WAIT: Duration = Duration::from_millis(1500);
/// Writes switching a port back on before giving up.
pub const RESTORE_ATTEMPTS: u8 = 3;
/// The longest to wait, once a port is back on, for its device (and this
/// computer, if it went onto battery) to take power again.
pub const SETTLE: Duration = Duration::from_secs(6);

/// The ports to try, in order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PortOrder {
    ports: [usize; PORT_COUNT],
    len: usize,
}

impl PortOrder {
    pub fn new(ports: &[usize]) -> PortOrder {
        let mut o = PortOrder::default();
        for &p in ports.iter().take(PORT_COUNT) {
            o.ports[o.len] = p;
            o.len += 1;
        }
        o
    }

    pub fn ports(&self) -> &[usize] {
        &self.ports[..self.len]
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// "C1", "C1 and C2", "C1, C2, and C3".
    pub fn names(&self) -> String {
        let n: Vec<&str> = self.ports().iter().map(|&p| PORT_NAMES[p]).collect();
        match n.as_slice() {
            [] => String::new(),
            [one] => (*one).to_string(),
            [a, b] => format!("{a} and {b}"),
            [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
        }
    }
}

/// Why the switch test may not run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// sysfs reports no supply's `online` and no battery status.
    NoSignal,
    /// No battery: switching its port off would cut this computer's power.
    NoBattery,
    /// This computer isn't on external power.
    NotOnExternal,
    /// The battery is under [`LOW_BATTERY`] % (or its level is unknown).
    LowBattery,
    /// The app doesn't write to this model.
    ReadOnly,
}

impl Refusal {
    pub fn text(&self) -> String {
        match self {
            Refusal::NoSignal => "This computer doesn't report when it's unplugged, so the \
                                  switch test can't run."
                .into(),
            Refusal::NoBattery => "This computer has no battery, so no port is switched off: \
                                   it would lose power."
                .into(),
            Refusal::NotOnExternal => "This computer isn't on external power.".into(),
            Refusal::LowBattery => {
                format!("The battery is below {LOW_BATTERY}%, so no port is switched off.")
            }
            Refusal::ReadOnly => "Power Manager doesn't switch ports on this model, so the \
                                  switch test can't run."
                .into(),
        }
    }
}

/// Whether this computer's power state allows switching a port off.
pub fn allowed(power: &PowerState) -> Result<(), Refusal> {
    if !power.known() {
        return Err(Refusal::NoSignal);
    }
    if power.battery_external.is_none() {
        return Err(Refusal::NoBattery);
    }
    if !power.on_external() || power.discharging {
        return Err(Refusal::NotOnExternal);
    }
    if power.battery_percent.is_none_or(|b| b < LOW_BATTERY) {
        return Err(Refusal::LowBattery);
    }
    Ok(())
}

/// This computer went onto battery since `before`: a supply that was online
/// is not any more, or the battery started discharging.
pub fn dropped(before: &PowerState, now: &PowerState) -> bool {
    before.online.iter().any(|n| !now.online.contains(n))
        || (!before.discharging && now.discharging)
}

/// A port supplies power and the charger reports it switched on.
pub fn candidate(status: &Status, port: usize) -> bool {
    status.ports[port].is_some_and(|p| p.active()) && status.controls[port].is_some_and(|c| c.on)
}

/// The candidates, highest watts first, then the load test's score.
pub fn candidates(status: &Status, scores: Option<&[PortScore; PORT_COUNT]>) -> PortOrder {
    let mut c: Vec<usize> = (0..PORT_COUNT).filter(|&p| candidate(status, p)).collect();
    let watts = |p: usize| status.ports[p].map_or(0.0, |r| r.watts());
    let score = |p: usize| scores.map_or(0.0, |s| s[p].confidence);
    c.sort_by(|&a, &b| {
        watts(b)
            .total_cmp(&watts(a))
            .then(score(b).total_cmp(&score(a)))
            .then(a.cmp(&b))
    });
    PortOrder::new(&c)
}

/// What to do about the switch test now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plan {
    Refused(Refusal),
    /// No port supplies power.
    NoCandidate,
    /// One candidate: run it after a notice.
    Auto(PortOrder),
    /// Several: only when the user asks, in this order.
    Ask(PortOrder),
}

pub fn plan(
    status: &Status,
    power: &PowerState,
    can_write: bool,
    scores: Option<&[PortScore; PORT_COUNT]>,
) -> Plan {
    if !can_write {
        return Plan::Refused(Refusal::ReadOnly);
    }
    if let Err(r) = allowed(power) {
        return Plan::Refused(r);
    }
    let c = candidates(status, scores);
    match c.len() {
        0 => Plan::NoCandidate,
        1 => Plan::Auto(c),
        _ => Plan::Ask(c),
    }
}

/// What the switch-test row offers while no port is labeled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Offer {
    #[default]
    None,
    /// "Find This Computer's Port", trying these ports in turn.
    Find(PortOrder),
    /// Why it can't run.
    Unavailable(Refusal),
}

/// The offer for what is shown (`labeled`: a port is labeled, or a test
/// runs) and the plan. Not being on external power is said elsewhere.
pub fn offer(labeled: bool, plan: Plan) -> Offer {
    match plan {
        _ if labeled => Offer::None,
        Plan::Auto(o) | Plan::Ask(o) => Offer::Find(o),
        Plan::Refused(Refusal::NotOnExternal) | Plan::NoCandidate => Offer::None,
        Plan::Refused(r) => Offer::Unavailable(r),
    }
}

/// What one port showed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PortResult {
    #[default]
    Untested,
    /// This computer went onto battery this long after the port was
    /// switched off.
    Dropped(Duration),
    /// It stayed on external power with the port off.
    NoDrop,
    /// The charger never reported the port off, so nothing can be said.
    Unclear,
    /// It no longer supplied power (or was switched off) when its turn
    /// came.
    Skipped,
    /// Canceled while it was off.
    Canceled,
}

/// How a run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// This port is this computer.
    Confirmed(usize),
    /// None of the ports tried is this computer.
    NotFound,
    /// The charger didn't report this port switching off.
    Unclear(usize),
    /// Stopped before the next port, for this reason.
    Stopped(Refusal),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// The notice: the first port goes off when it ends.
    Starting,
    /// The port is off; watching this computer's power.
    Off {
        port: usize,
        sent: Instant,
    },
    /// Switching the port back on, `attempt` of [`RESTORE_ATTEMPTS`].
    Restoring {
        port: usize,
        attempt: u8,
        sent: Instant,
    },
    /// Back on; waiting for its device to take power again.
    Settling {
        port: usize,
        since: Instant,
    },
    Done(Outcome),
    Canceled,
    /// Switching it back on never confirmed: the port is off.
    StuckOff(usize),
}

/// What the session must do next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Send the port switch write.
    Write { port: usize, on: bool },
    /// The run ended: done, canceled, or stuck off ([`Run::stage`]).
    Ended,
}

/// One switch test.
#[derive(Clone, Debug)]
pub struct Run {
    order: PortOrder,
    auto: bool,
    /// The next port's index in `order`.
    next: usize,
    stage: Stage,
    start_at: Instant,
    /// This computer's power when the port under test went off.
    baseline: PowerState,
    results: [PortResult; PORT_COUNT],
    /// The charger reported the port under test off.
    off_seen: bool,
    /// When the charger last reported the port under test on.
    on_seen: Option<Instant>,
    canceled: bool,
}

impl Run {
    /// A run whose notice starts `now`. `auto`: started without the user
    /// asking (one candidate).
    pub fn new(order: PortOrder, auto: bool, now: Instant) -> Run {
        Run {
            order,
            auto,
            next: 0,
            stage: Stage::Starting,
            start_at: now + if auto { NOTICE_AUTO } else { NOTICE_ASKED },
            baseline: PowerState::default(),
            results: [PortResult::Untested; PORT_COUNT],
            off_seen: false,
            on_seen: None,
            canceled: false,
        }
    }

    #[cfg(test)]
    pub fn stage(&self) -> Stage {
        self.stage
    }

    /// The notice or a port switched off, back on, or settling.
    pub fn active(&self) -> bool {
        matches!(
            self.stage,
            Stage::Starting | Stage::Off { .. } | Stage::Restoring { .. } | Stage::Settling { .. }
        )
    }

    /// A port is switched off (or not yet confirmed back on).
    pub fn port_off(&self) -> Option<usize> {
        match self.stage {
            Stage::Off { port, .. } | Stage::Restoring { port, .. } | Stage::StuckOff(port) => {
                Some(port)
            }
            _ => None,
        }
    }

    /// Read this computer's power often (every [`SAMPLE`]) now.
    pub fn watching(&self) -> bool {
        matches!(self.stage, Stage::Off { .. })
    }

    /// Hold the notice (travel mode is writing): the first port waits.
    pub fn hold(&mut self, now: Instant) {
        if self.stage == Stage::Starting && self.start_at < now + NOTICE_ASKED {
            self.start_at = now + NOTICE_ASKED;
        }
    }

    fn port(&self) -> Option<usize> {
        match self.stage {
            Stage::Off { port, .. }
            | Stage::Restoring { port, .. }
            | Stage::Settling { port, .. } => Some(port),
            _ => None,
        }
    }

    /// A status arrived from the charger (only what it carried, not merged
    /// with earlier ones, so a report is a fresh one).
    pub fn observe(&mut self, now: Instant, status: &Status) {
        let Some(port) = self.port() else { return };
        if let Some(c) = status.controls[port] {
            if c.on {
                self.on_seen = Some(now);
            } else {
                self.off_seen = true;
            }
        }
    }

    /// Move on; call at least every [`SAMPLE`] while [`Run::watching`].
    /// `status`: the charger's status (merged); `power`: this computer's.
    pub fn tick(&mut self, now: Instant, status: &Status, power: &PowerState) -> Option<Step> {
        match self.stage {
            Stage::Starting if now >= self.start_at => self.begin_next(now, status, power),
            Stage::Starting => None,
            Stage::Off { port, sent } => {
                if dropped(&self.baseline, power) {
                    self.results[port] = PortResult::Dropped(now.saturating_duration_since(sent));
                    Some(self.restore(port, now))
                } else if now.saturating_duration_since(sent) >= WATCH {
                    self.results[port] = if self.off_seen {
                        PortResult::NoDrop
                    } else {
                        PortResult::Unclear
                    };
                    Some(self.restore(port, now))
                } else {
                    None
                }
            }
            Stage::Restoring {
                port,
                attempt,
                sent,
            } => {
                if self.on_seen.is_some_and(|t| t >= sent) {
                    self.stage = Stage::Settling { port, since: now };
                    None
                } else if now.saturating_duration_since(sent) >= RESTORE_WAIT {
                    if attempt < RESTORE_ATTEMPTS {
                        self.stage = Stage::Restoring {
                            port,
                            attempt: attempt + 1,
                            sent: now,
                        };
                        Some(Step::Write { port, on: true })
                    } else {
                        self.stage = Stage::StuckOff(port);
                        Some(Step::Ended)
                    }
                } else {
                    None
                }
            }
            Stage::Settling { port, since } => {
                let went = matches!(self.results[port], PortResult::Dropped(_));
                let device_back = status.ports[port].is_some_and(|p| p.active());
                let back = device_back && (!went || power.on_external());
                if back || now.saturating_duration_since(since) >= SETTLE {
                    self.after_port(now, status, power)
                } else {
                    None
                }
            }
            Stage::Done(_) | Stage::Canceled | Stage::StuckOff(_) => None,
        }
    }

    fn restore(&mut self, port: usize, now: Instant) -> Step {
        self.stage = Stage::Restoring {
            port,
            attempt: 1,
            sent: now,
        };
        Step::Write { port, on: true }
    }

    /// A port is back and settled: the result, or the next port.
    fn after_port(&mut self, now: Instant, status: &Status, power: &PowerState) -> Option<Step> {
        if let Some(p) = self.confirmed() {
            self.stage = Stage::Done(Outcome::Confirmed(p));
            return Some(Step::Ended);
        }
        if self.canceled {
            self.stage = Stage::Canceled;
            return Some(Step::Ended);
        }
        self.begin_next(now, status, power)
    }

    /// Switch the next candidate off, or end.
    fn begin_next(&mut self, now: Instant, status: &Status, power: &PowerState) -> Option<Step> {
        while self.next < self.order.len() {
            if let Err(r) = allowed(power) {
                self.stage = Stage::Done(Outcome::Stopped(r));
                return Some(Step::Ended);
            }
            let port = self.order.ports()[self.next];
            self.next += 1;
            if !candidate(status, port) {
                self.results[port] = PortResult::Skipped;
                continue;
            }
            self.baseline = power.clone();
            self.off_seen = false;
            self.on_seen = None;
            self.stage = Stage::Off { port, sent: now };
            return Some(Step::Write { port, on: false });
        }
        let unclear = self
            .order
            .ports()
            .iter()
            .copied()
            .find(|&p| self.results[p] == PortResult::Unclear);
        self.stage = Stage::Done(match unclear {
            Some(p) => Outcome::Unclear(p),
            None => Outcome::NotFound,
        });
        Some(Step::Ended)
    }

    fn confirmed(&self) -> Option<usize> {
        self.order
            .ports()
            .iter()
            .copied()
            .find(|&p| matches!(self.results[p], PortResult::Dropped(_)))
    }

    /// The user canceled: a port that is off goes back on at once.
    pub fn cancel(&mut self, now: Instant) -> Option<Step> {
        match self.stage {
            Stage::Starting => {
                self.stage = Stage::Canceled;
                Some(Step::Ended)
            }
            Stage::Off { port, .. } => {
                self.canceled = true;
                self.results[port] = PortResult::Canceled;
                Some(self.restore(port, now))
            }
            Stage::Restoring { .. } | Stage::Settling { .. } => {
                self.canceled = true;
                None
            }
            _ => None,
        }
    }

    /// Every write switching the port back on failed to send: it is off.
    pub fn restore_failed(&mut self) {
        if let Some(port) = self.port() {
            self.stage = Stage::StuckOff(port);
        }
    }

    pub fn view(&self, now: Instant) -> SwitchView {
        SwitchView {
            stage: self.stage,
            order: self.order,
            auto: self.auto,
            results: self.results,
            // In whole seconds, so the view changes once a second.
            starts_in: Duration::from_secs(
                self.start_at
                    .saturating_duration_since(now)
                    .as_secs_f64()
                    .ceil() as u64,
            ),
        }
    }
}

/// A switch test as the user sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwitchView {
    pub stage: Stage,
    pub order: PortOrder,
    pub auto: bool,
    pub results: [PortResult; PORT_COUNT],
    /// Until the first port goes off, rounded up to whole seconds.
    pub starts_in: Duration,
}

impl SwitchView {
    pub fn active(&self) -> bool {
        matches!(
            self.stage,
            Stage::Starting | Stage::Off { .. } | Stage::Restoring { .. } | Stage::Settling { .. }
        )
    }

    pub fn matched(&self) -> Option<usize> {
        match self.stage {
            Stage::Done(Outcome::Confirmed(p)) => Some(p),
            _ => None,
        }
    }

    pub fn stuck(&self) -> Option<usize> {
        match self.stage {
            Stage::StuckOff(p) => Some(p),
            _ => None,
        }
    }

    /// A port may be off: switched off, or not confirmed back on.
    pub fn port_off(&self) -> Option<usize> {
        match self.stage {
            Stage::Off { port, .. } | Stage::Restoring { port, .. } | Stage::StuckOff(port) => {
                Some(port)
            }
            _ => None,
        }
    }

    /// The banner while it runs.
    pub fn banner(&self) -> String {
        let lead = "Checking which port powers this laptop";
        match self.stage {
            Stage::Starting if self.order.len() == 1 => format!(
                "{lead}: {} will switch off for about a second.",
                self.order.names()
            ),
            Stage::Starting => format!(
                "{lead}: {} will each switch off for about a second, one at a time.",
                self.order.names()
            ),
            Stage::Off { port, .. } => {
                format!("{lead}: {} is off for about a second.", PORT_NAMES[port])
            }
            Stage::Restoring { port, .. } => {
                format!("{lead}: switching {} back on.", PORT_NAMES[port])
            }
            Stage::Settling { port, .. } => {
                format!("{lead}: {} is back on.", PORT_NAMES[port])
            }
            _ => String::new(),
        }
    }

    /// The status row's title.
    pub fn headline(&self) -> String {
        match self.stage {
            Stage::Starting => "Starting".into(),
            Stage::Off { port, .. } => format!("{} switched off", PORT_NAMES[port]),
            Stage::Restoring { port, .. } => format!("Switching {} back on", PORT_NAMES[port]),
            Stage::Settling { port, .. } => format!("{} back on", PORT_NAMES[port]),
            Stage::Done(Outcome::Confirmed(p)) => {
                format!("{} powers this laptop · confirmed", PORT_NAMES[p])
            }
            Stage::Done(_) => "Not detected".into(),
            Stage::Canceled => "Canceled: not detected".into(),
            Stage::StuckOff(p) => format!("{} is still off", PORT_NAMES[p]),
        }
    }

    /// The status row's sentence.
    pub fn detail(&self) -> String {
        match self.stage {
            Stage::Starting => {
                let s = self.starts_in.as_secs_f64().ceil().max(1.0) as u64;
                format!(
                    "{} switches off in {s} s, then this laptop's power source is watched. \
                     Cancel stops it.",
                    self.order.names()
                )
            }
            Stage::Off { .. } => {
                "Watching whether this laptop goes onto battery. Cancel switches it back on at \
                 once."
                    .into()
            }
            Stage::Restoring { attempt, .. } if attempt > 1 => format!(
                "The charger hasn't confirmed it yet; trying again ({attempt} of \
                 {RESTORE_ATTEMPTS})."
            ),
            Stage::Restoring { .. } => "Waiting for the charger to confirm.".into(),
            Stage::Settling { .. } => "Waiting for its device to take power again.".into(),
            Stage::Done(Outcome::Confirmed(p)) => {
                let after = match self.results[p] {
                    PortResult::Dropped(d) => format!(" {:.1} s", d.as_secs_f64()),
                    _ => String::new(),
                };
                format!(
                    "This laptop went onto battery{after} after {} was switched off, and it is \
                     back on.",
                    PORT_NAMES[p]
                )
            }
            Stage::Done(Outcome::NotFound) => {
                let tried = self.tried();
                if tried.is_empty() {
                    "No port supplied power when its turn came.".into()
                } else {
                    format!(
                        "This laptop stayed on external power with {} switched off, so it is on \
                         another port or charger.",
                        tried.names()
                    )
                }
            }
            Stage::Done(Outcome::Unclear(p)) => format!(
                "The charger didn't report {} switching off, so the test can't tell.",
                PORT_NAMES[p]
            ),
            Stage::Done(Outcome::Stopped(r)) => r.text(),
            Stage::Canceled => "Every port is back on. No port is labeled.".into(),
            Stage::StuckOff(p) => format!(
                "Switching it back on didn't work. Turn it on here or with Port {}'s switch.",
                PORT_NAMES[p]
            ),
        }
    }

    /// The ports that were switched off and watched.
    fn tried(&self) -> PortOrder {
        let t: Vec<usize> = self
            .order
            .ports()
            .iter()
            .copied()
            .filter(|&p| matches!(self.results[p], PortResult::NoDrop | PortResult::Dropped(_)))
            .collect();
        PortOrder::new(&t)
    }

    /// One port's result for the Details rows.
    pub fn port_text(&self, port: usize) -> String {
        if !self.order.ports().contains(&port) {
            return "Not switched off: it wasn't supplying power".into();
        }
        match self.results[port] {
            PortResult::Untested if self.port_off() == Some(port) => "Switched off".into(),
            PortResult::Untested => "Not switched off yet".into(),
            PortResult::Dropped(d) => format!(
                "This laptop went onto battery {:.1} s after it was switched off",
                d.as_secs_f64()
            ),
            PortResult::NoDrop => "This laptop stayed on external power with it off".into(),
            PortResult::Unclear => "The charger didn't report it off".into(),
            PortResult::Skipped => "Skipped: it no longer supplied power".into(),
            PortResult::Canceled => "Canceled while it was off".into(),
        }
    }

    /// What to announce when it starts or ends.
    pub fn announcement(&self) -> String {
        match self.stage {
            Stage::Starting => format!("{} Cancel is in the banner.", self.banner()),
            Stage::Off { .. } | Stage::Restoring { .. } | Stage::Settling { .. } => String::new(),
            _ => format!("{}. {}", self.headline(), self.detail()),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use prime_proto::a2687::{PortControl, PortReading};

    pub fn plugged() -> PowerState {
        PowerState {
            ac_online: Some(true),
            online: vec!["AC".into(), "ucsi-source-psy-USBC000:002".into()],
            battery_external: Some(true),
            discharging: false,
            battery_percent: Some(80),
        }
    }

    pub fn unplugged() -> PowerState {
        PowerState {
            ac_online: Some(false),
            online: vec![],
            battery_external: Some(false),
            discharging: true,
            battery_percent: Some(80),
        }
    }

    fn reading(w: f64) -> Option<PortReading> {
        Some(PortReading {
            mode: u8::from(w > 0.0),
            millivolts: if w > 0.0 { 20000 } else { 0 },
            milliamps: (w * 50.0) as u16,
            centiwatts: (w * 100.0) as u16,
        })
    }

    fn control(on: bool) -> Option<PortControl> {
        Some(PortControl {
            on,
            ..PortControl::default()
        })
    }

    /// The charger with these watts per port, every port switched on.
    pub fn status(w: [f64; PORT_COUNT]) -> Status {
        Status {
            ports: w.map(reading),
            controls: [control(true); PORT_COUNT],
            ..Status::default()
        }
    }

    /// A status push carrying only one port's switch.
    pub fn switch_report(port: usize, on: bool) -> Status {
        let mut s = Status::default();
        s.controls[port] = control(on);
        s
    }

    fn ms(t0: Instant, ms: u64) -> Instant {
        t0 + Duration::from_millis(ms)
    }

    #[test]
    fn allowed_only_on_external_power_with_a_charged_battery() {
        assert_eq!(allowed(&plugged()), Ok(()));
        // "Not charging": held at its charge limit on AC.
        let held = PowerState {
            battery_external: Some(true),
            ..plugged()
        };
        assert_eq!(allowed(&held), Ok(()));
        let desktop = PowerState {
            battery_external: None,
            battery_percent: None,
            ..plugged()
        };
        assert_eq!(allowed(&desktop), Err(Refusal::NoBattery));
        let low = PowerState {
            battery_percent: Some(19),
            ..plugged()
        };
        assert_eq!(allowed(&low), Err(Refusal::LowBattery));
        let unknown_level = PowerState {
            battery_percent: None,
            ..plugged()
        };
        assert_eq!(allowed(&unknown_level), Err(Refusal::LowBattery));
        assert_eq!(allowed(&unplugged()), Err(Refusal::NotOnExternal));
        assert_eq!(allowed(&PowerState::default()), Err(Refusal::NoSignal));
        assert!(Refusal::NoSignal
            .text()
            .contains("doesn't report when it's unplugged"));
    }

    #[test]
    fn any_signal_is_the_drop() {
        let before = plugged();
        assert!(!dropped(&before, &plugged()));
        assert!(dropped(&before, &unplugged()));
        // Only the in-use UCSI port went offline.
        let mut ucsi = plugged();
        ucsi.online.retain(|n| n == "AC");
        assert!(dropped(&before, &ucsi));
        // Only AC.
        let mut ac = plugged();
        ac.online.retain(|n| n != "AC");
        assert!(dropped(&before, &ac));
        // Only the battery.
        let bat = PowerState {
            discharging: true,
            ..plugged()
        };
        assert!(dropped(&before, &bat));
        // A supply coming online is not a drop.
        let mut more = plugged();
        more.online.push("ucsi-source-psy-USBC000:001".into());
        assert!(!dropped(&before, &more));
    }

    #[test]
    fn planner() {
        let p = plugged();
        // One port supplying power: automatic.
        let one = status([60.0, 0.0, 0.0]);
        assert_eq!(plan(&one, &p, true, None), Plan::Auto(PortOrder::new(&[0])));
        // Several: ask, highest watts first.
        let three = status([18.0, 60.0, 5.0]);
        assert_eq!(
            plan(&three, &p, true, None),
            Plan::Ask(PortOrder::new(&[1, 0, 2]))
        );
        // Equal watts: the load test's score decides.
        let even = status([30.0, 30.0, 0.0]);
        let mut scores = [PortScore::default(); PORT_COUNT];
        scores[1].confidence = 0.4;
        assert_eq!(
            plan(&even, &p, true, Some(&scores)),
            Plan::Ask(PortOrder::new(&[1, 0]))
        );
        // A port the user switched off is never a candidate.
        let mut off = status([60.0, 18.0, 0.0]);
        off.controls[1] = control(false);
        assert_eq!(plan(&off, &p, true, None), Plan::Auto(PortOrder::new(&[0])));
        // A port whose switch isn't reported can't be confirmed back on.
        let mut unknown = status([60.0, 0.0, 0.0]);
        unknown.controls[0] = None;
        assert_eq!(plan(&unknown, &p, true, None), Plan::NoCandidate);
        assert_eq!(plan(&status([0.0; 3]), &p, true, None), Plan::NoCandidate);
        // Never without a battery, on battery, low, or read-only.
        let desktop = PowerState {
            battery_external: None,
            ..p.clone()
        };
        assert_eq!(
            plan(&one, &desktop, true, None),
            Plan::Refused(Refusal::NoBattery)
        );
        assert_eq!(
            plan(&one, &unplugged(), true, None),
            Plan::Refused(Refusal::NotOnExternal)
        );
        assert_eq!(
            plan(&one, &p, false, None),
            Plan::Refused(Refusal::ReadOnly)
        );
        assert_eq!(PortOrder::new(&[1, 0, 2]).names(), "C2, C1, and C3");
        assert_eq!(PortOrder::new(&[2, 0]).names(), "C3 and C1");
    }

    #[test]
    fn offers() {
        let o = PortOrder::new(&[0, 1]);
        assert_eq!(offer(false, Plan::Ask(o)), Offer::Find(o));
        assert_eq!(offer(false, Plan::Auto(o)), Offer::Find(o));
        assert_eq!(offer(true, Plan::Ask(o)), Offer::None);
        assert_eq!(
            offer(false, Plan::Refused(Refusal::NoSignal)),
            Offer::Unavailable(Refusal::NoSignal)
        );
        assert_eq!(
            offer(false, Plan::Refused(Refusal::NotOnExternal)),
            Offer::None
        );
        assert_eq!(offer(false, Plan::NoCandidate), Offer::None);
    }

    /// The laptop on C1, alone on the charger: C1 goes off after the
    /// notice, the laptop goes onto battery 400 ms later, C1 goes straight
    /// back on, is confirmed, and C1 is this computer.
    #[test]
    fn drop_confirms_the_port() {
        let t0 = Instant::now();
        let st = status([60.0, 0.0, 0.0]);
        let mut r = Run::new(PortOrder::new(&[0]), true, t0);
        assert!(r
            .view(t0)
            .banner()
            .contains("C1 will switch off for about a second"));
        assert_eq!(r.tick(ms(t0, 1000), &st, &plugged()), None, "the notice");
        assert_eq!(
            r.tick(ms(t0, 3000), &st, &plugged()),
            Some(Step::Write { port: 0, on: false })
        );
        assert!(r.watching());
        r.observe(ms(t0, 3150), &switch_report(0, false));
        assert_eq!(r.tick(ms(t0, 3200), &st, &plugged()), None);
        let mut off = st.clone();
        off.ports[0] = reading(0.0);
        assert_eq!(
            r.tick(ms(t0, 3400), &off, &unplugged()),
            Some(Step::Write { port: 0, on: true })
        );
        assert_eq!(r.port_off(), Some(0), "until confirmed");
        assert_eq!(r.tick(ms(t0, 3600), &off, &unplugged()), None);
        r.observe(ms(t0, 3700), &switch_report(0, true));
        assert_eq!(r.tick(ms(t0, 3800), &off, &unplugged()), None);
        assert_eq!(r.port_off(), None);
        // Settles when the laptop takes power again.
        assert_eq!(r.tick(ms(t0, 5000), &off, &unplugged()), None);
        assert_eq!(r.tick(ms(t0, 6000), &st, &plugged()), Some(Step::Ended));
        assert_eq!(r.stage(), Stage::Done(Outcome::Confirmed(0)));
        let v = r.view(ms(t0, 6000));
        assert_eq!(v.matched(), Some(0));
        assert_eq!(v.headline(), "C1 powers this laptop · confirmed");
        assert_eq!(
            v.detail(),
            "This laptop went onto battery 0.4 s after C1 was switched off, and it is back on."
        );
        assert!(v.port_text(0).contains("0.4 s"));
    }

    /// No drop within 2 s: back on, and the next port is tried; the first
    /// match stops the run.
    #[test]
    fn no_drop_moves_on_and_stops_at_the_first_match() {
        let t0 = Instant::now();
        let st = status([60.0, 45.0, 0.0]);
        let mut r = Run::new(PortOrder::new(&[0, 1]), false, t0);
        assert!(r
            .view(t0)
            .banner()
            .contains("C1 and C2 will each switch off"));
        assert_eq!(
            r.tick(ms(t0, 1000), &st, &plugged()),
            Some(Step::Write { port: 0, on: false })
        );
        r.observe(ms(t0, 1100), &switch_report(0, false));
        assert_eq!(r.tick(ms(t0, 2800), &st, &plugged()), None);
        assert_eq!(
            r.tick(ms(t0, 3000), &st, &plugged()),
            Some(Step::Write { port: 0, on: true }),
            "at most 2 s off"
        );
        r.observe(ms(t0, 3200), &switch_report(0, true));
        assert_eq!(r.tick(ms(t0, 3200), &st, &plugged()), None);
        // The phone takes power again: C2 next.
        assert_eq!(
            r.tick(ms(t0, 3400), &st, &plugged()),
            Some(Step::Write { port: 1, on: false })
        );
        r.observe(ms(t0, 3500), &switch_report(1, false));
        assert_eq!(
            r.tick(ms(t0, 4600), &st, &unplugged()),
            Some(Step::Write { port: 1, on: true })
        );
        r.observe(ms(t0, 4700), &switch_report(1, true));
        r.tick(ms(t0, 4800), &st, &unplugged());
        assert_eq!(r.tick(ms(t0, 5800), &st, &plugged()), Some(Step::Ended));
        assert_eq!(r.stage(), Stage::Done(Outcome::Confirmed(1)));
        let v = r.view(ms(t0, 5800));
        assert_eq!(v.results[0], PortResult::NoDrop);
        assert!(v.port_text(0).contains("stayed on external power"));

        // Neither port: not found.
        let mut r = Run::new(PortOrder::new(&[0]), true, t0);
        r.tick(ms(t0, 3000), &st, &plugged());
        r.observe(ms(t0, 3100), &switch_report(0, false));
        assert!(r.tick(ms(t0, 5000), &st, &plugged()).is_some());
        r.observe(ms(t0, 5100), &switch_report(0, true));
        r.tick(ms(t0, 5100), &st, &plugged());
        assert_eq!(r.tick(ms(t0, 5300), &st, &plugged()), Some(Step::Ended));
        assert_eq!(r.stage(), Stage::Done(Outcome::NotFound));
        assert!(r
            .view(t0)
            .detail()
            .contains("stayed on external power with C1 switched off"));
    }

    /// The charger never reports the port off: nothing is concluded.
    #[test]
    fn unreported_switch_is_unclear() {
        let t0 = Instant::now();
        let st = status([60.0, 0.0, 0.0]);
        let mut r = Run::new(PortOrder::new(&[0]), true, t0);
        r.tick(ms(t0, 3000), &st, &plugged());
        assert!(r.tick(ms(t0, 5000), &st, &plugged()).is_some());
        r.observe(ms(t0, 5100), &switch_report(0, true));
        r.tick(ms(t0, 5100), &st, &plugged());
        r.tick(ms(t0, 5200), &st, &plugged());
        assert_eq!(r.stage(), Stage::Done(Outcome::Unclear(0)));
    }

    /// Switching back on is written again until the charger confirms it,
    /// and after three tries the port is reported off.
    #[test]
    fn restore_retries_then_reports_the_port_off() {
        let t0 = Instant::now();
        let st = status([60.0, 0.0, 0.0]);
        let mut r = Run::new(PortOrder::new(&[0]), true, t0);
        r.tick(ms(t0, 3000), &st, &plugged());
        r.observe(ms(t0, 3100), &switch_report(0, false));
        assert_eq!(
            r.tick(ms(t0, 3300), &st, &unplugged()),
            Some(Step::Write { port: 0, on: true })
        );
        // A stale "on" from before the write does not count.
        r.observe(ms(t0, 3200), &switch_report(0, true));
        assert_eq!(
            r.tick(ms(t0, 4800), &st, &unplugged()),
            Some(Step::Write { port: 0, on: true })
        );
        assert!(r.view(t0).detail().contains("2 of 3"));
        assert_eq!(
            r.tick(ms(t0, 6300), &st, &unplugged()),
            Some(Step::Write { port: 0, on: true })
        );
        assert_eq!(r.tick(ms(t0, 7800), &st, &unplugged()), Some(Step::Ended));
        assert_eq!(r.stage(), Stage::StuckOff(0));
        let v = r.view(t0);
        assert_eq!(v.stuck(), Some(0));
        assert_eq!(v.headline(), "C1 is still off");

        // Every write failing to send: off at once.
        let mut r = Run::new(PortOrder::new(&[0]), true, t0);
        r.tick(ms(t0, 3000), &st, &plugged());
        r.tick(ms(t0, 3300), &st, &unplugged());
        r.restore_failed();
        assert_eq!(r.stage(), Stage::StuckOff(0));
    }

    /// Cancel: in the notice nothing is switched; with a port off it goes
    /// straight back on and the run ends canceled once confirmed.
    #[test]
    fn cancel() {
        let t0 = Instant::now();
        let st = status([60.0, 0.0, 0.0]);
        let mut r = Run::new(PortOrder::new(&[0]), true, t0);
        assert_eq!(r.cancel(ms(t0, 500)), Some(Step::Ended));
        assert_eq!(r.stage(), Stage::Canceled);
        assert_eq!(r.tick(ms(t0, 3000), &st, &plugged()), None);

        let mut r = Run::new(PortOrder::new(&[0, 1]), false, t0);
        r.tick(ms(t0, 1000), &st, &plugged());
        assert_eq!(
            r.cancel(ms(t0, 1200)),
            Some(Step::Write { port: 0, on: true })
        );
        r.observe(ms(t0, 1300), &switch_report(0, true));
        r.tick(ms(t0, 1300), &st, &plugged());
        assert_eq!(r.tick(ms(t0, 1500), &st, &plugged()), Some(Step::Ended));
        assert_eq!(r.stage(), Stage::Canceled, "C2 is never switched off");
    }

    /// The next port is skipped when it stopped supplying power, and the
    /// run stops when this computer is no longer allowed (battery low).
    #[test]
    fn rechecks_before_each_port() {
        let t0 = Instant::now();
        let st = status([60.0, 45.0, 0.0]);
        let mut r = Run::new(PortOrder::new(&[0, 1]), false, t0);
        r.tick(ms(t0, 1000), &st, &plugged());
        r.observe(ms(t0, 1100), &switch_report(0, false));
        r.tick(ms(t0, 3000), &st, &plugged());
        r.observe(ms(t0, 3100), &switch_report(0, true));
        r.tick(ms(t0, 3100), &st, &plugged());
        let phone_gone = status([60.0, 0.0, 0.0]);
        assert_eq!(
            r.tick(ms(t0, 3300), &phone_gone, &plugged()),
            Some(Step::Ended)
        );
        assert_eq!(r.view(t0).results[1], PortResult::Skipped);
        assert_eq!(r.stage(), Stage::Done(Outcome::NotFound));

        let mut r = Run::new(PortOrder::new(&[0]), true, t0);
        let low = PowerState {
            battery_percent: Some(10),
            ..plugged()
        };
        assert_eq!(r.tick(ms(t0, 3000), &st, &low), Some(Step::Ended));
        assert_eq!(
            r.stage(),
            Stage::Done(Outcome::Stopped(Refusal::LowBattery))
        );
    }
}
