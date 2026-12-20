//! The main window: welcome page, charger list and charger page.

use super::port_group::PortGroup;
use super::sign_in::SignInDialog;
use crate::backend::{ChargerEvent, Cmd, Event};
use crate::config::{APP_ID, APP_NAME};
use crate::model::{
    charger_view, merge_entries, start_page, AccountDevice, BrightnessSync, ChargerEntry,
    ConnInput, ConnState, EndReason, IdentityKind, NearbyCharger, Source, StartPage, ThisComputer,
};
use crate::store::{AccountSummary, AppState};
use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::{gio, glib};
use prime_proto::a2687::Status;
use std::cell::{Cell, OnceCell, RefCell};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// How long the brightness control must rest before the value is sent.
const BRIGHTNESS_DEBOUNCE: Duration = Duration::from_millis(400);

mod imp {
    use super::*;

    #[derive(Default, gtk::CompositeTemplate)]
    #[template(file = "window.ui")]
    pub struct Window {
        #[template_child]
        pub toasts: TemplateChild<adw::ToastOverlay>,
        #[template_child]
        pub nav: TemplateChild<adw::NavigationView>,
        #[template_child]
        pub welcome_status: TemplateChild<adw::StatusPage>,
        #[template_child]
        pub refresh_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub refresh_spinner: TemplateChild<adw::Spinner>,
        #[template_child]
        pub account_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub guest_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub detect_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub charger_title: TemplateChild<adw::WindowTitle>,
        #[template_child]
        pub charger_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub state_page: TemplateChild<adw::StatusPage>,
        #[template_child]
        pub state_spinner: TemplateChild<adw::Spinner>,
        #[template_child]
        pub reconnect_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub pair_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub total_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub firmware_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub serial_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub brightness_row: TemplateChild<adw::SpinRow>,
        #[template_child]
        pub port1: TemplateChild<PortGroup>,
        #[template_child]
        pub port2: TemplateChild<PortGroup>,
        #[template_child]
        pub port3: TemplateChild<PortGroup>,

        pub cmd: OnceCell<mpsc::UnboundedSender<Cmd>>,
        pub account: RefCell<Option<AccountSummary>>,
        pub state: RefCell<AppState>,
        pub devices: RefCell<Vec<AccountDevice>>,
        pub devices_error: RefCell<Option<String>>,
        pub nearby: RefCell<Option<Vec<NearbyCharger>>>,
        pub nearby_error: RefCell<Option<String>>,
        pub rows: RefCell<Vec<(adw::PreferencesGroup, gtk::Widget)>>,
        pub sign_in: RefCell<Option<SignInDialog>>,

        pub current: RefCell<Option<ChargerEntry>>,
        pub identity: Cell<Option<IdentityKind>>,
        pub session: Cell<u64>,
        pub conn: RefCell<Option<ConnState>>,
        pub was_live: Cell<bool>,
        pub status: RefCell<Option<Status>>,
        pub this_computer: Cell<Option<ThisComputer>>,
        pub brightness: RefCell<BrightnessSync>,
        pub debounce: RefCell<Option<glib::SourceId>>,
        /// Set while the code (not the user) changes a control.
        pub updating: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Window {
        const NAME: &'static str = "PmWindow";
        type Type = super::Window;
        type ParentType = adw::ApplicationWindow;

        fn class_init(klass: &mut Self::Class) {
            PortGroup::ensure_type();
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for Window {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().setup();
        }
    }

    impl WidgetImpl for Window {}
    impl WindowImpl for Window {}
    impl ApplicationWindowImpl for Window {}
    impl AdwApplicationWindowImpl for Window {}
}

glib::wrapper! {
    pub struct Window(ObjectSubclass<imp::Window>)
        @extends adw::ApplicationWindow, gtk::ApplicationWindow, gtk::Window, gtk::Widget,
        @implements gio::ActionGroup, gio::ActionMap, gtk::Accessible, gtk::Buildable,
                    gtk::ConstraintTarget, gtk::Native, gtk::Root, gtk::ShortcutManager;
}

impl Window {
    pub fn new(app: &adw::Application) -> Self {
        glib::Object::builder().property("application", app).build()
    }

    fn send(&self, c: Cmd) {
        if let Some(tx) = self.imp().cmd.get() {
            let _ = tx.send(c);
        }
    }

    fn toast(&self, msg: &str) {
        self.imp().toasts.add_toast(adw::Toast::new(msg));
    }

    fn setup(&self) {
        let imp = self.imp();
        self.set_title(Some(APP_NAME));
        self.set_icon_name(Some(APP_ID));
        let has_icon = gtk::IconTheme::for_display(&WidgetExt::display(self)).has_icon(APP_ID);
        imp.welcome_status.set_icon_name(Some(if has_icon {
            APP_ID
        } else {
            "battery-level-100-charged-symbolic"
        }));

        self.setup_actions();

        let w = self.downgrade();
        imp.nav.connect_popped(move |_, page| {
            if let Some(w) = w.upgrade() {
                if page.tag().as_deref() == Some("charger") {
                    w.close_charger();
                }
            }
        });

        let w = self.downgrade();
        imp.brightness_row
            .connect_notify_local(Some("value"), move |row, _| {
                if let Some(w) = w.upgrade() {
                    w.brightness_changed(row.value());
                }
            });

        let w = self.downgrade();
        imp.detect_row.connect_active_notify(move |row| {
            if let Some(w) = w.upgrade() {
                if !w.imp().updating.get() {
                    w.send(Cmd::SetDetectThisComputer(row.is_active()));
                }
            }
        });

        let (tx, rx) = crate::backend::spawn();
        let _ = imp.cmd.set(tx);
        let w = self.downgrade();
        glib::spawn_future_local(async move {
            while let Ok(ev) = rx.recv().await {
                match w.upgrade() {
                    Some(w) => w.handle(ev),
                    None => break,
                }
            }
        });
        self.send(Cmd::Restore);
        self.update_actions();
        self.update_charger_page();
    }

    fn setup_actions(&self) {
        let sign_in = gio::ActionEntry::builder("sign-in")
            .activate(|w: &Self, _, _| w.show_sign_in())
            .build();
        let sign_out = gio::ActionEntry::builder("sign-out")
            .activate(|w: &Self, _, _| w.send(Cmd::SignOut))
            .build();
        let guest = gio::ActionEntry::builder("use-guest")
            .activate(|w: &Self, _, _| w.send(Cmd::EnableGuest))
            .build();
        let refresh = gio::ActionEntry::builder("refresh")
            .activate(|w: &Self, _, _| w.refresh())
            .build();
        let reconnect = gio::ActionEntry::builder("reconnect")
            .activate(|w: &Self, _, _| w.connect_current())
            .build();
        let pair = gio::ActionEntry::builder("pair")
            .activate(|w: &Self, _, _| w.confirm_pair())
            .build();
        self.add_action_entries([sign_in, sign_out, guest, refresh, reconnect, pair]);
    }

    fn set_action_enabled(&self, name: &str, on: bool) {
        if let Some(a) = self
            .lookup_action(name)
            .and_then(|a| a.downcast::<gio::SimpleAction>().ok())
        {
            a.set_enabled(on);
        }
    }

    fn update_actions(&self) {
        let imp = self.imp();
        let signed_in = imp.account.borrow().is_some();
        let guest = imp.state.borrow().guest_enabled;
        self.set_action_enabled("sign-in", !signed_in);
        self.set_action_enabled("sign-out", signed_in);
        self.set_action_enabled("use-guest", !guest);
    }

    // -- events ------------------------------------------------------------

    fn handle(&self, ev: Event) {
        let imp = self.imp();
        match ev {
            Event::Restored { account, state } => {
                imp.account.replace(account);
                self.set_state(state);
                let signed_in = imp.account.borrow().is_some();
                if start_page(signed_in, imp.state.borrow().guest_enabled) == StartPage::Chargers {
                    self.show_chargers();
                }
            }
            Event::SignInFinished(Ok(summary)) => {
                if let Some(d) = imp.sign_in.take() {
                    d.close();
                }
                self.toast(&format!("Signed in as {}", summary.email));
                imp.account.replace(Some(summary));
                self.show_chargers();
            }
            Event::SignInFinished(Err(e)) => match imp.sign_in.borrow().as_ref() {
                Some(d) => d.show_error(&e),
                None => self.toast(&e),
            },
            Event::SignedOut => {
                imp.account.replace(None);
                imp.devices.replace(Vec::new());
                imp.devices_error.replace(None);
                let on_account_charger = imp.identity.get() == Some(IdentityKind::Account)
                    && imp.current.borrow().is_some();
                if !imp.state.borrow().guest_enabled {
                    imp.nav.replace_with_tags(&["welcome"]);
                } else if on_account_charger {
                    imp.nav.pop_to_tag("chargers");
                }
                self.toast("Signed out");
                self.rebuild_list();
            }
            Event::GuestEnabled(Ok(())) => self.show_chargers(),
            Event::GuestEnabled(Err(e)) => self.toast(&e),
            Event::Devices(r) => {
                match r {
                    Ok(d) => {
                        imp.devices.replace(d);
                        imp.devices_error.replace(None);
                    }
                    Err(e) => {
                        imp.devices_error.replace(Some(e));
                    }
                }
                self.rebuild_list();
            }
            Event::Nearby(r) => {
                match r {
                    Ok(n) => {
                        imp.nearby.replace(Some(n));
                        imp.nearby_error.replace(None);
                    }
                    Err(e) => {
                        imp.nearby_error.replace(Some(e));
                    }
                }
                self.rebuild_list();
            }
            Event::RefreshFinished => {
                imp.refresh_spinner.set_visible(false);
                imp.refresh_button.set_visible(true);
            }
            Event::State(s) => self.set_state(s),
            Event::Toast(s) => self.toast(&s),
            Event::Charger { session, event } => {
                if session == imp.session.get() {
                    self.charger_event(event);
                }
            }
        }
        self.update_actions();
    }

    fn set_state(&self, s: AppState) {
        let imp = self.imp();
        imp.updating.set(true);
        imp.detect_row.set_active(s.prefs.detect_this_computer);
        imp.updating.set(false);
        imp.state.replace(s);
        self.rebuild_list();
    }

    fn show_chargers(&self) {
        let imp = self.imp();
        let on_chargers = imp
            .nav
            .visible_page()
            .is_some_and(|p| matches!(p.tag().as_deref(), Some("chargers") | Some("charger")));
        if !on_chargers {
            imp.nav.replace_with_tags(&["chargers"]);
        }
        self.rebuild_list();
        self.refresh();
    }

    fn refresh(&self) {
        let imp = self.imp();
        if imp.refresh_spinner.is_visible() {
            return;
        }
        imp.refresh_button.set_visible(false);
        imp.refresh_spinner.set_visible(true);
        self.send(Cmd::Refresh);
    }

    // -- charger list ------------------------------------------------------

    fn rebuild_list(&self) {
        let imp = self.imp();
        for (group, row) in imp.rows.take() {
            group.remove(&row);
        }
        let signed_in = imp.account.borrow().clone();
        let guest = imp.state.borrow().guest_enabled;
        let entries = {
            let nearby = imp.nearby.borrow();
            merge_entries(
                &imp.devices.borrow(),
                &imp.state.borrow().paired,
                nearby.as_deref(),
            )
        };
        let mut rows = Vec::new();

        imp.account_group.set_visible(signed_in.is_some());
        if let Some(a) = &signed_in {
            imp.account_group.set_description(Some(&match &a.nick_name {
                Some(n) if !n.is_empty() => format!("{n} ({})", a.email),
                _ => a.email.clone(),
            }));
            let mine: Vec<_> = entries
                .iter()
                .filter(|e| e.source == Source::Account)
                .collect();
            if let Some(e) = imp.devices_error.borrow().as_ref() {
                rows.push((
                    imp.account_group.get(),
                    message_row("Could Not Load the Chargers", e),
                ));
            } else if mine.is_empty() {
                rows.push((
                    imp.account_group.get(),
                    message_row(
                        "No Chargers in This Account",
                        "Chargers added in the Anker app appear here.",
                    ),
                ));
            }
            for e in mine {
                rows.push((imp.account_group.get(), self.entry_row(e)));
            }
        }

        imp.guest_group.set_visible(guest);
        if guest {
            let others: Vec<_> = entries
                .iter()
                .filter(|e| e.source != Source::Account)
                .collect();
            if let Some(e) = imp.nearby_error.borrow().as_ref() {
                rows.push((
                    imp.guest_group.get(),
                    message_row("Could Not Look for Chargers", e),
                ));
            }
            if others.is_empty() {
                let (t, s) = if imp.nearby.borrow().is_none() {
                    ("Looking for Chargers…", "This takes a few seconds.")
                } else {
                    (
                        "No Chargers Found Nearby",
                        "Make sure the charger is plugged in and close, and that the Anker app \
                         on your phone is closed. Then refresh.",
                    )
                };
                rows.push((imp.guest_group.get(), message_row(t, s)));
            }
            for e in others {
                rows.push((imp.guest_group.get(), self.entry_row(e)));
            }
        }

        for (g, r) in &rows {
            g.add(r);
        }
        imp.rows.replace(rows);
    }

    fn entry_row(&self, e: &ChargerEntry) -> gtk::Widget {
        let row = adw::ActionRow::builder()
            .title(e.name.as_str())
            .subtitle(e.subtitle())
            .subtitle_lines(0)
            .use_markup(false)
            .activatable(e.can_open())
            .build();
        if e.can_open() {
            row.add_suffix(
                &gtk::Image::builder()
                    .icon_name("go-next-symbolic")
                    .accessible_role(gtk::AccessibleRole::Presentation)
                    .build(),
            );
            let entry = e.clone();
            let w = self.downgrade();
            row.connect_activated(move |_| {
                if let Some(w) = w.upgrade() {
                    w.open_charger(entry.clone());
                }
            });
        }
        row.upcast()
    }

    // -- charger page ------------------------------------------------------

    fn open_charger(&self, e: ChargerEntry) {
        let imp = self.imp();
        imp.charger_title.set_title(&e.name);
        imp.serial_row
            .set_subtitle(e.serial.as_deref().unwrap_or("—"));
        imp.identity.set(Some(e.identity()));
        imp.this_computer.set(None);
        imp.was_live.set(false);
        imp.current.replace(Some(e));
        if imp.nav.visible_page().and_then(|p| p.tag()).as_deref() != Some("charger") {
            imp.nav.push_by_tag("charger");
        }
        self.connect_current();
    }

    fn reset_live(&self) {
        let imp = self.imp();
        imp.status.replace(None);
        imp.brightness.borrow_mut().reset();
        if let Some(id) = imp.debounce.take() {
            id.remove();
        }
        self.show_status();
    }

    fn next_session(&self) -> u64 {
        let imp = self.imp();
        let id = imp.session.get() + 1;
        imp.session.set(id);
        id
    }

    fn connect_current(&self) {
        let imp = self.imp();
        let Some(e) = imp.current.borrow().clone() else {
            return;
        };
        let (Some(mac), Some(identity)) = (e.mac.clone(), imp.identity.get()) else {
            return;
        };
        self.reset_live();
        let session = self.next_session();
        self.set_conn(ConnInput::Connect);
        self.send(Cmd::Connect {
            session,
            mac,
            identity,
            name: e.serial.clone(),
        });
    }

    fn confirm_pair(&self) {
        let d = adw::AlertDialog::new(
            Some("Pair This Charger?"),
            Some(
                "First reset the charger's Bluetooth: hold its button for about 7 seconds. \
                 Then choose Pair.\n\nPairing binds the charger to this computer. The Anker \
                 phone app cannot connect to it afterwards until you reset it again and add \
                 it there.",
            ),
        );
        d.add_responses(&[("cancel", "_Cancel"), ("pair", "_Pair")]);
        d.set_response_appearance("pair", adw::ResponseAppearance::Destructive);
        d.set_default_response(Some("cancel"));
        d.set_close_response("cancel");
        let w = self.downgrade();
        d.connect_response(None, move |_, r| {
            if r == "pair" {
                if let Some(w) = w.upgrade() {
                    w.pair_current();
                }
            }
        });
        d.present(Some(self));
    }

    fn pair_current(&self) {
        let imp = self.imp();
        let Some(e) = imp.current.borrow().clone() else {
            return;
        };
        let Some(mac) = e.mac.clone() else { return };
        self.reset_live();
        imp.identity.set(Some(IdentityKind::Guest));
        let session = self.next_session();
        self.set_conn(ConnInput::Pair);
        self.send(Cmd::Pair {
            session,
            mac,
            name: e.serial.clone(),
        });
    }

    fn close_charger(&self) {
        let imp = self.imp();
        self.next_session();
        self.send(Cmd::Disconnect);
        imp.current.replace(None);
        imp.conn.replace(None);
        self.reset_live();
        self.update_charger_page();
    }

    fn set_conn(&self, input: ConnInput) {
        let imp = self.imp();
        let next = imp
            .conn
            .borrow()
            .clone()
            .unwrap_or(ConnState::Idle)
            .next(input);
        if next.is_live() {
            imp.was_live.set(true);
        }
        imp.conn.replace(Some(next));
        self.update_charger_page();
    }

    fn charger_event(&self, ev: ChargerEvent) {
        let imp = self.imp();
        match ev {
            ChargerEvent::Progress(s) => self.set_conn(ConnInput::Progress(s)),
            ChargerEvent::Pairing => self.set_conn(ConnInput::Pair),
            ChargerEvent::Connected { serial } => {
                if let Some(s) = serial {
                    imp.serial_row.set_subtitle(&s);
                }
                self.set_conn(ConnInput::Connected);
            }
            ChargerEvent::Status(s) => {
                imp.status.replace(Some(*s));
                self.show_status();
            }
            ChargerEvent::ThisComputer(v) => {
                imp.this_computer.set(v);
                self.show_status();
            }
            ChargerEvent::BrightnessAck(ok) => {
                if !ok {
                    self.toast("The charger did not accept the brightness");
                }
            }
            ChargerEvent::Ended(r) => {
                let closed = r == EndReason::Closed;
                self.set_conn(ConnInput::Ended(r));
                if !closed {
                    imp.state_page.grab_focus();
                }
            }
        }
    }

    fn update_charger_page(&self) {
        let imp = self.imp();
        let conn = imp.conn.borrow().clone().unwrap_or(ConnState::Idle);
        let identity = imp.identity.get().unwrap_or(IdentityKind::Account);
        let v = conn.view(identity);
        imp.charger_title.set_subtitle(&v.title);
        if conn.is_live() {
            imp.charger_stack.set_visible_child_name("live");
        } else {
            imp.charger_stack.set_visible_child_name("state");
            imp.state_page.set_icon_name(Some(v.icon));
            imp.state_page.set_title(&v.title);
            imp.state_page.set_description(Some(&v.description));
            imp.state_spinner.set_visible(v.busy);
            imp.reconnect_button.set_visible(v.can_reconnect);
            imp.reconnect_button.set_label(
                if imp.was_live.get()
                    || matches!(
                        conn,
                        ConnState::Failed(_) | ConnState::OutOfRange | ConnState::Refused
                    )
                {
                    "_Reconnect"
                } else {
                    "_Connect"
                },
            );
            imp.pair_button.set_visible(v.can_pair);
        }
        let has_brightness = imp
            .status
            .borrow()
            .as_ref()
            .is_some_and(|s| s.brightness.is_some());
        imp.brightness_row
            .set_sensitive(conn.is_live() && has_brightness);
    }

    fn show_status(&self) {
        let imp = self.imp();
        let status = imp.status.borrow().clone().unwrap_or_default();
        let v = charger_view(&status, imp.this_computer.get());
        imp.total_row.set_subtitle(&v.total);
        imp.total_row
            .get()
            .update_property(&[gtk::accessible::Property::Description(&v.total_spoken)]);
        imp.firmware_row.set_subtitle(&v.firmware);
        for (g, p) in [&*imp.port1, &*imp.port2, &*imp.port3].iter().zip(&v.ports) {
            g.set_view(p);
        }
        if let Some(b) = v.brightness {
            let show = imp.brightness.borrow_mut().reported(b, Instant::now());
            if let Some(b) = show {
                imp.updating.set(true);
                imp.brightness_row.set_value(f64::from(b));
                imp.updating.set(false);
            }
        }
        self.update_charger_page();
    }

    fn brightness_changed(&self, value: f64) {
        let imp = self.imp();
        if imp.updating.get() {
            return;
        }
        if let Some(id) = imp.debounce.take() {
            id.remove();
        }
        let v = value.round().clamp(0.0, 100.0) as u8;
        let w = self.downgrade();
        let id = glib::timeout_add_local_once(BRIGHTNESS_DEBOUNCE, move || {
            if let Some(w) = w.upgrade() {
                let imp = w.imp();
                imp.debounce.take();
                imp.brightness.borrow_mut().sent(v, Instant::now());
                w.send(Cmd::SetBrightness(v));
            }
        });
        imp.debounce.replace(Some(id));
    }

    // -- dialogs -------------------------------------------------------------

    fn show_sign_in(&self) {
        let w = self.downgrade();
        let d = SignInDialog::new(move |email, password, region| {
            if let Some(w) = w.upgrade() {
                w.send(Cmd::SignIn {
                    email,
                    password,
                    region,
                });
            }
        });
        let w = self.downgrade();
        d.connect_closed(move |_| {
            if let Some(w) = w.upgrade() {
                w.imp().sign_in.replace(None);
            }
        });
        self.imp().sign_in.replace(Some(d.clone()));
        d.present(Some(self));
    }
}

/// A non-interactive row that explains something.
fn message_row(title: &str, subtitle: &str) -> gtk::Widget {
    adw::ActionRow::builder()
        .title(title)
        .subtitle(subtitle)
        .subtitle_lines(0)
        .use_markup(false)
        .build()
        .upcast()
}
