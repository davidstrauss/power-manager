//! Per-port power history for the charger page's chart: a ring buffer of the
//! last ten minutes of 1 Hz readings, downsampling for drawing, the Y-axis
//! scale, and the summary statistics read out to screen readers. No GTK here;
//! everything is unit-tested.

use crate::model::ThisComputer;
use prime_proto::a2687::{Status, PORT_COUNT, PORT_NAMES};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// How far back the history goes.
pub const WINDOW: Duration = Duration::from_secs(600);
/// A pause between readings longer than this breaks the line.
pub const GAP: Duration = Duration::from_millis(3500);
/// The ports plus the total.
pub const SERIES: usize = PORT_COUNT + 1;
/// Index of the total in a sample's `watts`.
pub const TOTAL: usize = PORT_COUNT;
/// Readings closer together than this are merged.
pub const MIN_SPACING: Duration = Duration::from_millis(700);
/// At most this many samples are kept (a safety net; [`MIN_SPACING`] keeps
/// the count near one a second).
const CAPACITY: usize = 2 * WINDOW.as_secs() as usize;
/// Below this a port counts as idle.
const IDLE_W: f64 = 0.05;

/// One reading: watts per port (an idle port is 0 W; `None` when the port was
/// not reported), then the total.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub at: Instant,
    pub watts: [Option<f64>; SERIES],
}

impl Sample {
    pub fn from_status(at: Instant, s: &Status) -> Sample {
        let mut watts = [None; SERIES];
        for (w, p) in watts.iter_mut().zip(&s.ports) {
            *w = p.map(|p| if p.active() { p.watts() } else { 0.0 });
        }
        let reported: Vec<f64> = watts[..PORT_COUNT].iter().flatten().copied().collect();
        if !reported.is_empty() {
            watts[TOTAL] = Some(reported.iter().sum());
        }
        Sample { at, watts }
    }

    /// True if the reading carries no port at all.
    pub fn is_empty(&self) -> bool {
        self.watts.iter().all(Option::is_none)
    }
}

/// The last [`WINDOW`] of readings from one charger.
#[derive(Clone, Debug, Default)]
pub struct History {
    samples: VecDeque<Sample>,
}

/// A run of points without a gap: `(age in seconds, watts)`, oldest first.
pub type Segment = Vec<(f64, f64)>;

impl History {
    pub fn new() -> History {
        History::default()
    }

    /// Add a reading and drop those older than the window. Readings out of
    /// order and empty ones are ignored; one that follows the previous within
    /// [`MIN_SPACING`] (a read-back after a write, say) replaces it, so the
    /// buffer stays at about one reading a second.
    pub fn push(&mut self, s: Sample) {
        if s.is_empty() || self.samples.back().is_some_and(|b| s.at < b.at) {
            return;
        }
        if let Some(b) = self.samples.back_mut() {
            if s.at.duration_since(b.at) < MIN_SPACING {
                b.watts = s.watts;
                return;
            }
        }
        self.samples.push_back(s);
        while self.samples.len() > CAPACITY {
            self.samples.pop_front();
        }
        self.evict(s.at);
    }

    fn evict(&mut self, now: Instant) {
        while self
            .samples
            .front()
            .is_some_and(|f| now.saturating_duration_since(f.at) > WINDOW)
        {
            self.samples.pop_front();
        }
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub fn latest(&self) -> Option<&Sample> {
        self.samples.back()
    }

    /// The samples inside the window that ends at `now`.
    fn in_window(&self, now: Instant) -> impl Iterator<Item = &Sample> {
        self.samples
            .iter()
            .filter(move |s| s.at <= now && now.duration_since(s.at) <= WINDOW)
    }

    /// The sample closest to `age` seconds before `now`, if one lies within
    /// [`GAP`] of it.
    pub fn sample_near(&self, now: Instant, age: f64) -> Option<&Sample> {
        let age = Duration::from_secs_f64(age.max(0.0));
        let target = now.checked_sub(age)?;
        self.in_window(now)
            .map(|s| (s, abs_diff(s.at, target)))
            .filter(|(_, d)| *d <= GAP)
            .min_by_key(|(_, d)| *d)
            .map(|(s, _)| s)
    }

    /// The highest value of any series in the window (0 when empty).
    pub fn max_watts(&self, now: Instant) -> f64 {
        self.in_window(now)
            .flat_map(|s| s.watts.iter().flatten().copied())
            .fold(0.0, f64::max)
    }

    /// The lines to draw for series `series`, split at gaps, with at most
    /// about two points per bucket: the window is cut into `buckets` equal
    /// slices of time and each slice with several points keeps its lowest
    /// and highest (in time order), so peaks survive downsampling.
    pub fn segments(&self, now: Instant, series: usize, buckets: usize) -> Vec<Segment> {
        let buckets = buckets.max(1);
        let slice = WINDOW.as_secs_f64() / buckets as f64;
        let mut out: Vec<Segment> = Vec::new();
        let mut current: Segment = Vec::new();
        // The points of the bucket being collected: (bucket, points).
        let mut pending: Option<(usize, Vec<(f64, f64)>)> = None;
        let mut last_at: Option<Instant> = None;

        fn flush(pending: &mut Option<(usize, Vec<(f64, f64)>)>, into: &mut Segment) {
            if let Some((_, pts)) = pending.take() {
                into.extend(min_max(&pts));
            }
        }

        for s in self.in_window(now) {
            let broken = last_at.is_some_and(|t| s.at.duration_since(t) > GAP);
            let value = s.watts.get(series).copied().flatten();
            if broken || value.is_none() {
                flush(&mut pending, &mut current);
                if !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
            }
            last_at = Some(s.at);
            let Some(w) = value else { continue };
            let age = now.duration_since(s.at).as_secs_f64();
            let bucket = ((WINDOW.as_secs_f64() - age) / slice).floor().max(0.0) as usize;
            match &mut pending {
                Some((b, pts)) if *b == bucket => pts.push((age, w)),
                _ => {
                    flush(&mut pending, &mut current);
                    pending = Some((bucket, vec![(age, w)]));
                }
            }
        }
        flush(&mut pending, &mut current);
        if !current.is_empty() {
            out.push(current);
        }
        out
    }

    /// Statistics per series over the window ending at `now`.
    pub fn summary(&self, now: Instant) -> Summary {
        let samples: Vec<&Sample> = self.in_window(now).collect();
        let span = samples
            .first()
            .map(|f| now.duration_since(f.at))
            .unwrap_or_default();
        let series = std::array::from_fn(|i| {
            let values: Vec<f64> = samples.iter().filter_map(|s| s.watts[i]).collect();
            if values.is_empty() {
                return None;
            }
            let now_w = samples.last().and_then(|s| s.watts[i]).filter(|_| {
                samples
                    .last()
                    .is_some_and(|s| now.duration_since(s.at) <= GAP)
            });
            Some(Stats {
                now: now_w,
                average: values.iter().sum::<f64>() / values.len() as f64,
                peak: values.iter().copied().fold(0.0, f64::max),
            })
        });
        Summary {
            span,
            series,
            empty: samples.is_empty(),
        }
    }
}

fn abs_diff(a: Instant, b: Instant) -> Duration {
    if a > b {
        a - b
    } else {
        b - a
    }
}

/// The lowest and highest point of a bucket, in time order (oldest first:
/// the larger age first).
fn min_max(pts: &[(f64, f64)]) -> Vec<(f64, f64)> {
    if pts.len() <= 2 {
        return pts.to_vec();
    }
    let lo = pts
        .iter()
        .copied()
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .expect("not empty");
    let hi = pts
        .iter()
        .copied()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .expect("not empty");
    let mut v = vec![lo, hi];
    v.sort_by(|a, b| b.0.total_cmp(&a.0));
    v.dedup();
    v
}

/// One series' figures over the window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stats {
    /// The latest reading, `None` when the latest is older than [`GAP`].
    pub now: Option<f64>,
    pub average: f64,
    pub peak: f64,
}

impl Stats {
    pub fn idle(&self) -> bool {
        self.peak < IDLE_W
    }
}

/// Figures for every series; `None` for a series never reported.
#[derive(Clone, Debug, PartialEq)]
pub struct Summary {
    /// How much time the readings cover (up to [`WINDOW`]).
    pub span: Duration,
    pub series: [Option<Stats>; SERIES],
    pub empty: bool,
}

/// One line of the visible summary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SummaryRow {
    pub title: String,
    pub subtitle: String,
    /// The same with units spelled out.
    pub spoken: String,
}

fn watts(w: f64) -> String {
    format!("{w:.1} W")
}

fn watts_spoken(w: f64) -> String {
    format!("{w:.1} watts")
}

/// "10 minutes", "1 minute", "40 seconds".
pub fn span_text(span: Duration) -> String {
    let secs = span.as_secs().min(WINDOW.as_secs());
    if secs < 60 {
        let s = (secs / 10 * 10).max(secs.min(10));
        let s = if s == 0 { 1 } else { s };
        format!("{s} second{}", if s == 1 { "" } else { "s" })
    } else {
        let m = secs / 60;
        format!("{m} minute{}", if m == 1 { "" } else { "s" })
    }
}

impl Summary {
    /// The rows under the chart: one per port, then the total.
    pub fn rows(&self, labels: &[String; SERIES]) -> Vec<SummaryRow> {
        (0..SERIES)
            .map(|i| {
                let (subtitle, spoken) = match &self.series[i] {
                    None => ("No reading".to_string(), "no reading".to_string()),
                    Some(s) if s.idle() => ("Idle".to_string(), "idle".to_string()),
                    Some(s) => (
                        format!(
                            "Now {} · average {} · peak {}",
                            s.now.map_or("—".into(), watts),
                            watts(s.average),
                            watts(s.peak)
                        ),
                        format!(
                            "now {}, average {}, peak {}",
                            s.now.map_or("no reading".into(), watts_spoken),
                            watts_spoken(s.average),
                            watts_spoken(s.peak)
                        ),
                    ),
                };
                SummaryRow {
                    title: labels[i].clone(),
                    subtitle,
                    spoken,
                }
            })
            .collect()
    }

    /// One sentence for the chart's accessible description, e.g. "Last 10
    /// minutes: C1 (This Computer) now 37.8 W, average 36.2 W, peak 78.6 W;
    /// C2 idle; C3 idle; total now 37.8 W, average 36.2 W, peak 78.6 W."
    pub fn text(&self, labels: &[String; SERIES]) -> String {
        if self.empty {
            return "No readings yet.".into();
        }
        let any_active = self.series[..PORT_COUNT]
            .iter()
            .flatten()
            .any(|s| !s.idle());
        let parts: Vec<String> = (0..SERIES)
            .filter(|&i| i != TOTAL || any_active)
            .map(|i| {
                let name = if i == TOTAL {
                    "total"
                } else {
                    labels[i].as_str()
                };
                match &self.series[i] {
                    None => format!("{name} no reading"),
                    Some(s) if s.idle() => format!("{name} idle"),
                    Some(s) => format!(
                        "{name} now {}, average {}, peak {}",
                        s.now.map_or("no reading".into(), watts),
                        watts(s.average),
                        watts(s.peak)
                    ),
                }
            })
            .collect();
        format!("Last {}: {}.", span_text(self.span), parts.join("; "))
    }
}

/// The series names: "C1" or "C1 (This Computer)", …, then "Total".
pub fn labels(this: Option<ThisComputer>) -> [String; SERIES] {
    std::array::from_fn(|i| {
        if i == TOTAL {
            return "Total".to_string();
        }
        let name = PORT_NAMES[i];
        match this {
            Some(t) if t.port == i => format!("{name} (This Computer)"),
            _ => name.to_string(),
        }
    })
}

/// The Y axis: the top value and the tick step, in watts, with at most four
/// steps and at least 10 W.
pub fn y_scale(max: f64) -> (f64, f64) {
    let max = if max.is_finite() { max.max(10.0) } else { 10.0 };
    for step in [5.0, 10.0, 20.0, 25.0, 40.0, 50.0, 100.0, 200.0, 250.0] {
        let n = (max / step - 1e-9).ceil();
        if n <= 4.0 {
            return (n * step, step);
        }
    }
    let step = (max / 4.0 / 100.0).ceil() * 100.0;
    ((max / step - 1e-9).ceil() * step, step)
}

/// "now", "40 s ago", "2 min 10 s ago", for the chart's tooltip.
pub fn age_text(age: f64) -> String {
    let s = age.max(0.0).round() as u64;
    match s {
        0 => "Now".into(),
        1..=59 => format!("{s} s ago"),
        _ if s.is_multiple_of(60) => format!("{} min ago", s / 60),
        _ => format!("{} min {} s ago", s / 60, s % 60),
    }
}

/// A value for the tooltip: "37.8 W", "Idle", or "No reading".
pub fn value_text(w: Option<f64>) -> String {
    match w {
        None => "No reading".into(),
        Some(w) if w < IDLE_W => "Idle".into(),
        Some(w) => watts(w),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prime_proto::a2687::PortReading;

    fn sample(at: Instant, c1: f64) -> Sample {
        Sample {
            at,
            watts: [Some(c1), Some(0.0), Some(0.0), Some(c1)],
        }
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn from_status() {
        let s = Status {
            ports: [
                Some(PortReading {
                    mode: 1,
                    millivolts: 20000,
                    milliamps: 1890,
                    centiwatts: 3780,
                }),
                // inactive with a stale power value: 0 W
                Some(PortReading {
                    mode: 0,
                    millivolts: 0,
                    milliamps: 0,
                    centiwatts: 12,
                }),
                None,
            ],
            ..Status::default()
        };
        let t = Instant::now();
        let x = Sample::from_status(t, &s);
        assert_eq!(x.watts, [Some(37.8), Some(0.0), None, Some(37.8)]);
        assert!(Sample::from_status(t, &Status::default()).is_empty());
    }

    #[test]
    fn ring_buffer_keeps_ten_minutes() {
        let t0 = Instant::now();
        let mut h = History::new();
        for i in 0..1000 {
            h.push(sample(t0 + secs(i), i as f64));
        }
        // samples 399..=999 are within 600 s of the last
        assert_eq!(h.len(), 601);
        assert_eq!(h.latest().unwrap().watts[0], Some(999.0));
        // out of order and empty readings are ignored
        h.push(sample(t0, 1.0));
        h.push(Sample {
            at: t0 + secs(1001),
            watts: [None; SERIES],
        });
        assert_eq!(h.len(), 601);
        assert!(!h.is_empty());
    }

    #[test]
    fn close_readings_merge() {
        let t0 = Instant::now();
        let mut h = History::new();
        h.push(sample(t0, 1.0));
        h.push(sample(t0 + Duration::from_millis(200), 2.0));
        assert_eq!(h.len(), 1);
        assert_eq!(h.latest().unwrap().watts[0], Some(2.0));
        assert_eq!(h.latest().unwrap().at, t0, "keeps its place in time");
        h.push(sample(t0 + secs(1), 3.0));
        assert_eq!(h.len(), 2);
        // bursts never grow the buffer past one reading per MIN_SPACING
        for i in 0..5000 {
            h.push(sample(t0 + secs(2) + Duration::from_millis(i * 10), 1.0));
        }
        assert!(h.len() <= 2 + 50_000 / 700 + 1, "{}", h.len());
        assert!(h.len() <= CAPACITY);
    }

    #[test]
    fn segments_break_at_gaps_and_missing_values() {
        let t0 = Instant::now();
        let mut h = History::new();
        for i in 0..10 {
            h.push(sample(t0 + secs(i), 5.0));
        }
        // a 20 s pause (disconnected), then more
        for i in 30..35 {
            h.push(sample(t0 + secs(i), 7.0));
        }
        // C2 not reported in one reading
        let mut s = sample(t0 + secs(35), 7.0);
        s.watts[1] = None;
        h.push(s);
        h.push(sample(t0 + secs(36), 7.0));
        let now = t0 + secs(36);
        let c1 = h.segments(now, 0, 10_000);
        assert_eq!(c1.len(), 2);
        assert_eq!(c1[0].len(), 10);
        assert_eq!(c1[0][0], (36.0, 5.0));
        assert_eq!(c1[1].last(), Some(&(0.0, 7.0)));
        let c2 = h.segments(now, 1, 10_000);
        assert_eq!(c2.len(), 3);
        assert_eq!(c2[2], vec![(0.0, 0.0)]);
    }

    #[test]
    fn downsampling_keeps_peaks() {
        let t0 = Instant::now();
        let mut h = History::new();
        for i in 0..=600 {
            let w = if i == 301 { 99.0 } else { 10.0 };
            h.push(sample(t0 + secs(i), w));
        }
        let now = t0 + secs(600);
        let seg = h.segments(now, 0, 60);
        assert_eq!(seg.len(), 1);
        let pts = &seg[0];
        assert!(pts.len() <= 2 * 61, "{} points", pts.len());
        assert!(pts.iter().any(|p| p.1 == 99.0), "the peak survives");
        // oldest first
        assert!(pts.windows(2).all(|w| w[0].0 >= w[1].0));
        // enough buckets: every point is kept
        assert_eq!(h.segments(now, 0, 10_000)[0].len(), 601);
    }

    #[test]
    fn statistics_and_text() {
        let t0 = Instant::now();
        let mut h = History::new();
        for i in 0..600 {
            let w = if i == 100 { 78.6 } else { 36.0 };
            h.push(sample(t0 + secs(i), w));
        }
        let mut last = sample(t0 + secs(600), 37.8);
        last.watts[2] = None;
        h.push(last);
        let now = t0 + secs(600);
        let s = h.summary(now);
        let c1 = s.series[0].unwrap();
        assert_eq!(c1.now, Some(37.8));
        assert!((c1.peak - 78.6).abs() < 1e-9);
        assert!((c1.average - 36.07).abs() < 0.01);
        assert!(s.series[1].unwrap().idle());
        assert_eq!(s.span, secs(600));
        let labels = labels(Some(ThisComputer {
            port: 0,
            percent: 95,
            steps_risen: 3,
            checked_at: 0,
            confirmed: false,
        }));
        assert_eq!(
            s.text(&labels),
            "Last 10 minutes: C1 (This Computer) now 37.8 W, average 36.1 W, peak 78.6 W; \
             C2 idle; C3 idle; total now 37.8 W, average 36.1 W, peak 78.6 W."
        );
        let rows = s.rows(&labels);
        assert_eq!(rows.len(), SERIES);
        assert_eq!(rows[0].title, "C1 (This Computer)");
        assert_eq!(
            rows[0].subtitle,
            "Now 37.8 W · average 36.1 W · peak 78.6 W"
        );
        assert_eq!(
            rows[0].spoken,
            "now 37.8 watts, average 36.1 watts, peak 78.6 watts"
        );
        assert_eq!(rows[1].subtitle, "Idle");
        assert_eq!(rows[3].title, "Total");

        // a stale latest reading has no "now"
        let later = h.summary(now + secs(30));
        assert_eq!(later.series[0].unwrap().now, None);
        assert!(later
            .text(&labels)
            .contains("C1 (This Computer) now no reading"));
    }

    #[test]
    fn idle_and_empty_text() {
        let t0 = Instant::now();
        let mut h = History::new();
        assert_eq!(h.summary(t0).text(&labels(None)), "No readings yet.");
        for i in 0..40 {
            h.push(sample(t0 + secs(i), 0.0));
        }
        let mut s = sample(t0 + secs(40), 0.0);
        s.watts[2] = None;
        h.push(s);
        let s = h.summary(t0 + secs(40));
        assert_eq!(
            s.text(&labels(None)),
            "Last 40 seconds: C1 idle; C2 idle; C3 idle."
        );
        let mut h = History::new();
        h.push(Sample {
            at: t0,
            watts: [Some(1.0), None, None, Some(1.0)],
        });
        let s = h.summary(t0);
        assert_eq!(s.rows(&labels(None))[1].subtitle, "No reading");
        assert!(s
            .text(&labels(None))
            .starts_with("Last 1 second: C1 now 1.0 W"));
        assert!(s.text(&labels(None)).contains("C2 no reading"));
    }

    #[test]
    fn spans() {
        assert_eq!(span_text(secs(0)), "1 second");
        assert_eq!(span_text(secs(7)), "7 seconds");
        assert_eq!(span_text(secs(47)), "40 seconds");
        assert_eq!(span_text(secs(60)), "1 minute");
        assert_eq!(span_text(secs(185)), "3 minutes");
        assert_eq!(span_text(secs(900)), "10 minutes");
    }

    #[test]
    fn series_labels() {
        assert_eq!(labels(None), ["C1", "C2", "C3", "Total"]);
        let l = labels(Some(ThisComputer {
            port: 1,
            percent: 85,
            steps_risen: 3,
            checked_at: 0,
            confirmed: false,
        }));
        assert_eq!(l[1], "C2 (This Computer)");
    }

    #[test]
    fn y_axis() {
        assert_eq!(y_scale(0.0), (10.0, 5.0));
        assert_eq!(y_scale(10.0), (10.0, 5.0));
        assert_eq!(y_scale(37.8), (40.0, 10.0));
        assert_eq!(y_scale(78.6), (80.0, 20.0));
        assert_eq!(y_scale(80.0), (80.0, 20.0));
        assert_eq!(y_scale(95.0), (100.0, 25.0));
        assert_eq!(y_scale(140.0), (160.0, 40.0));
        assert_eq!(y_scale(160.0), (160.0, 40.0));
        assert_eq!(y_scale(f64::NAN), (10.0, 5.0));
        assert_eq!(y_scale(1000.0), (1000.0, 250.0));
    }

    #[test]
    fn nearest_sample_and_tooltip_text() {
        let t0 = Instant::now();
        let mut h = History::new();
        for i in 0..10 {
            h.push(sample(t0 + secs(i), i as f64));
        }
        let now = t0 + secs(9);
        assert_eq!(h.sample_near(now, 2.2).unwrap().watts[0], Some(7.0));
        assert!(h.sample_near(now, 30.0).is_none());
        assert_eq!(h.max_watts(now), 9.0);
        assert_eq!(age_text(0.2), "Now");
        assert_eq!(age_text(40.0), "40 s ago");
        assert_eq!(age_text(120.0), "2 min ago");
        assert_eq!(age_text(130.4), "2 min 10 s ago");
        assert_eq!(value_text(None), "No reading");
        assert_eq!(value_text(Some(0.0)), "Idle");
        assert_eq!(value_text(Some(37.84)), "37.8 W");
    }
}
