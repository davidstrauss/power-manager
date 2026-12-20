//! Which charger port powers this computer.
//!
//! Passive first: on mains power, if exactly one port is active, or exactly
//! one port delivers 15 V or more, that port is probably this computer.
//! Otherwise a short load pulse: every core busy-spins for a moment and the
//! port whose power rises with it, and falls back after, is this computer.
//!
//! The decisions ([`Detector`], [`correlate`], [`passive_guess`]) are pure and
//! take time as an argument; [`read_power`] reads `/sys/class/power_supply`
//! and [`load_pulse`] spins the CPU.

use crate::model::ThisComputer;
use prime_proto::a2687::{Status, PORT_COUNT};
use std::path::Path;
use std::time::{Duration, Instant};

/// How long the processor is loaded.
pub const PULSE: Duration = Duration::from_millis(2500);
/// How long to keep watching after the pulse, for the fall.
pub const SETTLE: Duration = Duration::from_secs(4);
/// At most one pulse per this long (the immediate retry excepted).
pub const MIN_PULSE_INTERVAL: Duration = Duration::from_secs(180);
/// The rise that counts as following the load.
pub const MIN_RISE_WATTS: f64 = 5.0;
/// A rise must show within this long of the pulse's start.
pub const RISE_WITHIN_SECS: f64 = 2.0;
/// Below this battery percentage, no pulse.
pub const LOW_BATTERY: u8 = 20;
/// Ports at or above this voltage are laptop-class.
pub const LAPTOP_MILLIVOLTS: u16 = 15_000;

/// This computer's power state from sysfs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PowerState {
    /// `Some(true)` when any mains or USB supply reports `online=1`;
    /// `None` when there is no such supply.
    pub ac_online: Option<bool>,
    /// Lowest battery capacity in percent, when there is a battery.
    pub battery_percent: Option<u8>,
}

impl PowerState {
    pub fn on_mains(&self) -> bool {
        self.ac_online == Some(true)
    }

    /// A load pulse is allowed: on mains, and the battery is not low.
    pub fn pulse_allowed(&self) -> bool {
        self.on_mains() && self.battery_percent.is_none_or(|b| b >= LOW_BATTERY)
    }
}

fn read_trim(p: &Path) -> Option<String> {
    std::fs::read_to_string(p)
        .ok()
        .map(|s| s.trim().to_string())
}

/// Read `dir` (normally `/sys/class/power_supply`).
///
/// On some laptops (the ThinkPad T16, for one) the UCSI supply reports a
/// fixed 5 V / 3 A whatever is negotiated, and the battery's `power_now`
/// reads 0 when full, so only `online` and `capacity` are used.
pub fn read_power(dir: &Path) -> PowerState {
    let mut s = PowerState::default();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return s;
    };
    for e in entries.flatten() {
        let p = e.path();
        match read_trim(&p.join("type")).as_deref() {
            Some("Mains") | Some("USB") => {
                if let Some(o) = read_trim(&p.join("online")) {
                    let on = o == "1";
                    s.ac_online = Some(s.ac_online.unwrap_or(false) || on);
                }
            }
            Some("Battery") => {
                // Peripheral batteries (mice, headsets) say scope=Device.
                if read_trim(&p.join("scope")).as_deref() == Some("Device") {
                    continue;
                }
                if let Some(c) = read_trim(&p.join("capacity")).and_then(|c| c.parse::<u8>().ok()) {
                    s.battery_percent = Some(s.battery_percent.map_or(c, |b| b.min(c)));
                }
            }
            _ => {}
        }
    }
    s
}

/// The passive guess, if any.
pub fn passive_guess(status: &Status, power: &PowerState) -> Option<usize> {
    if !power.on_mains() {
        return None;
    }
    let active: Vec<usize> = (0..PORT_COUNT)
        .filter(|&i| status.ports[i].is_some_and(|p| p.active()))
        .collect();
    if active.len() == 1 {
        return Some(active[0]);
    }
    let high: Vec<usize> = active
        .iter()
        .copied()
        .filter(|&i| status.ports[i].is_some_and(|p| p.millivolts >= LAPTOP_MILLIVOLTS))
        .collect();
    (high.len() == 1).then(|| high[0])
}

/// Per-port power in watts at one moment.
pub type Sample = [Option<f64>; PORT_COUNT];

pub fn sample(status: &Status) -> Sample {
    std::array::from_fn(|i| status.ports[i].map(|p| p.watts()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Correlation {
    Port(usize),
    /// More than one port followed the load, or one rose and did not fall.
    Ambiguous,
    /// No port followed the load.
    NoMatch,
}

fn mean(v: impl Iterator<Item = f64>) -> Option<f64> {
    let (n, sum) = v.fold((0u32, 0.0), |(n, s), x| (n + 1, s + x));
    (n > 0).then(|| sum / f64::from(n))
}

/// Correlate per-port power with a load pulse. `samples` are `(seconds
/// relative to the pulse's start, power)`; the pulse lasted `pulse_secs`.
///
/// A port follows the load when, against its mean in the 3 s before the
/// pulse, it rises by [`MIN_RISE_WATTS`] within [`RISE_WITHIN_SECS`] of the
/// start, and after the pulse (from 0.5 s past its end) falls back by at
/// least half of that rise.
pub fn correlate(samples: &[(f64, Sample)], pulse_secs: f64) -> Correlation {
    let mut followed = Vec::new();
    let mut rose_only = false;
    for port in 0..PORT_COUNT {
        let at = |lo: f64, hi: f64| {
            samples
                .iter()
                .filter(move |(t, _)| *t >= lo && *t < hi)
                .filter_map(move |(_, s)| s[port])
        };
        let Some(base) = mean(at(-3.0, 0.0)) else {
            continue;
        };
        let peak = at(0.0, RISE_WITHIN_SECS + 1e-9).fold(f64::NEG_INFINITY, f64::max);
        let rise = peak - base;
        if rise < MIN_RISE_WATTS {
            continue;
        }
        match mean(at(pulse_secs + 0.5, f64::INFINITY)) {
            Some(after) if after <= base + rise / 2.0 => followed.push(port),
            _ => rose_only = true,
        }
    }
    match (followed.as_slice(), rose_only) {
        ([p], false) => Correlation::Port(*p),
        ([], false) => Correlation::NoMatch,
        _ => Correlation::Ambiguous,
    }
}

/// What the session should do next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Nothing,
    /// Show this (and remember it when confirmed or cleared).
    Show(Option<ThisComputer>),
    /// Run a load pulse and report it with [`Detector::on_pulse`].
    Pulse,
}

/// Decides when to guess, when to pulse and what to show, for one charger.
#[derive(Debug)]
pub struct Detector {
    enabled: bool,
    /// From an earlier session; trusted on the first status if its port is
    /// active.
    cached: Option<ThisComputer>,
    shown: Option<ThisComputer>,
    last_active: Option<[bool; PORT_COUNT]>,
    last_mains: Option<bool>,
    last_pulse: Option<Instant>,
    pulsing: bool,
    retried: bool,
    /// A recheck is due but was held back by the pulse rate limit.
    pending: bool,
}

impl Detector {
    pub fn new(enabled: bool, cached: Option<ThisComputer>) -> Self {
        Detector {
            enabled,
            cached,
            shown: None,
            last_active: None,
            last_mains: None,
            last_pulse: None,
            pulsing: false,
            retried: false,
            pending: false,
        }
    }

    #[cfg(test)]
    pub fn shown(&self) -> Option<ThisComputer> {
        self.shown
    }

    fn show(&mut self, v: Option<ThisComputer>) -> Action {
        if self.shown == v {
            Action::Nothing
        } else {
            self.shown = v;
            Action::Show(v)
        }
    }

    fn may_pulse(&self, now: Instant) -> bool {
        self.last_pulse
            .is_none_or(|t| now.duration_since(t) >= MIN_PULSE_INTERVAL)
    }

    pub fn set_enabled(&mut self, on: bool) -> Action {
        self.enabled = on;
        // Recheck from scratch on the next status.
        self.last_active = None;
        if on {
            Action::Nothing
        } else {
            self.show(None)
        }
    }

    /// A new status arrived.
    pub fn on_status(&mut self, status: &Status, power: &PowerState, now: Instant) -> Action {
        if !self.enabled || self.pulsing {
            return Action::Nothing;
        }
        let active: [bool; PORT_COUNT] =
            std::array::from_fn(|i| status.ports[i].is_some_and(|p| p.active()));
        let mains = power.on_mains();
        let first = self.last_active.is_none();
        let changed = self.last_active != Some(active) || self.last_mains != Some(mains);
        self.last_active = Some(active);
        self.last_mains = Some(mains);
        if !mains {
            self.pending = false;
            return self.show(None);
        }
        if !changed && !(self.pending && self.may_pulse(now)) {
            return Action::Nothing;
        }
        self.pending = false;
        if first {
            if let Some(c) = self.cached.filter(|c| c.confirmed && active[c.port]) {
                return self.show(Some(c));
            }
        }
        if let Some(p) = passive_guess(status, power) {
            // Keep a confirmed result for the same port.
            let confirmed = self.shown.is_some_and(|s| s.port == p && s.confirmed)
                || self.cached.is_some_and(|c| c.port == p && c.confirmed);
            return self.show(Some(ThisComputer { port: p, confirmed }));
        }
        if !active.iter().any(|&a| a) {
            return self.show(None);
        }
        if power.pulse_allowed() {
            if self.may_pulse(now) {
                self.pulsing = true;
                self.retried = false;
                self.last_pulse = Some(now);
                return Action::Pulse;
            }
            self.pending = true;
        }
        // Keep what is shown while its port is still active.
        let keep = self.shown.filter(|s| active[s.port]);
        self.show(keep)
    }

    /// A pulse finished with this result.
    pub fn on_pulse(&mut self, c: Correlation, now: Instant) -> Action {
        self.pulsing = false;
        match c {
            Correlation::Port(p) => {
                let v = ThisComputer {
                    port: p,
                    confirmed: true,
                };
                self.cached = Some(v);
                self.show(Some(v))
            }
            Correlation::Ambiguous if !self.retried => {
                self.retried = true;
                self.pulsing = true;
                self.last_pulse = Some(now);
                Action::Pulse
            }
            Correlation::Ambiguous | Correlation::NoMatch => self.show(None),
        }
    }
}

/// Busy-spin every core for `dur` on plain threads. Returns at once.
pub fn load_pulse(dur: Duration) {
    let n = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let end = Instant::now() + dur;
    for _ in 0..n {
        let _ = std::thread::Builder::new()
            .name("load-pulse".into())
            .spawn(move || {
                let mut x = 1u64;
                while Instant::now() < end {
                    for _ in 0..20_000 {
                        x = std::hint::black_box(
                            x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1),
                        );
                    }
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prime_proto::a2687::PortReading;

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

    fn status(p: [(u16, f64); 3]) -> Status {
        Status {
            ports: p.map(|(mv, w)| port(mv, w)),
            ..Default::default()
        }
    }

    const MAINS: PowerState = PowerState {
        ac_online: Some(true),
        battery_percent: Some(80),
    };

    #[test]
    fn passive() {
        let s = status([(0, 0.0), (20000, 40.0), (0, 0.0)]);
        assert_eq!(passive_guess(&s, &MAINS), Some(1));
        let s = status([(5000, 5.0), (20000, 40.0), (9000, 10.0)]);
        assert_eq!(passive_guess(&s, &MAINS), Some(1), "only one at 15 V+");
        let s = status([(20000, 30.0), (20000, 40.0), (0, 0.0)]);
        assert_eq!(passive_guess(&s, &MAINS), None);
        let battery = PowerState {
            ac_online: Some(false),
            battery_percent: Some(80),
        };
        let s = status([(0, 0.0), (20000, 40.0), (0, 0.0)]);
        assert_eq!(passive_guess(&s, &battery), None);
        assert_eq!(passive_guess(&s, &PowerState::default()), None);
    }

    #[test]
    fn pulse_rules() {
        assert!(MAINS.pulse_allowed());
        assert!(!PowerState {
            ac_online: Some(true),
            battery_percent: Some(10)
        }
        .pulse_allowed());
        assert!(PowerState {
            ac_online: Some(true),
            battery_percent: None
        }
        .pulse_allowed());
        assert!(!PowerState {
            ac_online: Some(false),
            battery_percent: Some(90)
        }
        .pulse_allowed());
    }

    /// 1 Hz samples from -3 s to +7 s; `f(port, t)` gives the power.
    fn trace(f: impl Fn(usize, f64) -> Option<f64>) -> Vec<(f64, Sample)> {
        (-3..=7)
            .map(|t| {
                let t = f64::from(t) + 0.2;
                (t, std::array::from_fn(|p| f(p, t)))
            })
            .collect()
    }

    #[test]
    fn correlation() {
        let pulse = PULSE.as_secs_f64();
        // C2 follows the load; C1 is steady.
        let s = trace(|p, t| {
            Some(match p {
                0 => 30.0,
                1 if (0.0..pulse).contains(&t) => 60.0,
                1 => 35.0,
                _ => 0.0,
            })
        });
        assert_eq!(correlate(&s, pulse), Correlation::Port(1));
        // Both rise and fall: ambiguous.
        let s = trace(|p, t| {
            Some(if p < 2 && (0.0..pulse).contains(&t) {
                50.0
            } else {
                20.0
            })
        });
        assert_eq!(correlate(&s, pulse), Correlation::Ambiguous);
        // A rise that stays (something else plugged in): ambiguous.
        let s = trace(|p, t| Some(if p == 0 && t > 0.0 { 50.0 } else { 20.0 }));
        assert_eq!(correlate(&s, pulse), Correlation::Ambiguous);
        // Too small a rise: no match.
        let s = trace(|p, t| {
            Some(if p == 0 && (0.0..pulse).contains(&t) {
                23.0
            } else {
                20.0
            })
        });
        assert_eq!(correlate(&s, pulse), Correlation::NoMatch);
        // A rise only after 2 s does not count.
        let s = trace(|p, t| {
            Some(if p == 0 && (2.1..pulse + 0.4).contains(&t) {
                60.0
            } else {
                20.0
            })
        });
        assert_eq!(correlate(&s, pulse), Correlation::NoMatch);
        // Ports without data are skipped.
        let s = trace(|p, t| {
            (p == 2).then_some(if (0.0..pulse).contains(&t) {
                45.0
            } else {
                15.0
            })
        });
        assert_eq!(correlate(&s, pulse), Correlation::Port(2));
        assert_eq!(correlate(&[], pulse), Correlation::NoMatch);
    }

    #[test]
    fn detector_passive_and_cache() {
        let t0 = Instant::now();
        let one = status([(0, 0.0), (20000, 40.0), (0, 0.0)]);
        let mut d = Detector::new(true, None);
        assert_eq!(
            d.on_status(&one, &MAINS, t0),
            Action::Show(Some(ThisComputer {
                port: 1,
                confirmed: false
            }))
        );
        // nothing changed: nothing to do
        assert_eq!(d.on_status(&one, &MAINS, t0), Action::Nothing);
        // unplugged from mains: cleared
        let battery = PowerState {
            ac_online: Some(false),
            ..MAINS
        };
        assert_eq!(d.on_status(&one, &battery, t0), Action::Show(None));
        // back on mains: rechecked
        assert!(matches!(
            d.on_status(&one, &MAINS, t0),
            Action::Show(Some(_))
        ));

        // a confirmed cached port is trusted on connect, without a pulse
        let two = status([(20000, 30.0), (20000, 40.0), (0, 0.0)]);
        let cached = ThisComputer {
            port: 0,
            confirmed: true,
        };
        let mut d = Detector::new(true, Some(cached));
        assert_eq!(d.on_status(&two, &MAINS, t0), Action::Show(Some(cached)));
        // but not when that port is idle
        let mut d = Detector::new(true, Some(cached));
        assert_eq!(
            d.on_status(&one, &MAINS, t0),
            Action::Show(Some(ThisComputer {
                port: 1,
                confirmed: false
            }))
        );
        // disabled: nothing, and switching off clears
        let mut d = Detector::new(false, None);
        assert_eq!(d.on_status(&one, &MAINS, t0), Action::Nothing);
        let mut d = Detector::new(true, None);
        d.on_status(&one, &MAINS, t0);
        assert_eq!(d.set_enabled(false), Action::Show(None));
    }

    #[test]
    fn detector_pulses() {
        let t0 = Instant::now();
        let two = status([(20000, 30.0), (20000, 40.0), (0, 0.0)]);
        let mut d = Detector::new(true, None);
        assert_eq!(d.on_status(&two, &MAINS, t0), Action::Pulse);
        // statuses during the pulse are ignored
        assert_eq!(d.on_status(&two, &MAINS, t0), Action::Nothing);
        // ambiguous: one retry, then give up
        assert_eq!(d.on_pulse(Correlation::Ambiguous, t0), Action::Pulse);
        assert_eq!(d.on_pulse(Correlation::Ambiguous, t0), Action::Nothing);
        assert_eq!(d.shown(), None);

        // rate limit: a change soon after does not pulse again ...
        let three = status([(20000, 30.0), (20000, 40.0), (20000, 20.0)]);
        let t1 = t0 + Duration::from_secs(30);
        assert_eq!(d.on_status(&three, &MAINS, t1), Action::Nothing);
        // ... until the interval has passed
        let t2 = t0 + MIN_PULSE_INTERVAL + Duration::from_secs(1);
        assert_eq!(d.on_status(&three, &MAINS, t2), Action::Pulse);
        let found = ThisComputer {
            port: 2,
            confirmed: true,
        };
        assert_eq!(
            d.on_pulse(Correlation::Port(2), t2),
            Action::Show(Some(found))
        );

        // no pulse on a low battery
        let low = PowerState {
            ac_online: Some(true),
            battery_percent: Some(5),
        };
        let mut d = Detector::new(true, None);
        assert_eq!(d.on_status(&two, &low, t0), Action::Nothing);
    }

    #[test]
    fn sysfs() {
        let d = tempfile::tempdir().unwrap();
        let mk = |name: &str, files: &[(&str, &str)]| {
            let p = d.path().join(name);
            std::fs::create_dir(&p).unwrap();
            for (f, v) in files {
                std::fs::write(p.join(f), format!("{v}\n")).unwrap();
            }
        };
        mk("AC", &[("type", "Mains"), ("online", "0")]);
        mk(
            "ucsi-source-psy-USBC000:001",
            &[("type", "USB"), ("online", "1"), ("voltage_now", "5000000")],
        );
        mk(
            "BAT0",
            &[("type", "Battery"), ("capacity", "100"), ("power_now", "0")],
        );
        mk(
            "hidpp_battery_0",
            &[("type", "Battery"), ("scope", "Device"), ("capacity", "5")],
        );
        let s = read_power(d.path());
        assert_eq!(
            s,
            PowerState {
                ac_online: Some(true),
                battery_percent: Some(100)
            }
        );
        assert_eq!(read_power(&d.path().join("missing")), PowerState::default());
    }
}
