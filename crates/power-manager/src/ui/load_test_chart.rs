//! The live chart of the "this computer" load test: the load steps as
//! shaded bands (as they really ran; the steps still to come are lighter),
//! and each port's change in power since before the test, one dot per
//! reading, in the history chart's colours and dash patterns. The matched
//! port is drawn heavier once the test ends.
//!
//! Only real readings are drawn: the chart is redrawn when a new reading,
//! a step or the result arrives, never animated in between. For screen
//! readers it is an image whose description (set by the window) carries
//! every port's score.

use super::history_chart::{port_color, port_stroke, KEY_W};
use crate::load_test::{schedule_secs, RunView, LEAD_IN};
use adw::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk, pango};
use prime_proto::a2687::{PORT_COUNT, PORT_NAMES};
use std::cell::RefCell;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct LoadTestChart {
        pub view: RefCell<Option<RunView>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LoadTestChart {
        const NAME: &'static str = "PmLoadTestChart";
        type Type = super::LoadTestChart;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("pm-load-test-chart");
            klass.set_accessible_role(gtk::AccessibleRole::Img);
        }
    }

    impl ObjectImpl for LoadTestChart {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_focusable(true);
            obj.update_property(&[
                gtk::accessible::Property::Label("Load test chart"),
                gtk::accessible::Property::Description("No readings yet."),
            ]);
            let style = adw::StyleManager::default();
            for prop in ["dark", "high-contrast"] {
                let w = obj.downgrade();
                style.connect_notify_local(Some(prop), move |_, _| {
                    if let Some(w) = w.upgrade() {
                        w.queue_draw();
                    }
                });
            }
        }
    }

    impl WidgetImpl for LoadTestChart {
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            match orientation {
                gtk::Orientation::Horizontal => (220, 400, -1, -1),
                _ => (170, 190, -1, -1),
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            self.obj().draw(snapshot);
        }

        fn state_flags_changed(&self, old: &gtk::StateFlags) {
            self.parent_state_flags_changed(old);
            if (self.obj().state_flags() ^ *old).contains(gtk::StateFlags::FOCUS_VISIBLE) {
                self.obj().queue_draw();
            }
        }
    }
}

glib::wrapper! {
    pub struct LoadTestChart(ObjectSubclass<imp::LoadTestChart>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for LoadTestChart {
    fn default() -> Self {
        glib::Object::new()
    }
}

/// The Y axis for changes between `lo` and `hi` watts: its ends and step.
fn y_axis(lo: f64, hi: f64) -> (f64, f64, f64) {
    let lo = lo.min(-2.0);
    let hi = hi.max(8.0);
    let step = if hi - lo > 40.0 {
        20.0
    } else if hi - lo > 18.0 {
        10.0
    } else {
        5.0
    };
    ((lo / step).floor() * step, (hi / step).ceil() * step, step)
}

impl LoadTestChart {
    pub fn set_view(&self, v: Option<RunView>) {
        self.imp().view.replace(v);
        self.queue_draw();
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
        let w = self.width() as f32;
        let h = self.height() as f32;
        if w < 1.0 || h < 1.0 {
            return;
        }
        let view = self.imp().view.borrow();
        let Some(v) = view.as_ref() else { return };
        let style = adw::StyleManager::default();
        let fg = self.color();
        let ink = |a: f32| gdk::RGBA::new(fg.red(), fg.green(), fg.blue(), fg.alpha() * a);
        let hc = style.is_high_contrast();
        let text_color = ink(if hc { 1.0 } else { 0.8 });
        let grid = ink(if hc { 0.35 } else { 0.12 });
        let baseline = ink(if hc { 0.7 } else { 0.32 });
        let busy = ink(if hc { 0.22 } else { 0.10 });
        let planned = ink(if hc { 0.10 } else { 0.04 });
        let size = |l: &pango::Layout| {
            let (a, b) = l.pixel_size();
            (a as f32, b as f32)
        };
        let text_at = |l: &pango::Layout, x: f32, y: f32| {
            snapshot.save();
            snapshot.translate(&graphene::Point::new(x.round(), y.round()));
            snapshot.append_layout(l, &text_color);
            snapshot.restore();
        };

        if self.has_visible_focus() {
            let accent = style.accent_color_rgba();
            let r = gsk::RoundedRect::from_rect(graphene::Rect::new(0.0, 0.0, w, h), 6.0);
            snapshot.append_border(&r, &[2.0; 4], &[accent; 4]);
        }

        let matched = v.matched();
        let done = !v.active();
        // Legend: each port with its live score, then the load band.
        let line_h = size(&self.layout("C1")).1;
        let (mut x, mut y) = (0.0f32, 0.0f32);
        let mut item = |key: &dyn Fn(f32, f32), label: &str| {
            let l = self.layout(label);
            let item_w = KEY_W + 5.0 + size(&l).0;
            if x > 0.0 && x + item_w > w {
                x = 0.0;
                y += line_h + 2.0;
            }
            key(x, (y + line_h / 2.0).round());
            text_at(&l, x + KEY_W + 5.0, y);
            x += item_w + 14.0;
        };
        for p in 0..PORT_COUNT {
            let s = &v.scores[p];
            let label = if s.readings == 0 {
                format!("{} no reading", PORT_NAMES[p])
            } else if s.idle {
                format!("{} idle", PORT_NAMES[p])
            } else if matched == Some(p) {
                format!("{} {}% match", PORT_NAMES[p], s.percent())
            } else {
                format!("{} {}%", PORT_NAMES[p], s.percent())
            };
            let width = if matched == Some(p) { 3.5 } else { 2.0 };
            item(
                &|kx, ky| {
                    let b = gsk::PathBuilder::new();
                    b.move_to(kx + 1.0, ky);
                    b.line_to(kx + KEY_W - 1.0, ky);
                    snapshot.append_stroke(&b.to_path(), &port_stroke(p, width), &port_color(p));
                },
                &label,
            );
        }
        item(
            &|kx, ky| {
                snapshot.append_color(
                    &busy,
                    &graphene::Rect::new(kx, ky - line_h / 2.0 + 2.0, KEY_W, line_h - 4.0),
                );
            },
            "Processor busy",
        );
        let legend_h = y + line_h + 10.0;

        // Scales.
        let changes: Vec<Vec<(f64, f64)>> = (0..PORT_COUNT).map(|p| v.changes(p)).collect();
        let (lo, hi) = changes
            .iter()
            .flatten()
            .fold((0.0f64, 0.0f64), |(a, b), &(_, d)| (a.min(d), b.max(d)));
        let (y_lo, y_hi, step) = y_axis(lo, hi);
        let first = v.samples.first().map_or(0.0, |s| s.0);
        let x_lo = first.min(-LEAD_IN.as_secs_f64());
        let x_hi = schedule_secs() + 0.5;
        let ticks = ((y_hi - y_lo) / step).round() as usize;
        let tick_labels: Vec<(f64, pango::Layout)> = (0..=ticks)
            .map(|k| {
                let val = y_lo + k as f64 * step;
                let text = if val > 0.0 {
                    format!("+{val:.0} W")
                } else if val < 0.0 {
                    format!("\u{2212}{:.0} W", -val)
                } else {
                    "0 W".into()
                };
                (val, self.layout(&text))
            })
            .collect();
        let y_label_w = tick_labels.iter().map(|l| size(&l.1).0).fold(0.0, f32::max);
        let left = y_label_w + 8.0;
        let right = w - 8.0;
        let top = legend_h + line_h / 2.0;
        let bottom = h - line_h - 6.0;
        if right - left < 40.0 || bottom - top < 30.0 {
            return;
        }
        let x_of = |t: f64| left + ((t - x_lo) / (x_hi - x_lo)) as f32 * (right - left);
        let y_of = |d: f64| bottom - ((d - y_lo) / (y_hi - y_lo)) as f32 * (bottom - top);

        // The load as it ran (an open step reaches "now"), and the steps
        // still to come.
        for &(s, e) in &v.intervals {
            let e = e.unwrap_or(v.now).max(s);
            snapshot.append_color(
                &busy,
                &graphene::Rect::new(x_of(s), top, x_of(e) - x_of(s), bottom - top),
            );
        }
        for (s, e) in v.upcoming() {
            snapshot.append_color(
                &planned,
                &graphene::Rect::new(x_of(s), top, x_of(e) - x_of(s), bottom - top),
            );
        }
        // Gridlines; the zero line is the baseline.
        for (val, l) in &tick_labels {
            let gy = y_of(*val).round();
            let c = if *val == 0.0 { &baseline } else { &grid };
            snapshot.append_color(c, &graphene::Rect::new(left, gy - 0.5, right - left, 1.0));
            let (lw, lh) = size(l);
            text_at(l, left - 8.0 - lw, gy - lh / 2.0);
        }
        // Time labels.
        let mut placed_x = f32::NEG_INFINITY;
        for t in [x_lo, 0.0, 5.0, 10.0, 15.0] {
            let text = if t < 0.0 {
                format!("\u{2212}{:.0} s", -t)
            } else {
                format!("{t:.0} s")
            };
            let l = self.layout(&text);
            let lw = size(&l).0;
            let lx = (x_of(t) - lw / 2.0).clamp(left, right - lw);
            if lx < placed_x + 6.0 {
                continue;
            }
            text_at(&l, lx, bottom + 4.0);
            placed_x = lx + lw;
        }
        // "Now" while the test runs.
        if !done {
            let nx = x_of(v.now.clamp(x_lo, x_hi)).round();
            snapshot.append_color(
                &baseline,
                &graphene::Rect::new(nx - 0.5, top, 1.0, bottom - top),
            );
        }

        // The ports: the matched one last, on top.
        let mut order: Vec<usize> = (0..PORT_COUNT).collect();
        order.sort_by_key(|&p| matched == Some(p));
        for p in order {
            let pts = &changes[p];
            if pts.is_empty() {
                continue;
            }
            let mut color = port_color(p);
            if done && matched.is_some() && matched != Some(p) {
                color = gdk::RGBA::new(color.red(), color.green(), color.blue(), 0.5);
            }
            let width = if matched == Some(p) { 3.5 } else { 2.0 };
            let b = gsk::PathBuilder::new();
            for (n, &(t, d)) in pts.iter().enumerate() {
                if n == 0 {
                    b.move_to(x_of(t), y_of(d));
                } else {
                    b.line_to(x_of(t), y_of(d));
                }
            }
            if pts.len() > 1 {
                snapshot.append_stroke(&b.to_path(), &port_stroke(p, width), &color);
            }
            // One dot per reading.
            let dots = gsk::PathBuilder::new();
            for &(t, d) in pts {
                dots.add_circle(&graphene::Point::new(x_of(t), y_of(d)), width.max(2.5));
            }
            snapshot.append_fill(&dots.to_path(), gsk::FillRule::Winding, &color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::y_axis;

    #[test]
    fn axis() {
        assert_eq!(y_axis(0.0, 0.0), (-5.0, 10.0, 5.0));
        assert_eq!(y_axis(-0.4, 9.2), (-5.0, 10.0, 5.0));
        assert_eq!(y_axis(-1.0, 22.0), (-10.0, 30.0, 10.0));
        assert_eq!(y_axis(-3.0, 45.0), (-20.0, 60.0, 20.0));
    }
}
