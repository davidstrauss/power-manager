//! The power history chart: one line per port plus the total over the last
//! ten minutes, drawn with GSK paths.
//!
//! Identity never rests on colour alone: every series has its own dash
//! pattern, the legend names each one (the "This Computer" port included),
//! the line ends carry the short names where they do not collide, and the
//! total is also a light wash under its line. Colours come from the GNOME
//! palette, chosen and checked for colour-vision-deficiency separation on the
//! light and dark card surfaces; text stays in the foreground colour.
//!
//! For screen readers the chart is an image with a name and a description
//! (the summary, set by the window every ten seconds). The data is redrawn at
//! most once a second, and not while the window is hidden.

use crate::history::{self, History, GAP, SERIES, TOTAL, WINDOW};
use adw::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk, pango};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// The data is redrawn at most this often.
const MIN_REDRAW: Duration = Duration::from_secs(1);

/// Port colours, light style: GNOME blue 4, orange 4, green 5.
const LIGHT: [u32; 3] = [0x1c71d8, 0xe66100, 0x26a269];
/// Port colours, dark style: GNOME blue 2, orange 4, green 5.
const DARK: [u32; 3] = [0x62a0ea, 0xe66100, 0x26a269];

/// Dash pattern per series (empty: solid): C1 solid, C2 dashed, C3 dotted,
/// total dash-dot.
const DASHES: [&[f32]; SERIES] = [&[], &[7.0, 4.0], &[0.1, 4.5], &[9.0, 3.0, 1.5, 3.0]];

const LINE_W: f32 = 2.0;
pub(super) const KEY_W: f32 = 20.0;

/// A port's line colour in the current style (shared with the load test
/// chart, so a port looks the same in both).
pub(super) fn port_color(port: usize) -> gdk::RGBA {
    let palette = if adw::StyleManager::default().is_dark() {
        DARK
    } else {
        LIGHT
    };
    rgb(palette[port])
}

/// A port's line: its width and dash pattern, as in the history chart.
pub(super) fn port_stroke(port: usize, width: f32) -> gsk::Stroke {
    let s = stroke(port);
    s.set_line_width(width);
    s
}

fn rgb(hex: u32) -> gdk::RGBA {
    gdk::RGBA::new(
        ((hex >> 16) & 0xff) as f32 / 255.0,
        ((hex >> 8) & 0xff) as f32 / 255.0,
        (hex & 0xff) as f32 / 255.0,
        1.0,
    )
}

fn stroke(series: usize) -> gsk::Stroke {
    let s = gsk::Stroke::new(if series == TOTAL { 1.5 } else { LINE_W });
    s.set_line_join(gsk::LineJoin::Round);
    s.set_line_cap(gsk::LineCap::Round);
    s.set_dash(DASHES[series]);
    s
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct HistoryChart {
        pub history: RefCell<Option<Rc<RefCell<History>>>>,
        pub labels: RefCell<[String; SERIES]>,
        pub last_draw: Cell<Option<Instant>>,
        pub pending: RefCell<Option<glib::SourceId>>,
        /// New data arrived while the chart could not be drawn.
        pub stale: Cell<bool>,
        /// The plot's left and right edges, for the tooltip.
        pub plot_x: Cell<(f32, f32)>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for HistoryChart {
        const NAME: &'static str = "PmHistoryChart";
        type Type = super::HistoryChart;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("pm-history-chart");
            klass.set_accessible_role(gtk::AccessibleRole::Img);
        }
    }

    impl ObjectImpl for HistoryChart {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            self.labels.replace(history::labels(None));
            obj.set_focusable(true);
            obj.set_has_tooltip(true);
            obj.update_property(&[
                gtk::accessible::Property::Label("Power history chart"),
                gtk::accessible::Property::Description("No readings yet."),
            ]);
            obj.connect_query_tooltip(|chart, x, _y, keyboard, tooltip| {
                match chart.tooltip_text(f64::from(x), keyboard) {
                    Some(t) => {
                        tooltip.set_text(Some(&t));
                        true
                    }
                    None => false,
                }
            });
            let style = adw::StyleManager::default();
            for prop in ["dark", "high-contrast", "accent-color-rgba"] {
                let w = obj.downgrade();
                style.connect_notify_local(Some(prop), move |_, _| {
                    if let Some(w) = w.upgrade() {
                        w.queue_draw();
                    }
                });
            }
        }

        fn dispose(&self) {
            if let Some(id) = self.pending.take() {
                id.remove();
            }
        }
    }

    impl WidgetImpl for HistoryChart {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            match orientation {
                gtk::Orientation::Horizontal => (200, 400, -1, -1),
                _ => (170, 210, -1, -1),
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            self.obj().draw(snapshot);
        }

        fn map(&self) {
            self.parent_map();
            self.obj().resume();
        }

        fn state_flags_changed(&self, old: &gtk::StateFlags) {
            self.parent_state_flags_changed(old);
            let now = self.obj().state_flags();
            if (now ^ *old).contains(gtk::StateFlags::FOCUS_VISIBLE) {
                self.obj().queue_draw();
            }
        }
    }
}

glib::wrapper! {
    pub struct HistoryChart(ObjectSubclass<imp::HistoryChart>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for HistoryChart {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl HistoryChart {
    /// Show another charger's history (or none).
    pub fn set_history(&self, h: Option<Rc<RefCell<History>>>) {
        self.imp().history.replace(h);
        self.redraw_now();
    }

    /// The series names, as in [`history::labels`].
    pub fn set_labels(&self, labels: [String; SERIES]) {
        if *self.imp().labels.borrow() != labels {
            self.imp().labels.replace(labels);
            self.redraw_now();
        }
    }

    /// The history gained a reading: redraw, at most once a second.
    pub fn data_changed(&self) {
        let imp = self.imp();
        if !self.can_draw() {
            imp.stale.set(true);
            return;
        }
        if imp.pending.borrow().is_some() {
            return;
        }
        match imp.last_draw.get().map(|t| t.elapsed()) {
            Some(d) if d < MIN_REDRAW => {
                let w = self.downgrade();
                let id = glib::timeout_add_local_once(MIN_REDRAW - d, move || {
                    if let Some(w) = w.upgrade() {
                        w.imp().pending.take();
                        w.redraw_now();
                    }
                });
                imp.pending.replace(Some(id));
            }
            _ => self.redraw_now(),
        }
    }

    /// Catch up after the chart or its window was hidden.
    pub fn resume(&self) {
        if self.imp().stale.get() {
            self.redraw_now();
        }
    }

    fn redraw_now(&self) {
        let imp = self.imp();
        if self.can_draw() {
            imp.stale.set(false);
            imp.last_draw.set(Some(Instant::now()));
            self.queue_draw();
        } else {
            imp.stale.set(true);
        }
    }

    fn can_draw(&self) -> bool {
        self.is_drawable()
            && self
                .root()
                .and_downcast::<gtk::Window>()
                .is_none_or(|w| w.is_visible() && !w.is_suspended())
    }

    fn tooltip_text(&self, x: f64, keyboard: bool) -> Option<String> {
        let imp = self.imp();
        let (left, right) = imp.plot_x.get();
        let (left, right) = (f64::from(left), f64::from(right));
        if right <= left {
            return None;
        }
        let age = if keyboard {
            0.0
        } else if x < left - 4.0 || x > right + 4.0 {
            return None;
        } else {
            ((right - x) / (right - left)).clamp(0.0, 1.0) * WINDOW.as_secs_f64()
        };
        let now = Instant::now();
        let hist = imp.history.borrow();
        let h = hist.as_ref()?.borrow();
        let s = h.sample_near(now, age)?;
        let labels = imp.labels.borrow();
        let mut lines = vec![history::age_text(now.duration_since(s.at).as_secs_f64())];
        for (label, w) in labels.iter().zip(s.watts) {
            lines.push(format!("{label}: {}", history::value_text(w)));
        }
        Some(lines.join("\n"))
    }

    fn layout(&self, text: &str) -> pango::Layout {
        let l = self.create_pango_layout(Some(text));
        let attrs = pango::AttrList::new();
        attrs.insert(pango::AttrFloat::new_scale(0.83));
        attrs.insert(pango::AttrFontFeatures::new("tnum 1"));
        l.set_attributes(Some(&attrs));
        l
    }

    fn draw(&self, snapshot: &gtk::Snapshot) {
        let imp = self.imp();
        let w = self.width() as f32;
        let h = self.height() as f32;
        if w < 1.0 || h < 1.0 {
            return;
        }
        let style = adw::StyleManager::default();
        let fg = self.color();
        let ink = |a: f32| gdk::RGBA::new(fg.red(), fg.green(), fg.blue(), fg.alpha() * a);
        let hc = style.is_high_contrast();
        let text_color = ink(if hc { 1.0 } else { 0.8 });
        let grid = ink(if hc { 0.35 } else { 0.12 });
        let baseline = ink(if hc { 0.7 } else { 0.32 });
        let wash = ink(if hc { 0.14 } else { 0.08 });
        let palette = if style.is_dark() { DARK } else { LIGHT };
        let colors: [gdk::RGBA; SERIES] = std::array::from_fn(|i| {
            if i == TOTAL {
                ink(0.85)
            } else {
                rgb(palette[i])
            }
        });
        let labels = imp.labels.borrow().clone();

        let text_at = |l: &pango::Layout, x: f32, y: f32| {
            snapshot.save();
            snapshot.translate(&graphene::Point::new(x.round(), y.round()));
            snapshot.append_layout(l, &text_color);
            snapshot.restore();
        };
        let size = |l: &pango::Layout| {
            let (a, b) = l.pixel_size();
            (a as f32, b as f32)
        };

        if self.has_visible_focus() {
            let accent = style.accent_color_rgba();
            let r = gsk::RoundedRect::from_rect(graphene::Rect::new(0.0, 0.0, w, h), 6.0);
            snapshot.append_border(&r, &[2.0; 4], &[accent; 4]);
        }

        // Legend: a line key and the full name of every series.
        let line_h = size(&self.layout("C1")).1;
        let (mut x, mut y) = (0.0f32, 0.0f32);
        for (i, label) in labels.iter().enumerate() {
            let l = self.layout(label);
            let item_w = KEY_W + 5.0 + size(&l).0;
            if x > 0.0 && x + item_w > w {
                x = 0.0;
                y += line_h + 2.0;
            }
            let ky = (y + line_h / 2.0).round();
            if i == TOTAL {
                snapshot.append_color(
                    &wash,
                    &graphene::Rect::new(x, ky, KEY_W, line_h / 2.0 - 1.0),
                );
            }
            let b = gsk::PathBuilder::new();
            b.move_to(x + 1.0, ky);
            b.line_to(x + KEY_W - 1.0, ky);
            snapshot.append_stroke(&b.to_path(), &stroke(i), &colors[i]);
            text_at(&l, x + KEY_W + 5.0, y);
            x += item_w + 14.0;
        }
        let legend_h = y + line_h + 10.0;

        // Scale and plot area.
        let now = Instant::now();
        let hist = imp.history.borrow().clone();
        let max = hist.as_ref().map_or(0.0, |h| h.borrow().max_watts(now));
        let (top, step) = history::y_scale(max);
        let ticks = (top / step).round() as usize;
        let tick_labels: Vec<pango::Layout> = (0..=ticks)
            .map(|k| self.layout(&format!("{:.0} W", k as f64 * step)))
            .collect();
        let y_label_w = tick_labels.iter().map(|l| size(l).0).fold(0.0, f32::max);
        let end_w = ["C1", "C2", "C3", "Total"]
            .iter()
            .map(|t| size(&self.layout(t)).0)
            .fold(0.0, f32::max);
        let left = y_label_w + 8.0;
        let right = w - end_w - 12.0;
        let top_y = legend_h + line_h / 2.0;
        let bottom = h - line_h - 6.0;
        if right - left < 40.0 || bottom - top_y < 30.0 {
            imp.plot_x.set((0.0, 0.0));
            return;
        }
        imp.plot_x.set((left, right));
        let window = WINDOW.as_secs_f64() as f32;
        let x_of = |age: f64| right - (age as f32 / window) * (right - left);
        let y_of = |watts: f64| bottom - (watts / top) as f32 * (bottom - top_y);

        // Horizontal gridlines with their labels; the zero line is the baseline.
        for (k, l) in tick_labels.iter().enumerate() {
            let gy = y_of(k as f64 * step).round();
            let c = if k == 0 { &baseline } else { &grid };
            snapshot.append_color(c, &graphene::Rect::new(left, gy - 0.5, right - left, 1.0));
            let (lw, lh) = size(l);
            text_at(l, left - 8.0 - lw, gy - lh / 2.0);
        }
        // Time labels.
        let tl = self.layout("\u{2212}10 min");
        text_at(&tl, left, bottom + 4.0);
        let ml = self.layout("\u{2212}5 min");
        text_at(&ml, (left + right) / 2.0 - size(&ml).0 / 2.0, bottom + 4.0);
        let nl = self.layout("now");
        text_at(&nl, right - size(&nl).0, bottom + 4.0);

        let Some(hist) = hist else { return };
        let hist = hist.borrow();
        let buckets = (right - left).max(1.0) as usize;
        let segments: Vec<Vec<history::Segment>> = (0..SERIES)
            .map(|i| hist.segments(now, i, buckets))
            .collect();

        snapshot.push_clip(&graphene::Rect::new(
            left - 4.0,
            top_y - 4.0,
            right - left + 8.0,
            bottom - top_y + 8.0,
        ));
        // The total first, as a wash under a dash-dot line, then the ports.
        for seg in &segments[TOTAL] {
            if seg.len() < 2 {
                continue;
            }
            let b = gsk::PathBuilder::new();
            b.move_to(x_of(seg[0].0), bottom);
            for &(age, watts) in seg {
                b.line_to(x_of(age), y_of(watts));
            }
            b.line_to(x_of(seg[seg.len() - 1].0), bottom);
            b.close();
            snapshot.append_fill(&b.to_path(), gsk::FillRule::Winding, &wash);
        }
        for i in [TOTAL, 0, 1, 2] {
            for seg in &segments[i] {
                let b = gsk::PathBuilder::new();
                for (n, &(age, watts)) in seg.iter().enumerate() {
                    if n == 0 {
                        b.move_to(x_of(age), y_of(watts));
                    } else {
                        b.line_to(x_of(age), y_of(watts));
                    }
                }
                if seg.len() == 1 {
                    b.line_to(x_of(seg[0].0) + 0.5, y_of(seg[0].1));
                }
                snapshot.append_stroke(&b.to_path(), &stroke(i), &colors[i]);
            }
        }
        snapshot.pop();

        // End dots and short end labels for lines that reach "now". Labels
        // that would collide are left out (the legend names every line):
        // the "This Computer" port first, then the total, then the others.
        let ends: Vec<(usize, f32, f32)> = (0..SERIES)
            .filter_map(|i| {
                let &(age, watts) = segments[i].last()?.last()?;
                (age <= GAP.as_secs_f64()).then(|| (i, x_of(age), y_of(watts)))
            })
            .collect();
        for &(i, ex, ey) in &ends {
            let b = gsk::PathBuilder::new();
            b.add_circle(&graphene::Point::new(ex, ey), 3.5);
            snapshot.append_fill(&b.to_path(), gsk::FillRule::Winding, &colors[i]);
        }
        let mut order: Vec<(usize, f32)> = ends.iter().map(|&(i, _, y)| (i, y)).collect();
        order.sort_by_key(|&(i, _)| {
            if labels[i].contains("Computer") {
                0
            } else if i == TOTAL {
                1
            } else {
                2 + i
            }
        });
        let mut placed: Vec<(f32, f32)> = Vec::new();
        for (i, ey) in order {
            let short = labels[i].split(' ').next().unwrap_or_default();
            let l = self.layout(short);
            let (_, lh) = size(&l);
            let y0 = (ey - lh / 2.0).clamp(0.0, h - lh);
            let y1 = y0 + lh;
            if placed.iter().any(|&(a, b)| y0 < b + 1.0 && a < y1 + 1.0) {
                continue;
            }
            placed.push((y0, y1));
            text_at(&l, right + 8.0, y0);
        }
    }
}
