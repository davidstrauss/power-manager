//! A hidden capture path for the README screenshots, demo mode only.
//!
//! With `POWER_MANAGER_SCREENSHOT=<file.png>` the window opens at a fixed
//! size, waits for the demo data to settle, renders itself to a PNG and
//! quits. It draws the widgets with GTK's own Cairo renderer, so it needs a
//! display (any, such as Broadway) but no compositor or screen grab.
//!
//! * `POWER_MANAGER_SCREENSHOT_PAGE`: `charger` (default), `chargers` or
//!   `sign-in` (the charger list with the sign-in dialog open) or `airplane`
//!   (the charger list with the airplane network editor open) or `install`
//!   (the charger page with the firmware update's confirmation open, after
//!   the demo's fake check and download) or `updating` (the same, during
//!   the fake update) or `picture` (the charger page with the demo's sample
//!   picture chosen for the screen) or `contact-card` (the same with the
//!   contact card made from the demo's made-up details) or
//!   `card-on-charger` (that card alone, as the charger shows it: drawn by
//!   the card renderer, through the upload's JPEG path, at `SCALE` pixels
//!   per screen pixel with no smoothing; the window is not drawn).
//! * `POWER_MANAGER_SCREENSHOT_SCROLL`: `top` (default), `ports`, `travel`,
//!   `history`, `firmware`, or `picture`: the part of the page scrolled to
//!   the top.
//! * `POWER_MANAGER_SCREENSHOT_SIZE`: logical size, default `900x1000`.
//! * `POWER_MANAGER_SCREENSHOT_SCALE`: pixels per logical pixel, default 1.
//! * `POWER_MANAGER_SCREENSHOT_STYLE`: `light` (default) or `dark`.
//! * `POWER_MANAGER_SCREENSHOT_DELAY`: seconds before the capture, default 6.

use super::Window;
use adw::prelude::*;
use gtk::{glib, graphene, gsk};
use std::path::PathBuf;
use std::time::Duration;

const ENV: &str = "POWER_MANAGER_SCREENSHOT";
/// How long the overlay scrollbar stays shown after scrolling.
const SCROLLBAR_FADE: Duration = Duration::from_millis(2000);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Charger,
    Chargers,
    SignIn,
    Airplane,
    /// The charger page with the firmware update's confirmation open.
    Install,
    /// The charger page during the (fake) firmware update.
    Updating,
    /// The charger page with a screen picture chosen.
    Picture,
    /// The charger page with the contact card made from the demo's
    /// made-up details.
    ContactCard,
    /// That contact card alone, as the charger's screen shows it.
    CardOnCharger,
}

/// What to capture.
#[derive(Clone, Debug)]
pub struct Plan {
    path: PathBuf,
    page: Page,
    scroll: Option<String>,
    width: i32,
    height: i32,
    scale: f64,
    dark: bool,
    delay: Duration,
}

fn var(name: &str) -> Option<String> {
    std::env::var(format!("{ENV}_{name}"))
        .ok()
        .filter(|v| !v.is_empty())
}

/// The capture asked for, if any (only in demo mode, so a screenshot never
/// shows a real charger or account).
pub fn plan() -> Option<Plan> {
    let path = std::env::var_os(ENV).filter(|p| !p.is_empty())?;
    if crate::demo::scenario().is_none() {
        eprintln!("{ENV} works only in demo mode (--demo); ignoring it.");
        return None;
    }
    let (width, height) = var("SIZE")
        .and_then(|s| {
            let (w, h) = s.split_once('x')?;
            Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
        })
        .unwrap_or((900, 1000));
    Some(Plan {
        path: path.into(),
        page: match var("PAGE").as_deref() {
            Some("chargers") => Page::Chargers,
            Some("sign-in") => Page::SignIn,
            Some("airplane") => Page::Airplane,
            Some("install") => Page::Install,
            Some("updating") => Page::Updating,
            Some("picture") => Page::Picture,
            Some("contact-card") => Page::ContactCard,
            Some("card-on-charger") => Page::CardOnCharger,
            _ => Page::Charger,
        },
        scroll: var("SCROLL").filter(|s| s != "top"),
        width,
        height,
        scale: var("SCALE")
            .and_then(|s| s.parse().ok())
            .filter(|s: &f64| *s > 0.0)
            .unwrap_or(1.0),
        dark: var("STYLE").as_deref() == Some("dark"),
        delay: Duration::from_secs_f64(
            var("DELAY")
                .and_then(|s| s.parse().ok())
                .filter(|s: &f64| *s >= 0.0)
                .unwrap_or(6.0),
        ),
    })
}

/// Set up `window` for the capture, then capture and quit.
pub fn run(window: &Window, plan: Plan) {
    // No transitions: pages and switches are drawn in their final state.
    if let Some(s) = gtk::Settings::default() {
        s.set_gtk_enable_animations(false);
    }
    adw::StyleManager::default().set_color_scheme(if plan.dark {
        adw::ColorScheme::ForceDark
    } else {
        adw::ColorScheme::ForceLight
    });
    window.set_default_size(plan.width, plan.height);
    window.set_resizable(false);

    let w = window.downgrade();
    let page = plan.page;
    glib::timeout_add_local(Duration::from_millis(250), move || {
        let Some(w) = w.upgrade() else {
            return glib::ControlFlow::Break;
        };
        // Wait for the demo's charger list, then open the page.
        let done = match page {
            Page::Charger => w.open_demo_charger(),
            Page::Chargers => true,
            // Once the window is up and can host the dialog.
            Page::SignIn if w.is_mapped() => {
                w.show_sign_in();
                true
            }
            Page::Airplane if w.is_mapped() => {
                w.show_airplane_networks();
                true
            }
            Page::SignIn | Page::Airplane => false,
            Page::Install => w.screenshot_install_step(true),
            Page::Updating => w.screenshot_install_step(false),
            Page::Picture => w.screenshot_picture_step(),
            Page::ContactCard => w.screenshot_card_step(),
            Page::CardOnCharger => true,
        };
        if done {
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });

    // A display may hold the window under the size asked for (Broadway's
    // screen is 1024×768 without a browser), so the window is laid out at
    // that size by hand before scrolling and again before drawing it.
    let w = window.downgrade();
    let scroll = plan.scroll.clone();
    let (width, height) = (plan.width, plan.height);
    glib::timeout_add_local_once(plan.delay.saturating_sub(SCROLLBAR_FADE), move || {
        let Some(w) = w.upgrade() else { return };
        if let Some(name) = &scroll {
            w.allocate(width, height, -1, None);
            match w.screenshot_anchor(name) {
                Some(anchor) => scroll_to(&anchor),
                None => eprintln!("Unknown {ENV}_SCROLL value {name:?}."),
            }
        }
    });
    let w = window.downgrade();
    glib::timeout_add_local_once(plan.delay, move || {
        let Some(w) = w.upgrade() else { return };
        w.prepare_screenshot();
        w.allocate(plan.width, plan.height, -1, None);
        let result = match dialog_window(&w) {
            _ if plan.page == Page::CardOnCharger => save_card_on_charger(&plan),
            Some(d) => capture_drawn(&d, &plan),
            None => capture(&w, &plan),
        };
        let ok = match result {
            Ok(()) => {
                println!("Wrote {}", plan.path.display());
                true
            }
            Err(e) => {
                eprintln!("Could not write {}: {e}", plan.path.display());
                false
            }
        };
        if let Some(app) = w.application() {
            app.quit();
        }
        if !ok {
            std::process::exit(1);
        }
    });
}

/// Scroll the page so `anchor` is at the top.
fn scroll_to(anchor: &gtk::Widget) {
    let Some(sw) = anchor
        .ancestor(gtk::ScrolledWindow::static_type())
        .and_downcast::<gtk::ScrolledWindow>()
    else {
        return;
    };
    let Some(content) = sw.child() else { return };
    // Still scrollable, but without the scroll indicator that scrolling
    // brings up.
    sw.set_vscrollbar_policy(gtk::PolicyType::External);
    if let Some(p) = anchor.compute_point(&content, &graphene::Point::zero()) {
        let adj = sw.vadjustment();
        // A little space above the group; the group above stays out of
        // sight (groups are 24 px apart).
        adj.set_value((f64::from(p.y()) - 12.0).clamp(adj.lower(), adj.upper()));
    }
}

/// The window background color of the current style, read through a probe
/// widget whose text color is set to it.
fn window_background(window: &Window) -> gtk::gdk::RGBA {
    let display = WidgetExt::display(window);
    let css = gtk::CssProvider::new();
    css.load_from_string(".pm-screenshot-probe { color: var(--window-bg-color); }");
    gtk::style_context_add_provider_for_display(
        &display,
        &css,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    let probe = gtk::Label::new(None);
    probe.add_css_class("pm-screenshot-probe");
    let color = probe.color();
    gtk::style_context_remove_provider_for_display(&display, &css);
    color
}

/// A dialog shown in a window of its own (as AdwDialog does when it cannot
/// be hosted in the main window), if any.
fn dialog_window(main: &Window) -> Option<gtk::Window> {
    gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Window>().ok())
        .find(|w| w != main.upcast_ref::<gtk::Window>() && w.is_visible())
}

/// Save `window`'s last drawn frame (it is small enough for any display).
fn capture_drawn(window: &gtk::Window, plan: &Plan) -> Result<(), String> {
    let paintable = gtk::WidgetPaintable::new(Some(window));
    let (w, h) = (window.width(), window.height());
    let snapshot = gtk::Snapshot::new();
    let scale = plan.scale as f32;
    snapshot.scale(scale, scale);
    paintable.snapshot(&snapshot, f64::from(w), f64::from(h));
    render(window, snapshot, w, h, plan)
}

/// Render `window` to the plan's PNG.
fn capture(window: &Window, plan: &Plan) -> Result<(), String> {
    let (w, h) = (window.width(), window.height());
    if w <= 0 || h <= 0 {
        return Err("the window has no size".into());
    }
    let scale = plan.scale as f32;
    let snapshot = gtk::Snapshot::new();
    snapshot.scale(scale, scale);
    // The window's own CSS background is drawn by GTK around its snapshot
    // function, not by it, so draw it here.
    snapshot.append_color(
        &window_background(window),
        &graphene::Rect::new(0.0, 0.0, w as f32, h as f32),
    );
    window.draw_now(&snapshot);
    render(window, snapshot, w, h, plan)
}

fn render(
    widget: &impl IsA<gtk::Widget>,
    snapshot: gtk::Snapshot,
    w: i32,
    h: i32,
    plan: &Plan,
) -> Result<(), String> {
    let scale = plan.scale as f32;
    let node = snapshot.to_node().ok_or("nothing was drawn")?;
    let renderer = gsk::CairoRenderer::new();
    renderer
        .realize_for_display(&widget.display())
        .map_err(|e| e.to_string())?;
    let texture = renderer.render_texture(
        &node,
        Some(&graphene::Rect::new(
            0.0,
            0.0,
            w as f32 * scale,
            h as f32 * scale,
        )),
    );
    renderer.unrealize();
    if let Some(dir) = plan.path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    texture.save_to_png(&plan.path).map_err(|e| e.to_string())
}

/// Save the demo's contact card as the charger shows it: drawn, encoded as
/// for the upload, decoded again, and enlarged to a whole number of pixels
/// per screen pixel with no smoothing, so the QR modules stay crisp.
fn save_card_on_charger(plan: &Plan) -> Result<(), String> {
    use crate::contact_card::{render, SIDE};
    use prime_proto::screensaver::picture;

    let d = render::draw(&crate::demo::demo_contact_card())?;
    let (jpeg, _) = picture::encode_rgb(d.rgb, &picture::SHARP_QUALITIES)?;
    let rgb = picture::decode(jpeg.jpeg())?.image.to_rgb8().into_raw();
    let side = SIDE as usize;
    if rgb.len() != side * side * 3 {
        return Err("the card is not 240×240".into());
    }
    let k = (plan.scale.round() as usize).max(1);
    let out_side = side * k;
    let mut out = Vec::with_capacity(out_side * out_side * 3);
    for row in rgb.chunks(side * 3) {
        let mut wide = Vec::with_capacity(out_side * 3);
        for px in row.chunks(3) {
            for _ in 0..k {
                wide.extend_from_slice(px);
            }
        }
        for _ in 0..k {
            out.extend_from_slice(&wide);
        }
    }
    let texture = gtk::gdk::MemoryTexture::new(
        out_side as i32,
        out_side as i32,
        gtk::gdk::MemoryFormat::R8g8b8,
        &glib::Bytes::from_owned(out),
        out_side * 3,
    );
    if let Some(dir) = plan.path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    texture.save_to_png(&plan.path).map_err(|e| e.to_string())
}
