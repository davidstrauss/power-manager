//! Power Manager: a GNOME app for Anker Prime chargers.

mod airplane;
mod backend;
mod config;
mod contact_card;
mod demo;
mod history;
mod load_test;
mod model;
mod store;
mod switch_test;
mod this_computer;
mod travel;
mod ui;
mod update;
mod wifi;

use adw::prelude::*;
use gtk::{gio, glib};
use std::sync::atomic::{AtomicBool, Ordering};

/// `--background`: start without showing the window (autostart at login,
/// see the Background portal request in [`backend`]).
static START_HIDDEN: AtomicBool = AtomicBool::new(false);

fn main() -> glib::ExitCode {
    let args = demo::init(std::env::args().collect());
    glib::set_application_name(config::APP_NAME);
    let app = adw::Application::builder()
        .application_id(config::APP_ID)
        .build();
    if demo::scenario().is_some() {
        // Run beside the real app rather than handing over to it.
        app.set_flags(gio::ApplicationFlags::NON_UNIQUE);
    }
    app.add_main_option(
        "background",
        glib::Char::from(0),
        glib::OptionFlags::NONE,
        glib::OptionArg::None,
        "Start without a window, watching for airplane Wi-Fi",
        None,
    );
    app.connect_handle_local_options(|app, options| {
        if options.contains("background") {
            // Already running: there is nothing more to start.
            if app.register(gio::Cancellable::NONE).is_ok() && app.is_remote() {
                return std::ops::ControlFlow::Break(glib::ExitCode::SUCCESS);
            }
            START_HIDDEN.store(demo::scenario().is_none(), Ordering::Relaxed);
        }
        std::ops::ControlFlow::Continue(())
    });
    app.connect_startup(|app| {
        let about = gio::ActionEntry::builder("about")
            .activate(|app: &adw::Application, _, _| show_about(app))
            .build();
        let quit = gio::ActionEntry::builder("quit")
            .activate(|app: &adw::Application, _, _| app.quit())
            .build();
        // A notification's default action, and its "Turn On" button.
        let show = gio::ActionEntry::builder("show-window")
            .activate(|app: &adw::Application, _, _| app.activate())
            .build();
        let travel_on = gio::ActionEntry::builder("travel-on")
            .activate(|app: &adw::Application, _, _| {
                if let Some(w) = main_window(app) {
                    w.turn_travel_on();
                }
            })
            .build();
        app.add_action_entries([about, quit, show, travel_on]);
        app.set_accels_for_action("app.quit", &["<primary>q"]);
        app.set_accels_for_action("window.close", &["<primary>w"]);
        app.set_accels_for_action("win.refresh", &["<primary>r", "F5"]);
    });
    app.connect_activate(|app| {
        // The window may be hidden (running in the background).
        if let Some(w) = main_window(app) {
            w.present();
            return;
        }
        let w = ui::Window::new(app);
        if START_HIDDEN.swap(false, Ordering::Relaxed) {
            w.start_hidden();
        } else {
            w.present();
        }
    });
    app.run_with_args(&args)
}

fn main_window(app: &adw::Application) -> Option<ui::Window> {
    app.windows()
        .into_iter()
        .find_map(|w| w.downcast::<ui::Window>().ok())
}

fn show_about(app: &adw::Application) {
    let about = adw::AboutDialog::builder()
        .application_name(config::APP_NAME)
        .application_icon(config::APP_ID)
        .version(config::VERSION)
        .developer_name("David Strauss")
        .license("Licensed under the MIT license or the Apache License 2.0, at your option.")
        .comments(
            "Live port status and screen brightness for Anker Prime chargers. \
             Not affiliated with Anker.",
        )
        .build();
    about.present(main_window(app).as_ref());
}
