//! The load test: the secondary, non-disruptive way to find which charger
//! port powers this computer (the switch test in [`crate::switch_test`] is
//! the primary one). It ranks the candidates for the switch test, and
//! labels a port on its own only on a clear match.
//!
//! It often cannot tell: a laptop charging its battery takes what its PD
//! contract allows whatever the processor does, so extra load comes out of
//! the battery's share and barely shows at the port.
//!
//! The processor is loaded in [`STEPS`] steps ([`STEP_ON`] busy, then
//! [`STEP_OFF`] idle) after a [`LEAD_IN`] that gives the baseline, with a
//! [`TAIL`] of idle readings after the last step. Each port's readings
//! (1 Hz, from the charger's status pushes) are compared with the load as it
//! actually ran, delayed by each lag from 0 to [`MAX_LAG`] seconds (fans,
//! turbo and the charger's own averaging lag the response); the lag that
//! fits best is used:
//!
//! * **Correlation** (Pearson's r) between the port's watts and the load
//!   reference: the share of the second before each reading (less the lag)
//!   during which the load was on. r measures how far the rise stands out
//!   from the port's own noise: with the residual noise σ and a rise of b
//!   watts, r ≈ 0.82 when b = 3σ and r ≈ 0.69 when b = 2σ.
//! * **Rise**: the fitted rise in watts at full load, against
//!   [`MIN_RISE_WATTS`]. A laptop's draw rises by 5–30 W under full load; a
//!   phone's or an idle port's readings move well under 1 W.
//! * **Noise**: the median absolute deviation of the readings around the
//!   fit (scaled to match σ for normal noise), so one spike does not hide
//!   or fake a step.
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
pub const STEP_ON: Duration = Duration::from_secs(4);
/// How long the processor rests after each step.
pub const STEP_OFF: Duration = Duration::from_secs(4);
/// Idle readings after the last step's rest, so a lagging response to it
/// still has idle readings after it.
pub const TAIL: Duration = Duration::from_secs(2);
/// The longest delay, in whole seconds, between the load and the port's
/// response that is looked for.
pub const MAX_LAG: usize = 3;
/// Scales a median absolute deviation to the standard deviation of normal
/// noise.
const MAD_SCALE: f64 = 1.4826;
/// The rise at full load that counts in full towards the confidence.
pub const MIN_RISE_WATTS: f64 = 5.0;
/// A step counts as followed when the port rose this much with it ...
pub const MIN_STEP_WATTS: f64 = 2.5;
/// ... and by at least this many times its noise.
pub const STEP_NOISE_FACTOR: f64 = 2.0;
/// Ticks this early still count as on time (timer jitter).
const SLACK: f64 = 0.05;
/// Readings under this are an idle port.
pub const IDLE_WATTS: f64 = 0.5;
/// The confidence a port needs to be labelled "This Computer".
pub const LABEL_AT: f64 = 0.80;
/// Another port at this confidence or more makes the test inconclusive.
pub const RIVAL_AT: f64 = 0.50;

/// The whole schedule from the first step's start, in seconds.
pub fn schedule_secs() -> f64 {
    STEPS as f64 * (STEP_ON + STEP_OFF).as_secs_f64() + TAIL.as_secs_f64()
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
    /// The readings' scatter around the fit, in watts (a scaled median
    /// absolute deviation).
    pub noise: Option<f64>,
    /// The delay in whole seconds between the load and the response that
    /// fit best.
    pub lag: usize,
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

/// The median of `v` (empty: `None`).
fn median(v: &[f64]) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    let m = s.len() / 2;
    Some(if s.len() % 2 == 1 {
        s[m]
    } else {
        (s[m - 1] + s[m]) / 2.0
    })
}

/// The scaled median absolute deviation of `v`: σ for normal noise, and
/// hardly moved by a few spikes.
pub fn robust_noise(v: &[f64]) -> Option<f64> {
    let m = median(v)?;
    let dev: Vec<f64> = v.iter().map(|x| (x - m).abs()).collect();
    median(&dev).map(|d| d * MAD_SCALE)
}

/// A least-squares fit of watts against the load reference.
struct Fit {
    rise: Option<f64>,
    correlation: Option<f64>,
    noise: Option<f64>,
}

/// `points`: `(load reference, watts)`.
fn fit(points: &[(f64, f64)]) -> Fit {
    let mut out = Fit {
        rise: None,
        correlation: None,
        noise: None,
    };
    if points.len() < 4 {
        return out;
    }
    let n = points.len() as f64;
    let mx = points.iter().map(|p| p.0).sum::<f64>() / n;
    let my = points.iter().map(|p| p.1).sum::<f64>() / n;
    let (mut sxx, mut syy, mut sxy) = (0.0, 0.0, 0.0);
    for &(x, y) in points {
        sxx += (x - mx) * (x - mx);
        syy += (y - my) * (y - my);
        sxy += (x - mx) * (y - my);
    }
    if sxx > 1e-9 {
        let b = sxy / sxx;
        out.rise = Some(b);
        // A flat port (an idle one reads exactly 0) has no correlation.
        if syy > 1e-9 {
            out.correlation = Some(sxy / (sxx * syy).sqrt());
            let residuals: Vec<f64> = points.iter().map(|&(x, y)| y - my - b * (x - mx)).collect();
            out.noise = robust_noise(&residuals);
        }
    }
    out
}

fn score_port(samples: &[(f64, Sample)], intervals: &[Interval], port: usize) -> PortScore {
    let readings: Vec<(f64, f64)> = samples
        .iter()
        .filter_map(|(t, s)| s[port].map(|w| (*t, w)))
        .collect();
    let mut best: Option<(usize, PortScore)> = None;
    for lag in 0..=MAX_LAG {
        let s = score_at_lag(&readings, intervals, lag as f64);
        let r = s.correlation.unwrap_or(f64::NEG_INFINITY);
        let better = best.as_ref().is_none_or(|(_, b)| {
            let br = b.correlation.unwrap_or(f64::NEG_INFINITY);
            s.confidence > b.confidence || (s.confidence == b.confidence && r > br)
        });
        if better {
            best = Some((lag, s));
        }
    }
    let (lag, mut out) = best.unwrap_or_default();
    out.lag = lag;
    out
}

/// Score one port with the load reference delayed by `lag` seconds.
fn score_at_lag(readings: &[(f64, f64)], intervals: &[Interval], lag: f64) -> PortScore {
    // (time, load reference, watts)
    let points: Vec<(f64, f64, f64)> = readings
        .iter()
        .map(|&(t, w)| (t, load_share(intervals, t - lag), w))
        .collect();
    let f = fit(&points.iter().map(|p| (p.1, p.2)).collect::<Vec<_>>());
    let mut out = PortScore {
        readings: points.len(),
        idle: !points.is_empty() && points.iter().all(|p| p.2 < IDLE_WATTS),
        correlation: f.correlation,
        rise: f.rise,
        noise: f.noise,
        ..PortScore::default()
    };
    // Step by step: the readings while on against the idle ones around it,
    // all shifted by the lag.
    for (k, &(start, end)) in intervals.iter().enumerate() {
        let Some(end) = end else { continue };
        let (start, end) = (start + lag, end + lag);
        let before_lo = if k == 0 {
            f64::NEG_INFINITY
        } else {
            intervals[k - 1].1.map_or(start, |e| e + lag)
        };
        let after_hi = intervals.get(k + 1).map_or(f64::INFINITY, |i| i.0 + lag);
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

/// Why the load test may find nothing, for its results.
pub const WHY_IT_MAY_FAIL: &str = "A charging laptop takes the same power whatever the processor \
                                   does, so the load often doesn't show at the charger.";

/// "rose with all 3 load steps", "rose with 2 of 3 load steps".
pub fn steps_text(risen: usize) -> String {
    match risen {
        n if n == STEPS => format!("rose with all {STEPS} load steps"),
        0 => "did not rise with the load".into(),
        n => format!("rose with {n} of {STEPS} load steps"),
    }
}

/// One port's score for people: "C1: 96% match, +8.1 W with the load, rose
/// with all 3 load steps", "C3: idle", "C2: no reading".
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
    let what = if s.steps_risen > 0 {
        format!("{rise:+.1} W with the load, {}", steps_text(s.steps_risen))
    } else {
        format!("{rise:+.1} W, {}", steps_text(0))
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

    #[cfg(test)]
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

    #[cfg(test)]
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
                if late < -SLACK {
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
                if secs >= schedule_secs() - SLACK {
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
                if on && secs - started >= STEP_ON.as_secs_f64() - SLACK {
                    self.end_load(secs);
                    return Some(Step::LoadOff);
                }
                let next = self.intervals.len() as f64 * period;
                if !on && self.intervals.len() < STEPS && secs >= next - SLACK {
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

/// A test as the user sees it: the schedule, the load as it ran, every
/// reading and the scores, at one moment. Only real readings are in it.
#[derive(Clone, Debug, PartialEq)]
pub struct RunView {
    pub attempt: u8,
    pub stage: Stage,
    /// Seconds from the first step's start (negative in the lead-in).
    pub now: f64,
    pub intervals: Vec<Interval>,
    pub samples: Vec<(f64, Sample)>,
    pub scores: [PortScore; PORT_COUNT],
}

impl Run {
    pub fn view(&self, now: Instant) -> RunView {
        RunView {
            attempt: self.attempt,
            stage: self.stage,
            now: self.secs(now),
            intervals: self.intervals.clone(),
            samples: self.samples.clone(),
            scores: self.scores(),
        }
    }
}

impl RunView {
    pub fn active(&self) -> bool {
        matches!(self.stage, Stage::Starting | Stage::Running)
    }

    pub fn load_on(&self) -> bool {
        self.intervals.last().is_some_and(|i| i.1.is_none())
    }

    /// A first try that found two ports: the session runs it once more.
    pub fn retries(&self) -> bool {
        self.attempt == 1 && matches!(self.stage, Stage::Done(Outcome::Several(..)))
    }

    /// The matched port, once the test found one.
    pub fn matched(&self) -> Option<usize> {
        match self.stage {
            Stage::Done(Outcome::Port(p)) => Some(p),
            _ => None,
        }
    }

    /// Each port's watts relative to its own mean before the first step
    /// (its first reading when there is none), for the chart.
    pub fn changes(&self, port: usize) -> Vec<(f64, f64)> {
        let before: Vec<f64> = self
            .samples
            .iter()
            .filter(|(t, _)| *t < 0.0)
            .filter_map(|(_, s)| s[port])
            .collect();
        let base = mean(&before).or_else(|| self.samples.iter().find_map(|(_, s)| s[port]));
        let Some(base) = base else {
            return Vec::new();
        };
        self.samples
            .iter()
            .filter_map(|(t, s)| s[port].map(|w| (*t, w - base)))
            .collect()
    }

    /// The steps still to come while the test runs, as scheduled.
    pub fn upcoming(&self) -> Vec<(f64, f64)> {
        if !self.active() {
            return Vec::new();
        }
        let period = (STEP_ON + STEP_OFF).as_secs_f64();
        (self.intervals.len()..STEPS)
            .map(|k| {
                let s = k as f64 * period;
                (s, s + STEP_ON.as_secs_f64())
            })
            .collect()
    }

    /// The step under way or last finished (1-based), and whether the load
    /// is on.
    fn step(&self) -> (usize, bool) {
        (self.intervals.len().max(1), self.load_on())
    }

    /// The banner while a test runs.
    pub fn banner(&self) -> String {
        let lead = "Finding which port powers this computer";
        let tail = "Fans may spin up.";
        match self.stage {
            Stage::Starting => {
                let s = (-self.now).ceil().max(1.0) as u64;
                format!(
                    "{lead}: the processor will be busy in {STEPS} short steps, starting in \
                     {s} s. {tail}"
                )
            }
            Stage::Running => match self.step() {
                (n, true) => format!("{lead}: processor busy, step {n} of {STEPS}. {tail}"),
                (n, false) => format!("{lead}: resting after step {n} of {STEPS}. {tail}"),
            },
            Stage::Done(_) | Stage::Cancelled => String::new(),
        }
    }

    /// The status row's title.
    pub fn headline(&self) -> String {
        match self.stage {
            Stage::Starting if self.attempt > 1 => "Trying once more".into(),
            Stage::Starting => "Starting".into(),
            Stage::Running => match self.step() {
                (n, true) => format!("Step {n} of {STEPS}: processor busy"),
                (n, false) => format!("Step {n} of {STEPS} done: resting"),
            },
            Stage::Done(Outcome::Port(p)) => format!(
                "{} powers this computer · {}% match",
                PORT_NAMES[p],
                self.scores[p].percent()
            ),
            Stage::Done(_) => "Not detected".into(),
            Stage::Cancelled => "Cancelled: not detected".into(),
        }
    }

    /// The status row's sentence.
    pub fn detail(&self) -> String {
        match self.stage {
            Stage::Starting if self.attempt > 1 => {
                "Two ports changed with the load, so it runs the steps once more.".into()
            }
            Stage::Starting => {
                "Reading each port's power before the load starts. Cancel stops it at once.".into()
            }
            Stage::Running => {
                "Each port's power is compared with the load as it runs. Cancel stops it at once."
                    .into()
            }
            Stage::Done(Outcome::Port(p)) => {
                let s = &self.scores[p];
                format!(
                    "Its power rose {:.1} W with the load and fell back after; it {}.",
                    s.rise.unwrap_or(0.0),
                    steps_text(s.steps_risen)
                )
            }
            Stage::Done(Outcome::Several(a, b)) => format!(
                "{} and {} both changed with the load, so it can't tell which is this computer.",
                PORT_NAMES[a], PORT_NAMES[b]
            ),
            Stage::Done(Outcome::NoMatch(Some(p))) if self.scores[p].percent() >= 10 => format!(
                "Best match {}, {}%: too weak to tell. {WHY_IT_MAY_FAIL}",
                PORT_NAMES[p],
                self.scores[p].percent()
            ),
            Stage::Done(Outcome::NoMatch(_)) => {
                format!("No port changed with the load. {WHY_IT_MAY_FAIL}")
            }
            Stage::Cancelled => "The processor load stopped at once. No port is labelled.".into(),
        }
    }

    /// The chart's text description, with every port's score.
    pub fn description(&self) -> String {
        let mut parts = vec![format!(
            "Load test chart: {STEPS} steps of {} s with the processor busy, each port's change \
             in power since before the test.",
            STEP_ON.as_secs()
        )];
        if self.active() {
            let (n, on) = self.step();
            parts.push(if self.stage == Stage::Starting {
                "Not started yet.".into()
            } else if on {
                format!("Step {n} running.")
            } else {
                format!("Resting after step {n}.")
            });
        }
        let matched = self.matched();
        for (p, s) in self.scores.iter().enumerate() {
            let t = score_text(p, s);
            parts.push(if matched == Some(p) {
                format!(
                    "{} matched: {}.",
                    PORT_NAMES[p],
                    &t[PORT_NAMES[p].len() + 2..]
                )
            } else {
                format!("{t}.")
            });
        }
        parts.join(" ")
    }

    /// What to announce when the test starts or ends.
    pub fn announcement(&self) -> String {
        match self.stage {
            Stage::Starting => format!(
                "Finding which port powers this computer. The processor will be busy for a few \
                 seconds, in {STEPS} steps; fans may spin up. Cancel is in the banner at the top \
                 of the charger page."
            ),
            Stage::Running => String::new(),
            Stage::Done(_) | Stage::Cancelled => {
                format!("{}. {}", self.headline(), self.detail())
            }
        }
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

    /// C1's watts relative to its baseline in a real run on a ThinkPad T16
    /// charging from C1 of an A2687, one a second from the start of the 3 s
    /// lead-in, with the schedule of the time (2 s busy, 3 s idle, three
    /// times).
    pub const T16_C1: [f64; 18] = [
        3.0, 0.0, -3.0, -2.0, 0.0, -1.0, -3.0, 4.0, 3.5, -2.0, 0.0, -3.0, -3.0, -2.0, -6.0, 12.0,
        2.0, -11.0,
    ];

    /// That run's load steps and readings (C1 at about 60 W, nothing else).
    pub fn t16_run() -> (Vec<(f64, Sample)>, Vec<Interval>) {
        let intervals = vec![(0.0, Some(2.0)), (5.0, Some(7.0)), (10.0, Some(12.0))];
        let samples = T16_C1
            .iter()
            .enumerate()
            .map(|(i, d)| (i as f64 - 3.0 + 0.3, [Some(60.0 + d), Some(0.0), Some(0.0)]))
            .collect();
        (samples, intervals)
    }

    /// The real run's ±10 W of noise and no response: inconclusive with
    /// every lag, and nothing is labelled.
    #[test]
    fn real_t16_run_is_inconclusive() {
        let (samples, intervals) = t16_run();
        let s = score(&samples, &intervals);
        assert!(s[0].confidence < RIVAL_AT, "{:?}", s[0]);
        assert!(s[0].percent() < 10, "{:?}", s[0]);
        assert!(s[0].noise.unwrap() > 2.0, "{:?}", s[0]);
        assert!(matches!(decide(&s), Outcome::NoMatch(_)), "{s:?}");
        // One lag at a time: none labels C1 either.
        for lag in 0..=MAX_LAG {
            let readings: Vec<(f64, f64)> =
                samples.iter().map(|(t, s)| (*t, s[0].unwrap())).collect();
            let p = score_at_lag(&readings, &intervals, lag as f64);
            assert!(p.confidence < LABEL_AT, "lag {lag}: {p:?}");
        }
    }

    /// A response 2 s late is found at lag 2, and scores as well as one on
    /// time.
    #[test]
    fn lagging_response_is_found() {
        let iv = planned();
        let first = -(LEAD_IN.as_secs() as i32);
        let samples: Vec<(f64, Sample)> = (first..schedule_secs() as i32)
            .enumerate()
            .map(|(i, t)| {
                let t = f64::from(t) + 0.3;
                let x = load_share(&iv, t - 2.0);
                (
                    t,
                    [
                        Some(50.0 + 9.0 * x + 0.3 * noise(21, i)),
                        Some(0.0),
                        Some(0.0),
                    ],
                )
            })
            .collect();
        let s = score(&samples, &iv);
        assert_eq!(s[0].lag, 2, "{:?}", s[0]);
        assert_eq!(s[0].steps_risen, 3, "{:?}", s[0]);
        assert_eq!(decide(&s), Outcome::Port(0));
    }

    /// The median absolute deviation ignores a spike that a standard
    /// deviation would not.
    #[test]
    fn noise_is_robust() {
        let v = [1.0, -1.0, 0.5, -0.5, 0.0, 1.0, -1.0, 40.0];
        let n = robust_noise(&v).unwrap();
        assert!(n < 1.5, "{n}");
        assert_eq!(robust_noise(&[]), None);
        assert_eq!(median(&[3.0, 1.0, 2.0]), Some(2.0));
        assert_eq!(median(&[4.0, 1.0, 2.0, 3.0]), Some(2.5));
    }

    #[test]
    fn schedule() {
        assert_eq!(schedule_secs(), 26.0);
        let iv = planned();
        assert_eq!(load_share(&iv, 1.0), 1.0);
        assert!((load_share(&iv, 0.3) - 0.3).abs() < 1e-9);
        assert!((load_share(&iv, 4.3) - 0.7).abs() < 1e-9);
        assert_eq!(load_share(&iv, 6.0), 0.0);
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
                "C1: {}% match, +{:.1} W with the load, rose with all 3 load steps",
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
        assert_eq!(r.tick(at(6.0)), None);
        assert_eq!(r.tick(at(7.3)), Some(Step::LoadOff));
        assert_eq!(r.tick(at(8.0)), None);
        assert_eq!(r.tick(at(11.3)), Some(Step::LoadOn));
        assert_eq!(r.tick(at(15.4)), Some(Step::LoadOff));
        assert_eq!(r.tick(at(19.3)), Some(Step::LoadOn));
        assert_eq!(r.tick(at(23.3)), Some(Step::LoadOff));
        assert_eq!(r.intervals().len(), STEPS);
        assert_eq!(r.tick(at(28.0)), None, "the idle tail");
        assert!(matches!(r.tick(at(29.3)), Some(Step::Finished(_))));
        assert!(!r.active() && !r.cancel(at(30.0)));
        r.push(at(30.0), [None; 3]);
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
        for tenth in 0..320 {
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

    /// What the banner, the status row and the chart's description say as
    /// a test goes on.
    #[test]
    fn view_texts() {
        let t0 = Instant::now();
        let at = |s: f64| t0 + Duration::from_secs_f64(s);
        let mut r = Run::new(t0, 1);
        let v = r.view(at(0.5));
        assert!(v.active() && v.matched().is_none());
        assert!(
            v.banner().contains("starting in 3 s. Fans may spin up."),
            "{}",
            v.banner()
        );
        assert_eq!(v.headline(), "Starting");
        assert!(v.announcement().contains("Cancel is in the banner"));
        assert_eq!(v.upcoming().len(), STEPS);
        for i in 0..3 {
            let t = at(0.3 + f64::from(i));
            r.push(t, [Some(52.0), Some(16.0), Some(0.0)]);
        }
        r.tick(at(3.0));
        let v = r.view(at(3.5));
        assert!(v.banner().contains("processor busy, step 1 of 3"));
        assert_eq!(v.headline(), "Step 1 of 3: processor busy");
        assert!(v.description().contains("Step 1 running."));
        assert_eq!(v.upcoming().len(), 2);
        // Changes are against each port's own readings before the test.
        r.push(at(4.3), [Some(60.0), Some(16.0), Some(0.0)]);
        let c = r.view(at(4.4)).changes(0);
        assert_eq!(c.len(), 4);
        assert!((c[3].1 - 8.0).abs() < 1e-9 && c[0].1.abs() < 1e-9);
        r.tick(at(7.0));
        assert!(r.view(at(7.1)).banner().contains("resting after step 1"));

        // A finished match names the port, its score and its evidence.
        let s = trace(|p, x, _| Some([50.0 + 9.0 * x, 16.0, 0.0][p]));
        let mut v = RunView {
            attempt: 1,
            stage: Stage::Done(Outcome::Port(0)),
            now: 15.0,
            intervals: planned(),
            scores: score(&s, &planned()),
            samples: s,
        };
        let pct = v.scores[0].percent();
        assert_eq!(
            v.headline(),
            format!("C1 powers this computer · {pct}% match")
        );
        assert!(v.detail().contains("rose with all 3 load steps"));
        assert!(v.banner().is_empty() && v.upcoming().is_empty());
        let d = v.description();
        assert!(
            d.contains(&format!("C1 matched: {pct}% match, +9.0 W with the load")),
            "{d}"
        );
        assert!(
            d.contains("C2: 0% match") && d.ends_with("C3: idle."),
            "{d}"
        );
        assert!(v.announcement().starts_with("C1 powers this computer"));
        v.stage = Stage::Done(Outcome::NoMatch(None));
        assert!(v.detail().starts_with("No port changed with the load"));
        assert!(v.detail().ends_with(WHY_IT_MAY_FAIL), "{}", v.detail());
        v.stage = Stage::Done(Outcome::Several(0, 2));
        assert!(v.detail().starts_with("C1 and C3 both changed"));
        assert!(v.retries(), "a first try is run again");
        v.attempt = 2;
        assert!(!v.retries());
        v.stage = Stage::Cancelled;
        assert_eq!(v.headline(), "Cancelled: not detected");
        v.stage = Stage::Starting;
        v.attempt = 2;
        assert_eq!(v.headline(), "Trying once more");
    }
}
