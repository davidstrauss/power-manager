//! Power Manager: a GNOME app for Anker Prime chargers.

mod airplane;
mod backend;
mod config;
mod demo;
mod history;
mod model;
mod store;
mod this_computer;
mod travel;
mod ui;
mod wifi;

use adw::prelude::*;
use gtk::{gio, glib};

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
    app.connect_startup(|app| {
        let about = gio::ActionEntry::builder("about")
            .activate(|app: &adw::Application, _, _| show_about(app))
            .build();
        let quit = gio::ActionEntry::builder("quit")
            .activate(|app: &adw::Application, _, _| app.quit())
            .build();
        app.add_action_entries([about, quit]);
        app.set_accels_for_action("app.quit", &["<primary>q"]);
        app.set_accels_for_action("window.close", &["<primary>w"]);
        app.set_accels_for_action("win.refresh", &["<primary>r", "F5"]);
    });
    app.connect_activate(|app| {
        if let Some(w) = app.active_window() {
            w.present();
            return;
        }
        ui::Window::new(app).present();
    });
    app.run_with_args(&args)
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
    about.present(app.active_window().as_ref());
}
