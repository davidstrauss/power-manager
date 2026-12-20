//! The load test that finds which charger port powers this computer.
//!
//! The processor is loaded in [`STEPS`] steps ([`STEP_ON`] busy, then
//! [`STEP_OFF`] idle) after a [`LEAD_IN`] that gives the baseline. Each port's
//! readings (1 Hz, from the charger's status pushes) are compared with the
//! load as it actually ran:
//!
//! * **Correlation** (Pearson's r) between the port's watts and the load
//!   reference: the share of the second before each reading during which
//!   the load was on (the charger's reading covers roughly the last second).
//!   r measures how far the rise stands out from the port's own noise: with
//!   the residual noise σ and a rise of b watts, r ≈ 0.82 when b = 3σ and
//!   r ≈ 0.69 when b = 2σ.
//! * **Rise**: the fitted rise in watts at full load, against
//!   [`MIN_RISE_WATTS`]. A laptop's draw rises by 5–30 W under full load; a
//!   phone's or an idle port's readings move well under 1 W.
//! * **Steps**: how many load steps the port rose with, by at least
//!   [`MIN_STEP_WATTS`] and twice its noise ([`STEP_NOISE_FACTOR`]) over
//!   the idle readings around that step.
//!
//! The confidence is `max(r, 0) × min(rise / 5 W, 1) × steps risen / 3`: a
//! port needs a clean, large rise that comes and goes with every step to
//! score high. A port is labelled only at [`LABEL_AT`] (80 %) or more, and
//! only when no other port reaches [`RIVAL_AT`] (50 %). Missing even one step
//! caps the confidence at 67 %, so a label always means all three steps.
//!
//! Everything here is pure and takes time as an argument; [`Load`] is the
//! one part that spins the processor.

use prime_proto::a2687::{Status, PORT_COUNT, PORT_NAMES};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Baseline readings before the first step (and the user's warning time).
pub const LEAD_IN: Duration = Duration::from_secs(3);
/// Load steps per test.
pub const STEPS: usize = 3;
/// How long each step loads the processor.
pub const STEP_ON: Duration = Duration::from_secs(2);
/// How long the processor rests after each step.
pub const STEP_OFF: Duration = Duration::from_secs(3);
/// The rise at full load that counts in full towards the confidence.
pub const MIN_RISE_WATTS: f64 = 5.0;
/// A step counts as followed when the port rose this much with it ...
pub const MIN_STEP_WATTS: f64 = 2.5;
/// ... and by at least this many times its noise.
pub const STEP_NOISE_FACTOR: f64 = 2.0;
/// Readings under this are an idle port.
pub const IDLE_WATTS: f64 = 0.5;
/// The confidence a port needs to be labelled "This Computer".
pub const LABEL_AT: f64 = 0.80;
/// Another port at this confidence or more makes the test inconclusive.
pub const RIVAL_AT: f64 = 0.50;

/// The whole schedule from the first step's start, in seconds.
pub fn schedule_secs() -> f64 {
    STEPS as f64 * (STEP_ON + STEP_OFF).as_secs_f64()
}

/// Whether the schedule has the load on `secs` after the first step began.
#[cfg_attr(not(test), allow(dead_code))]
pub fn scheduled_on(secs: f64) -> bool {
    let period = (STEP_ON + STEP_OFF).as_secs_f64();
    secs >= 0.0 && secs < schedule_secs() && secs.rem_euclid(period) < STEP_ON.as_secs_f64()
}

/// Per-port power in watts at one moment.
pub type Sample = [Option<f64>; PORT_COUNT];

pub fn sample(status: &Status) -> Sample {
    std::array::from_fn(|i| status.ports[i].map(|p| p.watts()))
}

/// When the load was on: `(start, end)` in seconds from the first step's
/// start; `end` is `None` while it is still on.
pub type Interval = (f64, Option<f64>);

/// The share of the second before `t` during which the load was on.
pub fn load_share(intervals: &[Interval], t: f64) -> f64 {
    let (lo, hi) = (t - 1.0, t);
    intervals
        .iter()
        .map(|&(s, e)| {
            let e = e.unwrap_or(f64::INFINITY);
            (hi.min(e) - lo.max(s)).max(0.0)
        })
        .sum::<f64>()
        .clamp(0.0, 1.0)
}

/// How well one port followed the load.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PortScore {
    /// Readings used.
    pub readings: usize,
    /// Pearson's r against the load reference (`None`: too few readings,
    /// or the port or the load did not vary).
    pub correlation: Option<f64>,
    /// The fitted rise at full load, in watts.
    pub rise: Option<f64>,
    /// The readings' scatter around the fit, in watts.
    pub noise: Option<f64>,
    /// Steps the port rose with, of `steps_seen` finished steps.
    pub steps_risen: usize,
    pub steps_seen: usize,
    /// Every reading was under [`IDLE_WATTS`].
    pub idle: bool,
    /// 0..=1, as the module documentation describes.
    pub confidence: f64,
}

impl PortScore {
    /// The confidence in whole percent.
    pub fn percent(&self) -> u8 {
        (self.confidence * 100.0).round().clamp(0.0, 100.0) as u8
    }
}

fn mean(v: &[f64]) -> Option<f64> {
    (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64)
}

/// Score every port. `samples` are `(seconds from the first step's start,
/// readings)`; `intervals` are when the load was really on.
pub fn score(samples: &[(f64, Sample)], intervals: &[Interval]) -> [PortScore; PORT_COUNT] {
    std::array::from_fn(|port| score_port(samples, intervals, port))
}

fn score_port(samples: &[(f64, Sample)], intervals: &[Interval], port: usize) -> PortScore {
    let points: Vec<(f64, f64, f64)> = samples
        .iter()
        .filter_map(|(t, s)| s[port].map(|w| (*t, load_share(intervals, *t), w)))
        .collect();
    let mut out = PortScore {
        readings: points.len(),
        idle: !points.is_empty() && points.iter().all(|p| p.2 < IDLE_WATTS),
        ..PortScore::default()
    };
    if points.len() >= 4 {
        let n = points.len() as f64;
        let mx = points.iter().map(|p| p.1).sum::<f64>() / n;
        let my = points.iter().map(|p| p.2).sum::<f64>() / n;
        let (mut sxx, mut syy, mut sxy) = (0.0, 0.0, 0.0);
        for &(_, x, y) in &points {
            sxx += (x - mx) * (x - mx);
            syy += (y - my) * (y - my);
            sxy += (x - mx) * (y - my);
        }
        if sxx > 1e-9 {
            let b = sxy / sxx;
            out.rise = Some(b);
            // A flat port (an idle one reads exactly 0) has no correlation.
            if syy > 1e-9 {
                let r = sxy / (sxx * syy).sqrt();
                out.correlation = Some(r);
                out.noise = Some((syy * (1.0 - r * r) / n).max(0.0).sqrt());
            }
        }
    }
    // Step by step: the readings while on against the idle ones around it.
    for (k, &(start, end)) in intervals.iter().enumerate() {
        let Some(end) = end else { continue };
        let before_lo = if k == 0 {
            f64::NEG_INFINITY
        } else {
            intervals[k - 1].1.unwrap_or(start)
        };
        let after_hi = intervals.get(k + 1).map_or(f64::INFINITY, |i| i.0);
        let pick = |lo: f64, hi: f64, on: bool| -> Vec<f64> {
            points
                .iter()
                .filter(|p| p.0 >= lo && p.0 <= hi)
                .filter(|p| if on { p.1 >= 0.5 } else { p.1 == 0.0 })
                .map(|p| p.2)
                .collect()
        };
        let on = pick(start, end + 1.0, true);
        let after = pick(end, after_hi, false);
        if on.is_empty() || after.is_empty() {
            continue;
        }
        let mut idle = pick(before_lo, start, false);
        idle.extend(after);
        out.steps_seen += 1;
        let needed = MIN_STEP_WATTS.max(STEP_NOISE_FACTOR * out.noise.unwrap_or(0.0));
        if let (Some(a), Some(b)) = (mean(&on), mean(&idle)) {
            if a - b >= needed {
                out.steps_risen += 1;
            }
        }
    }
    let r = out.correlation.unwrap_or(0.0).max(0.0);
    let size = (out.rise.unwrap_or(0.0) / MIN_RISE_WATTS).clamp(0.0, 1.0);
    out.confidence = r * size * out.steps_risen as f64 / STEPS as f64;
    out
}

/// What a finished test found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Exactly one port cleared [`LABEL_AT`] and no other reached
    /// [`RIVAL_AT`].
    Port(usize),
    /// Two ports (the two best, lower number first) reached [`RIVAL_AT`].
    Several(usize, usize),
    /// No port cleared the threshold; the best one, if any scored at all.
    NoMatch(Option<usize>),
}

/// Decide from the scores.
pub fn decide(scores: &[PortScore; PORT_COUNT]) -> Outcome {
    let mut order: Vec<usize> = (0..PORT_COUNT).collect();
    order.sort_by(|&a, &b| scores[b].confidence.total_cmp(&scores[a].confidence));
    let (best, second) = (order[0], order[1]);
    if scores[second].confidence >= RIVAL_AT {
        Outcome::Several(best.min(second), best.max(second))
    } else if scores[best].confidence >= LABEL_AT {
        Outcome::Port(best)
    } else {
        Outcome::NoMatch((scores[best].confidence >= 0.01).then_some(best))
    }
}

/// "rose with all 3 load steps", "rose with 2 of 3 load steps".
pub fn steps_text(risen: usize) -> String {
    match risen {
        n if n == STEPS => format!("rose with all {STEPS} load steps"),
        0 => "did not rise with the load".into(),
        n => format!("rose with {n} of {STEPS} load steps"),
    }
}

/// One port's score for people: "96% match: rose 8.1 W with all 3 load
/// steps", "idle", "no reading".
#[cfg_attr(not(test), allow(dead_code))]
pub fn score_text(port: usize, s: &PortScore) -> String {
    let name = PORT_NAMES[port];
    if s.readings == 0 {
        return format!("{name}: no reading");
    }
    if s.idle {
        return format!("{name}: idle");
    }
    let rise = s.rise.unwrap_or(0.0);
    if s.steps_seen == 0 {
        return format!("{name}: {}% match so far", s.percent());
    }
    let what = if rise >= 0.05 && s.steps_risen > 0 {
        format!("rose {rise:.1} W, {}", steps_text(s.steps_risen))
    } else {
        format!("changed {rise:+.1} W, {}", steps_text(s.steps_risen))
    };
    format!("{name}: {}% match, {what}", s.percent())
}

/// What a test is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// The lead-in: baseline readings, and time to cancel.
    Starting,
    /// The steps are running.
    Running,
    Done(Outcome),
    Cancelled,
}

/// What the session must do next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    LoadOn,
    LoadOff,
    /// The test ended (the load is off).
    Finished(Outcome),
}

/// One load test: its schedule, the load as it ran, and the readings.
#[derive(Clone, Debug)]
pub struct Run {
    attempt: u8,
    /// When the first step starts (when it did, once it has).
    t0: Instant,
    stage: Stage,
    intervals: Vec<Interval>,
    samples: Vec<(f64, Sample)>,
}

#[cfg_attr(not(test), allow(dead_code))]
impl Run {
    /// A test whose lead-in starts `now`.
    pub fn new(now: Instant, attempt: u8) -> Run {
        Run {
            attempt,
            t0: now + LEAD_IN,
            stage: Stage::Starting,
            intervals: Vec::new(),
            samples: Vec::new(),
        }
    }

    pub fn attempt(&self) -> u8 {
        self.attempt
    }

    pub fn stage(&self) -> Stage {
        self.stage
    }

    /// The lead-in or the steps are under way.
    pub fn active(&self) -> bool {
        matches!(self.stage, Stage::Starting | Stage::Running)
    }

    pub fn load_on(&self) -> bool {
        self.intervals.last().is_some_and(|i| i.1.is_none())
    }

    /// Seconds from the first step's start (negative in the lead-in).
    pub fn secs(&self, t: Instant) -> f64 {
        if t >= self.t0 {
            t.duration_since(self.t0).as_secs_f64()
        } else {
            -self.t0.duration_since(t).as_secs_f64()
        }
    }

    pub fn intervals(&self) -> &[Interval] {
        &self.intervals
    }

    pub fn samples(&self) -> &[(f64, Sample)] {
        &self.samples
    }

    /// A reading arrived.
    pub fn push(&mut self, t: Instant, s: Sample) {
        if self.active() {
            let secs = self.secs(t);
            self.samples.push((secs, s));
        }
    }

    pub fn scores(&self) -> [PortScore; PORT_COUNT] {
        score(&self.samples, &self.intervals)
    }

    /// Move the schedule on; call often (at least a few times a second).
    pub fn tick(&mut self, now: Instant) -> Option<Step> {
        match self.stage {
            Stage::Starting => {
                let late = self.secs(now);
                if late < 0.0 {
                    return None;
                }
                // Count from when the load really started.
                self.t0 = now;
                for s in &mut self.samples {
                    s.0 -= late;
                }
                self.stage = Stage::Running;
                self.intervals.push((0.0, None));
                Some(Step::LoadOn)
            }
            Stage::Running => {
                let secs = self.secs(now);
                if secs >= schedule_secs() {
                    self.end_load(secs);
                    let o = decide(&self.scores());
                    self.stage = Stage::Done(o);
                    return Some(Step::Finished(o));
                }
                // The step boundaries follow the load as it ran, so a late
                // tick never shortens a step.
                let period = (STEP_ON + STEP_OFF).as_secs_f64();
                let on = self.load_on();
                let started = self.intervals.last().map_or(0.0, |i| i.0);
                if on && secs - started >= STEP_ON.as_secs_f64() {
                    self.end_load(secs);
                    return Some(Step::LoadOff);
                }
                let next = self.intervals.len() as f64 * period;
                if !on && self.intervals.len() < STEPS && secs >= next {
                    self.intervals.push((secs, None));
                    return Some(Step::LoadOn);
                }
                None
            }
            Stage::Done(_) | Stage::Cancelled => None,
        }
    }

    fn end_load(&mut self, secs: f64) {
        if let Some(last) = self.intervals.last_mut().filter(|i| i.1.is_none()) {
            last.1 = Some(secs);
        }
    }

    /// Stop the test. True if it was still running.
    pub fn cancel(&mut self, now: Instant) -> bool {
        if !self.active() {
            return false;
        }
        let secs = self.secs(now);
        self.end_load(secs);
        self.stage = Stage::Cancelled;
        true
    }
}

/// The processor load: busy threads on every core while it lives (or until
/// [`Load::stop`]).
pub struct Load {
    on: Arc<AtomicBool>,
}

impl Load {
    pub fn start() -> Load {
        let on = Arc::new(AtomicBool::new(true));
        let n = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        for _ in 0..n {
            let on = on.clone();
            let _ = std::thread::Builder::new()
                .name("load-test".into())
                .spawn(move || {
                    let mut x = 1u64;
                    while on.load(Ordering::Relaxed) {
                        for _ in 0..20_000 {
                            x = std::hint::black_box(
                                x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1),
                            );
                        }
                    }
                });
        }
        Load { on }
    }

    pub fn stop(&self) {
        self.on.store(false, Ordering::Relaxed);
    }
}

impl Drop for Load {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The intervals the schedule asks for.
    pub fn planned() -> Vec<Interval> {
        let period = (STEP_ON + STEP_OFF).as_secs_f64();
        (0..STEPS)
            .map(|k| {
                let s = k as f64 * period;
                (s, Some(s + STEP_ON.as_secs_f64()))
            })
            .collect()
    }

    /// Repeatable noise in -1..=1.
    pub fn noise(seed: u64, i: usize) -> f64 {
        let mut x = seed
            .wrapping_add(i as u64)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15);
        x ^= x >> 29;
        x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x ^= x >> 32;
        (x % 2001) as f64 / 1000.0 - 1.0
    }

    /// 1 Hz readings from the lead-in to the end, 0.3 s after each whole
    /// second; `f(port, load share, i)` gives the watts.
    pub fn trace(f: impl Fn(usize, f64, usize) -> Option<f64>) -> Vec<(f64, Sample)> {
        let iv = planned();
        let first = -(LEAD_IN.as_secs() as i32);
        (first..schedule_secs() as i32)
            .enumerate()
            .map(|(i, t)| {
                let t = f64::from(t) + 0.3;
                let x = load_share(&iv, t);
                (t, std::array::from_fn(|p| f(p, x, i)))
            })
            .collect()
    }

    fn scores_of(f: impl Fn(usize, f64, usize) -> Option<f64>) -> [PortScore; PORT_COUNT] {
        score(&trace(f), &planned())
    }

    #[test]
    fn schedule() {
        assert_eq!(schedule_secs(), 15.0);
        assert!(scheduled_on(0.0) && scheduled_on(1.9) && !scheduled_on(2.0));
        assert!(scheduled_on(5.5) && !scheduled_on(14.0) && !scheduled_on(-1.0));
        let iv = planned();
        assert_eq!(load_share(&iv, 1.0), 1.0);
        assert!((load_share(&iv, 0.3) - 0.3).abs() < 1e-9);
        assert!((load_share(&iv, 2.3) - 0.7).abs() < 1e-9);
        assert_eq!(load_share(&iv, 4.0), 0.0);
        assert_eq!(load_share(&[(0.0, None)], 10.0), 1.0, "still on");
    }

    /// The laptop on C1 rises 8 W with the load, with ±0.3 W of noise; a
    /// phone on C2 tapers slowly; C3 is idle.
    #[test]
    fn one_port_clearly_matching() {
        let s = scores_of(|p, x, i| {
            Some(match p {
                0 => 52.0 + 8.0 * x + 0.3 * noise(1, i),
                1 => 16.0 - 0.02 * i as f64 + 0.2 * noise(2, i),
                _ => 0.0,
            })
        });
        assert!(s[0].confidence >= 0.9, "{:?}", s[0]);
        assert_eq!((s[0].steps_risen, s[0].steps_seen), (3, 3));
        assert!((s[0].rise.unwrap() - 8.0).abs() < 1.0);
        assert!(s[0].noise.unwrap() < 0.5);
        assert!(s[1].confidence < 0.1, "{:?}", s[1]);
        assert!(s[2].idle && s[2].confidence == 0.0);
        assert_eq!(decide(&s), Outcome::Port(0));
        assert_eq!(
            score_text(0, &s[0]),
            format!(
                "C1: {}% match, rose {:.1} W, rose with all 3 load steps",
                s[0].percent(),
                s[0].rise.unwrap()
            )
        );
        assert_eq!(score_text(2, &s[2]), "C3: idle");
    }

    /// On mains power, but no port moves with the load (this computer is on
    /// another charger): nothing is labelled.
    #[test]
    fn no_port_changing() {
        let s = scores_of(|p, _, i| {
            Some(match p {
                0 => 45.0 + 0.4 * noise(3, i),
                1 => 12.0 + 0.3 * noise(4, i),
                _ => 0.0,
            })
        });
        for p in &s {
            assert!(p.confidence < 0.2, "{p:?}");
        }
        assert!(matches!(decide(&s), Outcome::NoMatch(_)));
    }

    /// Two ports follow the load (say, a laptop and a dock on one
    /// computer): inconclusive.
    #[test]
    fn two_ports_changing() {
        let s = scores_of(|p, x, i| {
            Some(match p {
                0 => 40.0 + 7.0 * x + 0.3 * noise(5, i),
                1 => 20.0 + 6.0 * x + 0.3 * noise(6, i),
                _ => 0.0,
            })
        });
        assert!(s[0].confidence >= RIVAL_AT && s[1].confidence >= RIVAL_AT);
        assert_eq!(decide(&s), Outcome::Several(0, 1));
    }

    /// Known sequences and the confidence they get.
    #[test]
    fn confidence_ranges() {
        let c1 = |f: &dyn Fn(f64, usize) -> f64| {
            scores_of(|p, x, i| Some(if p == 0 { f(x, i) } else { 0.0 }))[0]
        };
        // A large clean rise: near certain.
        let s = c1(&|x, i| 50.0 + 15.0 * x + 0.3 * noise(7, i));
        assert!(s.confidence > 0.95, "{s:?}");
        // The same rise in ±6 W of noise: visible, but under the label.
        let s = c1(&|x, i| 50.0 + 8.0 * x + 6.0 * noise(8, i));
        assert!((0.4..LABEL_AT).contains(&s.confidence), "{s:?}");
        // In ±12 W of noise: lost.
        let s = c1(&|x, i| 50.0 + 8.0 * x + 12.0 * noise(8, i));
        assert!(s.confidence < 0.5, "{s:?}");
        // A clean rise of 3 W: real but too small to tell (60 % at most).
        let s = c1(&|x, i| 50.0 + 3.0 * x + 0.1 * noise(9, i));
        assert!((0.5..0.62).contains(&s.confidence), "{s:?}");
        assert_eq!(
            decide(&[s, PortScore::default(), PortScore::default()]),
            Outcome::NoMatch(Some(0))
        );
        // A rise that stays (something else switched on): low.
        let s = c1(&|x, i| if i >= 3 || x > 0.0 { 60.0 } else { 50.0 });
        assert!(s.confidence < 0.4, "{s:?}");
        // Rising with only the first step: capped at a third.
        let s = c1(&|x, i| 50.0 + if i < 6 { 8.0 * x } else { 0.0 });
        assert_eq!(s.steps_risen, 1);
        assert!(s.confidence <= 0.34, "{s:?}");
        // Falling with the load (the battery taking less): zero.
        let s = c1(&|x, _| 50.0 - 8.0 * x);
        assert_eq!(s.confidence, 0.0);
        // Too few readings: zero, no correlation.
        let s = score(&trace(|_, x, _| Some(50.0 + 8.0 * x))[..3], &planned())[0];
        assert_eq!((s.correlation, s.confidence), (None, 0.0));
        assert_eq!(decide(&[PortScore::default(); 3]), Outcome::NoMatch(None));
    }

    #[test]
    fn missing_readings_are_skipped() {
        let s = scores_of(|p, x, i| match p {
            2 if i % 4 != 1 => Some(10.0 + 9.0 * x),
            _ => None,
        });
        assert_eq!(s[0].readings, 0);
        assert_eq!(score_text(0, &s[0]), "C1: no reading");
        assert_eq!(decide(&s), Outcome::Port(2), "{:?}", s[2]);
    }

    #[test]
    fn run_follows_the_schedule() {
        let t0 = Instant::now();
        let at = |s: f64| t0 + Duration::from_secs_f64(s);
        let mut r = Run::new(t0, 1);
        assert_eq!(r.stage(), Stage::Starting);
        assert_eq!(r.tick(at(1.0)), None);
        r.push(at(1.0), [Some(50.0), Some(10.0), Some(0.0)]);
        // A tick 0.25 s late starts the clock then.
        assert_eq!(r.tick(at(3.25)), Some(Step::LoadOn));
        assert!(r.load_on());
        assert!((r.samples()[0].0 + 2.25).abs() < 1e-6);
        assert_eq!(r.tick(at(4.0)), None);
        assert_eq!(r.tick(at(5.3)), Some(Step::LoadOff));
        assert_eq!(r.tick(at(6.0)), None);
        assert_eq!(r.tick(at(8.3)), Some(Step::LoadOn));
        assert_eq!(r.tick(at(10.4)), Some(Step::LoadOff));
        assert_eq!(r.tick(at(13.3)), Some(Step::LoadOn));
        assert_eq!(r.tick(at(15.3)), Some(Step::LoadOff));
        assert_eq!(r.intervals().len(), STEPS);
        assert_eq!(r.tick(at(17.0)), None);
        assert!(matches!(r.tick(at(18.3)), Some(Step::Finished(_))));
        assert!(!r.active() && !r.cancel(at(19.0)));
        r.push(at(19.0), [None; 3]);
        assert_eq!(r.samples().len(), 1, "no readings after the end");

        let mut r = Run::new(t0, 2);
        r.tick(at(3.0));
        assert!(r.cancel(at(4.0)));
        assert_eq!(r.stage(), Stage::Cancelled);
        assert!(!r.load_on());
        assert_eq!(r.intervals(), &[(0.0, Some(1.0))]);
    }

    /// A full simulated run with the laptop on C2.
    #[test]
    fn run_finds_the_laptop() {
        let t0 = Instant::now();
        let mut r = Run::new(t0, 1);
        let mut last = None;
        for tenth in 0..200 {
            let now = t0 + Duration::from_millis(tenth * 100);
            if let Some(s) = r.tick(now) {
                last = Some(s);
            }
            if tenth % 10 == 3 {
                let x = load_share(r.intervals(), r.secs(now));
                r.push(now, [Some(18.0), Some(48.0 + 9.0 * x), Some(0.0)]);
            }
        }
        assert_eq!(last, Some(Step::Finished(Outcome::Port(1))));
        assert_eq!(r.stage(), Stage::Done(Outcome::Port(1)));
    }
}
