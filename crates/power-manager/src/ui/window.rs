//! The main window: welcome page, charger list, and charger page.

use super::airplane_dialog::AirplaneDialog;
use super::history_chart::HistoryChart;
use super::load_test_chart::LoadTestChart;
use super::port_group::PortGroup;
use super::sign_in::SignInDialog;
use crate::airplane;
use crate::backend::{ChargerEvent, Cmd, Event};
use crate::config::{APP_ID, APP_NAME};
use crate::history::{self, History, Sample, SERIES};
use crate::load_test::{RunView, Stage};
use crate::model::{
    charger_view, merge_entries, port_off_needs_confirmation, refused_message, start_page,
    AccountDevice, ChargerEntry, ChoiceView, ConnInput, ConnState, EndReason, IdentityKind,
    NearbyCharger, SettingSync, Source, StartPage, Syncs, ThisComputer, SETTING_GRACE,
};
use crate::store::{AccountSummary, AppState};
use crate::switch_test::{Offer, SwitchView};
use crate::this_computer::{self, Placement};
use crate::travel::{self, Phase, TravelConfig, TravelLimits, TravelView};
use crate::update::Op;
use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::{gio, glib};
use prime_proto::a2687::{Status, PORT_NAMES};
use prime_proto::requests::Brightness;
use prime_proto::settings::{ChargingMode, Choice, Orientation, Port, ScreenOffTime, Write};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

mod transfers;

/// The combo-row settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ComboSetting {
    ChargingMode,
    ScreenOff,
    Orientation,
}

impl ComboSetting {
    /// The write for item `index`, `None` for an extra "other" item.
    fn write_for(self, index: usize) -> Option<Write> {
        match self {
            ComboSetting::ChargingMode => ChoiceView::wire_of::<ChargingMode>(index)
                .and_then(ChargingMode::from_wire)
                .map(Write::ChargingMode),
            ComboSetting::ScreenOff => ChoiceView::wire_of::<ScreenOffTime>(index)
                .and_then(ScreenOffTime::from_wire)
                .map(Write::ScreenOff),
            ComboSetting::Orientation => ChoiceView::wire_of::<Orientation>(index)
                .and_then(Orientation::from_wire)
                .map(Write::Orientation),
        }
    }

    fn sync(self, s: &mut Syncs) -> &mut SettingSync<u8> {
        match self {
            ComboSetting::ChargingMode => &mut s.charging_mode,
            ComboSetting::ScreenOff => &mut s.screen_off,
            ComboSetting::Orientation => &mut s.orientation,
        }
    }
}

/// Replace a combo row's items when they differ, keeping the selection.
fn set_items(row: &adw::ComboRow, items: &[String]) {
    let same = row
        .model()
        .and_downcast::<gtk::StringList>()
        .is_some_and(|m| {
            m.n_items() as usize == items.len()
                && items
                    .iter()
                    .enumerate()
                    .all(|(i, s)| m.string(i as u32).as_deref() == Some(s.as_str()))
        });
    if !same {
        let keep = row.selected();
        let strs: Vec<&str> = items.iter().map(String::as_str).collect();
        row.set_model(Some(&gtk::StringList::new(&strs)));
        if (keep as usize) < items.len() {
            row.set_selected(keep);
        }
    }
}

/// Where running in the background stands this run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Background {
    /// Not asked (the preference is off, or the check at start is pending).
    #[default]
    Unknown,
    /// Waiting for the portal's answer to the user switching it on.
    Asking,
    Allowed,
    /// Refused or unavailable, and why.
    Refused(String),
}

impl Background {
    /// The "Run in Background" row's subtitle.
    fn subtitle(&self) -> String {
        match self {
            Background::Unknown | Background::Allowed => {
                "Keeps watching for airplane Wi-Fi after the window is closed, and starts at \
                 login. Quit from the main menu or with Ctrl+Q."
                    .into()
            }
            Background::Asking => "Asking for permission to run in the background…".into(),
            Background::Refused(why) => why.clone(),
        }
    }
}

/// Notification ids: travel mode turned on, off, or offered; and a problem.
const NOTIFY_TRAVEL: &str = "travel";
const NOTIFY_PROBLEM: &str = "travel-problem";

/// How long the brightness control must rest before the value is sent.
const BRIGHTNESS_DEBOUNCE: Duration = Duration::from_millis(400);

/// How long a travel-mode amount must rest before it is sent.
const TRAVEL_DEBOUNCE: Duration = Duration::from_millis(800);

/// How long the load test's chart stays open after the result.
const TEST_DETAILS_FOR: Duration = Duration::from_secs(30);

/// Seconds since 1970, for "checked … ago".
fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// How often the history summary (visible and spoken) is refreshed: rarely
/// enough not to flood a screen reader.
const SUMMARY_INTERVAL: Duration = Duration::from_secs(10);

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
        pub refresh_stack: TemplateChild<gtk::Stack>,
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
        pub test_banner: TemplateChild<adw::Banner>,
        #[template_child]
        pub test_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub test_again_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub test_dismiss_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub test_status_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub test_spinner: TemplateChild<adw::Spinner>,
        #[template_child]
        pub test_result_icon: TemplateChild<gtk::Image>,
        #[template_child]
        pub test_details: TemplateChild<adw::ExpanderRow>,
        #[template_child]
        pub test_chart: TemplateChild<LoadTestChart>,
        #[template_child]
        pub test_chart_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub switch_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub switch_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub test_off_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub this_computer_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub total_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub firmware_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub serial_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub brightness_row: TemplateChild<adw::SpinRow>,
        #[template_child]
        pub charging_mode_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub screen_off_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub orientation_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub auto_rotate_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub travel_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub travel_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub travel_laptop_row: TemplateChild<adw::SpinRow>,
        #[template_child]
        pub travel_budget_row: TemplateChild<adw::SpinRow>,
        #[template_child]
        pub travel_limits_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub travel_saved_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub airplane_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub airplane_networks_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub airplane_networks_pref_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub run_bg_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub port1: TemplateChild<PortGroup>,
        #[template_child]
        pub port2: TemplateChild<PortGroup>,
        #[template_child]
        pub port3: TemplateChild<PortGroup>,
        #[template_child]
        pub history_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub history_chart: TemplateChild<HistoryChart>,
        #[template_child]
        pub history_pref_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub charger_page: TemplateChild<adw::NavigationPage>,
        #[template_child]
        pub firmware_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub firmware_check_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub firmware_offer_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub firmware_action_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub firmware_notes_row: TemplateChild<adw::ExpanderRow>,
        #[template_child]
        pub firmware_notes_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub firmware_progress_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub firmware_progress_title: TemplateChild<gtk::Label>,
        #[template_child]
        pub firmware_progress_detail: TemplateChild<gtk::Label>,
        #[template_child]
        pub firmware_cancel_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub firmware_bar: TemplateChild<gtk::ProgressBar>,
        #[template_child]
        pub picture_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub picture_source_file: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub picture_source_card: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub contact_heading_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub contact_name_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub contact_name_shown: TemplateChild<gtk::CheckButton>,
        #[template_child]
        pub contact_email_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub contact_email_shown: TemplateChild<gtk::CheckButton>,
        #[template_child]
        pub contact_phone_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub contact_phone_shown: TemplateChild<gtk::CheckButton>,
        #[template_child]
        pub picture_test_note: TemplateChild<gtk::Label>,
        #[template_child]
        pub picture_file_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub picture_choose_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub picture_fit_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub picture_preview_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub picture_preview: TemplateChild<gtk::Picture>,
        #[template_child]
        pub picture_preview_caption: TemplateChild<gtk::Label>,
        #[template_child]
        pub picture_upload_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub picture_upload_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub picture_progress_row: TemplateChild<gtk::ListBoxRow>,
        #[template_child]
        pub picture_progress_title: TemplateChild<gtk::Label>,
        #[template_child]
        pub picture_progress_detail: TemplateChild<gtk::Label>,
        #[template_child]
        pub picture_cancel_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub picture_bar: TemplateChild<gtk::ProgressBar>,

        /// The open charger's serial number, once known.
        pub serial: RefCell<Option<String>>,
        /// Checking for, downloading, and installing firmware.
        pub fw: RefCell<transfers::FirmwareUi>,
        /// The screen picture chosen, its conversion, and the last upload.
        pub pic: RefCell<transfers::PictureUi>,
        /// The contact card as saved: a field the user never changed stays
        /// `None`, so it is suggested afresh next time.
        pub card: RefCell<crate::contact_card::ContactCard>,
        /// The saved card has been put in the rows (once; after that the
        /// rows are the truth).
        pub card_loaded: Cell<bool>,
        /// Filling the rows from code, not from the user.
        pub card_filling: Cell<bool>,
        /// Saving and redrawing the card once typing rests.
        pub card_debounce: RefCell<Option<glib::SourceId>>,
        /// The firmware update or picture upload under way, if any.
        pub op: Cell<Option<Op>>,
        /// Its stage and the quarter last announced.
        pub op_title: RefCell<String>,
        pub op_quarter: Cell<u8>,
        /// Keeps the session from suspending or logging out meanwhile.
        pub inhibit: Cell<Option<u32>>,

        pub cmd: OnceCell<mpsc::UnboundedSender<Cmd>>,
        pub account: RefCell<Option<AccountSummary>>,
        pub state: RefCell<AppState>,
        pub devices: RefCell<Vec<AccountDevice>>,
        pub devices_error: RefCell<Option<String>>,
        pub nearby: RefCell<Option<Vec<NearbyCharger>>>,
        pub nearby_error: RefCell<Option<String>>,
        pub rows: RefCell<Vec<(adw::PreferencesGroup, gtk::Widget)>>,
        pub sign_in: RefCell<Option<SignInDialog>>,
        pub airplane_dialog: RefCell<Option<AirplaneDialog>>,

        /// What the Background portal said this run.
        pub background: RefCell<Background>,
        /// Holds the application while the window is hidden.
        pub hold: RefCell<Option<gio::ApplicationHoldGuard>>,
        /// Started with `--background`, without showing the window.
        pub started_hidden: Cell<bool>,
        /// A refresh asked for while hidden, done once the window shows.
        pub refresh_on_show: Cell<bool>,

        pub current: RefCell<Option<ChargerEntry>>,
        pub identity: Cell<Option<IdentityKind>>,
        pub session: Cell<u64>,
        pub conn: RefCell<Option<ConnState>>,
        pub was_live: Cell<bool>,
        pub status: RefCell<Option<Status>>,
        pub this_computer: Cell<Option<ThisComputer>>,
        /// What is known about this computer's port on the open charger.
        pub placement: Cell<Placement>,
        /// The load test as last reported.
        pub test_view: RefCell<Option<RunView>>,
        /// A score row per port under the load test chart, with its
        /// "match" mark.
        pub test_rows: RefCell<Vec<(adw::ActionRow, gtk::Image)>>,
        /// Folds the load test's details away a while after the result.
        pub test_collapse: RefCell<Option<glib::SourceId>>,
        /// The switch test as last reported.
        pub switch_view: Cell<Option<SwitchView>>,
        /// The status row shows the switch test (else the load test).
        pub showing_switch: Cell<bool>,
        /// What the switch test offers while no port is labeled.
        pub switch_offer: Cell<Offer>,
        /// A port the switch test left switched off, until the charger
        /// reports it on again.
        pub stuck_port: Cell<Option<usize>>,
        /// Write-then-confirm state of every setting control.
        pub syncs: RefCell<Syncs>,
        pub debounce: RefCell<Option<glib::SourceId>>,
        /// Set while the code (not the user) changes a control.
        pub updating: Cell<bool>,
        /// Travel mode on the open charger, as its session last reported.
        pub travel_view: RefCell<Option<TravelView>>,
        pub travel_debounce: RefCell<Option<glib::SourceId>>,
        /// The Wi-Fi network this computer is on, if any.
        pub wifi: RefCell<Option<String>>,

        /// Power history per charger (by Bluetooth address), this run only.
        pub histories: RefCell<HashMap<String, Rc<RefCell<History>>>>,
        /// The open charger's history.
        pub history: RefCell<Option<Rc<RefCell<History>>>>,
        /// The summary rows under the chart: the ports, then the total.
        pub summary_rows: RefCell<Vec<adw::ActionRow>>,
        /// When the summary was last refreshed.
        pub summary_at: Cell<Option<Instant>>,
        /// The last summary had no readings.
        pub summary_empty: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Window {
        const NAME: &'static str = "PmWindow";
        type Type = super::Window;
        type ParentType = adw::ApplicationWindow;

        fn class_init(klass: &mut Self::Class) {
            PortGroup::ensure_type();
            HistoryChart::ensure_type();
            LoadTestChart::ensure_type();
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
    impl WindowImpl for Window {
        fn close_request(&self) -> glib::Propagation {
            let obj = self.obj();
            // Closing would stop a firmware update or upload part way.
            if obj.refuse_close_during_op() {
                return glib::Propagation::Stop;
            }
            if obj.runs_in_background() {
                obj.hide_to_background();
                return glib::Propagation::Stop;
            }
            self.parent_close_request()
        }
    }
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

        for (row, setting) in [
            (&*imp.charging_mode_row, ComboSetting::ChargingMode),
            (&*imp.screen_off_row, ComboSetting::ScreenOff),
            (&*imp.orientation_row, ComboSetting::Orientation),
        ] {
            let w = self.downgrade();
            row.connect_selected_notify(move |row| {
                if let Some(w) = w.upgrade() {
                    w.combo_changed(setting, row.selected() as usize);
                }
            });
        }

        let w = self.downgrade();
        imp.auto_rotate_row.connect_active_notify(move |row| {
            if let Some(w) = w.upgrade() {
                if !w.imp().updating.get() {
                    let on = row.is_active();
                    w.imp()
                        .syncs
                        .borrow_mut()
                        .auto_rotate
                        .sent(on, Instant::now());
                    w.send(Cmd::Write(Write::AutoRotate(on)));
                }
            }
        });

        for (i, g) in [&*imp.port1, &*imp.port2, &*imp.port3]
            .into_iter()
            .enumerate()
        {
            let w = self.downgrade();
            g.output_row().connect_active_notify(move |row| {
                if let Some(w) = w.upgrade() {
                    w.port_switch_changed(i, row);
                }
            });
        }

        self.setup_travel();

        let w = self.downgrade();
        imp.detect_row.connect_active_notify(move |row| {
            if let Some(w) = w.upgrade() {
                if !w.imp().updating.get() {
                    w.send(Cmd::SetDetectThisComputer(row.is_active()));
                }
            }
        });

        self.setup_history();
        self.setup_load_test();
        self.setup_background();
        self.setup_firmware();
        self.setup_picture();

        let (tx, rx) = match crate::demo::scenario() {
            Some(s) => crate::demo::spawn(s),
            None => crate::backend::spawn(),
        };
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
        if let Some(plan) = super::screenshot::plan() {
            super::screenshot::run(self, plan);
        }
    }

    /// For screenshots: open the first charger in the list. False while
    /// there is none to open yet.
    pub(super) fn open_demo_charger(&self) -> bool {
        let imp = self.imp();
        if imp.current.borrow().is_some() {
            return true;
        }
        let entry = {
            let nearby = imp.nearby.borrow();
            merge_entries(
                &imp.devices.borrow(),
                &imp.state.borrow().paired,
                nearby.as_deref(),
            )
            .into_iter()
            .find(ChargerEntry::can_open)
        };
        match entry {
            Some(e) => {
                self.open_charger(e);
                true
            }
            None => false,
        }
    }

    /// For screenshots: bring the history summary, refreshed only every few
    /// seconds, up to the latest reading so it matches the ports.
    pub(super) fn prepare_screenshot(&self) {
        self.update_history_summary(true);
    }

    /// For screenshots: draw the window as laid out now (its last drawn
    /// frame may be older, or at another size).
    pub(super) fn draw_now(&self, snapshot: &gtk::Snapshot) {
        self.imp().parent_snapshot(snapshot);
    }

    /// For screenshots: the part of the charger page named `name`.
    pub(super) fn screenshot_anchor(&self, name: &str) -> Option<gtk::Widget> {
        let imp = self.imp();
        Some(match name {
            "ports" => imp.port1.get().upcast(),
            "travel" => imp.travel_group.get().upcast(),
            "history" => imp.history_group.get().upcast(),
            "firmware" => imp.firmware_group.get().upcast(),
            "picture" => imp.picture_group.get().upcast(),
            _ => return None,
        })
    }

    fn setup_history(&self) {
        let imp = self.imp();
        let rows: Vec<adw::ActionRow> = history::labels(None)
            .iter()
            .map(|title| {
                let row = adw::ActionRow::builder()
                    .title(title.as_str())
                    .subtitle("No reading")
                    .subtitle_lines(0)
                    .use_markup(false)
                    .build();
                imp.history_group.add(&row);
                row
            })
            .collect();
        imp.summary_rows.replace(rows);

        let w = self.downgrade();
        imp.history_pref_row.connect_active_notify(move |row| {
            if let Some(w) = w.upgrade() {
                w.apply_show_history(row.is_active());
                if !w.imp().updating.get() {
                    w.send(Cmd::SetShowHistory(row.is_active()));
                }
            }
        });

        // Catch up on drawing once the window is shown again.
        self.connect_suspended_notify(|w| {
            if !w.is_suspended() {
                w.imp().history_chart.resume();
            }
        });
        self.connect_visible_notify(|w| {
            if w.is_visible() {
                w.imp().history_chart.resume();
            }
        });
    }

    fn setup_background(&self) {
        let imp = self.imp();
        imp.run_bg_row
            .set_subtitle(&imp.background.borrow().subtitle());
        let w = self.downgrade();
        imp.run_bg_row.connect_active_notify(move |row| {
            let Some(w) = w.upgrade() else { return };
            if w.imp().updating.get() {
                return;
            }
            let on = row.is_active();
            w.set_background(if on {
                Background::Asking
            } else {
                Background::Unknown
            });
            w.send(Cmd::SetRunInBackground(on));
        });
        self.connect_visible_notify(|w| w.visibility_changed());
    }

    fn set_background(&self, b: Background) {
        let imp = self.imp();
        imp.run_bg_row.set_subtitle(&b.subtitle());
        imp.background.replace(b);
    }

    /// Whether closing the window leaves the app running.
    fn runs_in_background(&self) -> bool {
        crate::demo::scenario().is_none()
            && self.imp().state.borrow().prefs.run_in_background
            && *self.imp().background.borrow() == Background::Allowed
    }

    /// Close the window but keep the app, the Wi-Fi watcher, and the backend
    /// running.
    fn hide_to_background(&self) {
        let imp = self.imp();
        if let Some(app) = self.application() {
            imp.hold.replace(Some(app.hold()));
        }
        self.set_visible(false);
    }

    /// Started with `--background`: stay hidden. The app quits again if the
    /// preference turns out to be off.
    pub fn start_hidden(&self) {
        let imp = self.imp();
        imp.started_hidden.set(true);
        if let Some(app) = self.application() {
            imp.hold.replace(Some(app.hold()));
        }
        self.send(Cmd::SetHidden(true));
    }

    fn visibility_changed(&self) {
        let imp = self.imp();
        let visible = self.is_visible();
        self.send(Cmd::SetHidden(!visible));
        if !visible {
            return;
        }
        imp.hold.take();
        if let Some(app) = self.application() {
            app.withdraw_notification(NOTIFY_TRAVEL);
            app.withdraw_notification(NOTIFY_PROBLEM);
        }
        if imp.refresh_on_show.take() {
            self.refresh();
        }
        // The charger page's session ended while hidden: connect again.
        let ended = matches!(
            *imp.conn.borrow(),
            Some(ConnState::Idle | ConnState::Disconnected(_))
        );
        if ended && imp.current.borrow().is_some() {
            self.connect_current();
        }
    }

    fn quit_if_hidden(&self) {
        if !self.is_visible() {
            if let Some(app) = self.application() {
                app.quit();
            }
        }
    }

    /// From a notification's "Turn On" button.
    pub fn turn_travel_on(&self) {
        self.set_travel_enabled(true);
    }

    /// Tell the user about something travel mode did while the window is
    /// hidden; its default action opens the window.
    fn notify(&self, id: &str, title: &str, body: &str, button: Option<(&str, &str)>) {
        let Some(app) = self.application() else {
            return;
        };
        let n = gio::Notification::new(title);
        n.set_body(Some(body));
        n.set_default_action("app.show-window");
        if let Some((label, action)) = button {
            n.add_button(label, action);
        }
        app.send_notification(Some(id), &n);
    }

    fn setup_travel(&self) {
        let imp = self.imp();
        let w = self.downgrade();
        imp.travel_row.connect_active_notify(move |_| {
            if let Some(w) = w.upgrade() {
                if !w.imp().updating.get() {
                    w.send_travel();
                }
                w.update_travel();
                w.update_charger_page();
            }
        });
        let w = self.downgrade();
        imp.travel_budget_row
            .connect_notify_local(Some("value"), move |row, _| {
                if let Some(w) = w.upgrade() {
                    // The laptop amount can be at most the budget.
                    let max = TravelLimits::max_laptop_w(row.value().round() as u8);
                    w.imp()
                        .travel_laptop_row
                        .adjustment()
                        .set_upper(f64::from(max));
                    w.travel_amount_changed();
                }
            });
        let w = self.downgrade();
        imp.travel_laptop_row
            .connect_notify_local(Some("value"), move |_, _| {
                if let Some(w) = w.upgrade() {
                    w.travel_amount_changed();
                }
            });
        let w = self.downgrade();
        imp.airplane_row.connect_active_notify(move |row| {
            if let Some(w) = w.upgrade() {
                let imp = w.imp();
                let ssid = imp.wifi.borrow().clone();
                if let (false, Some(ssid)) = (imp.updating.get(), ssid) {
                    w.send(Cmd::MarkAirplane {
                        ssid,
                        on: row.is_active(),
                    });
                }
            }
        });
    }

    /// The Wi-Fi network changed (or its airplane marking did).
    fn show_wifi(&self, connected: Option<String>, kind: Option<airplane::Kind>) {
        let imp = self.imp();
        imp.airplane_row.set_visible(connected.is_some());
        if let Some(ssid) = &connected {
            let r = airplane::mark_row(ssid, kind);
            imp.updating.set(true);
            imp.airplane_row.set_active(r.active);
            imp.updating.set(false);
            imp.airplane_row.set_sensitive(r.sensitive);
            imp.airplane_row.set_subtitle(&r.subtitle);
        }
        imp.wifi.replace(connected);
    }

    /// A toast with one button; network names are shown as typed, not markup.
    fn toast_with(&self, title: &str, button: &str, on_click: impl Fn(&Self) + 'static) {
        let t = adw::Toast::builder()
            .title(glib::markup_escape_text(title))
            .button_label(button)
            .timeout(15)
            .priority(adw::ToastPriority::High)
            .build();
        let w = self.downgrade();
        t.connect_button_clicked(move |_| {
            if let Some(w) = w.upgrade() {
                on_click(&w);
            }
        });
        self.imp().toasts.add_toast(t);
    }

    fn set_travel_enabled(&self, on: bool) {
        // The switch's handler sends the change.
        self.imp().travel_row.set_active(on);
    }

    /// Travel mode as the controls show it.
    fn travel_config(&self) -> TravelConfig {
        let imp = self.imp();
        TravelConfig {
            enabled: imp.travel_row.is_active(),
            limits: TravelLimits {
                laptop_w: imp.travel_laptop_row.value().round() as u8,
                budget_w: imp.travel_budget_row.value().round() as u8,
            }
            .normalized(),
        }
    }

    fn send_travel(&self) {
        if let Some(id) = self.imp().travel_debounce.take() {
            id.remove();
        }
        let c = self.travel_config();
        self.send(Cmd::SetTravel {
            enabled: c.enabled,
            limits: c.limits,
        });
    }

    /// A spin row changed: show the new limits now, send them once the
    /// control rests (each new limit makes the ports renegotiate).
    fn travel_amount_changed(&self) {
        let imp = self.imp();
        self.update_travel();
        if imp.updating.get() {
            return;
        }
        if let Some(id) = imp.travel_debounce.take() {
            id.remove();
        }
        let w = self.downgrade();
        let id = glib::timeout_add_local_once(TRAVEL_DEBOUNCE, move || {
            if let Some(w) = w.upgrade() {
                w.imp().travel_debounce.take();
                w.send_travel();
            }
        });
        imp.travel_debounce.replace(Some(id));
    }

    /// Refresh the travel-mode rows.
    fn update_travel(&self) {
        let imp = self.imp();
        let st = imp.status.borrow().clone().unwrap_or_default();
        let auto_ssid = imp.state.borrow().travel.auto_ssid.clone();
        let r = travel::rows(
            self.travel_config(),
            imp.travel_view.borrow().as_ref(),
            &st,
            imp.this_computer.get().map(|t| t.port),
            auto_ssid.as_deref(),
        );
        imp.travel_row.set_subtitle(&r.state);
        imp.travel_limits_row.set_title(r.limits_title);
        imp.travel_limits_row.set_subtitle(&r.limits);
        imp.travel_limits_row
            .update_property(&[gtk::accessible::Property::Description(&r.limits_spoken)]);
        imp.travel_saved_row.set_visible(r.saved.is_some());
        if let Some(s) = &r.saved {
            imp.travel_saved_row.set_subtitle(s);
        }
    }

    fn travel_event(&self, v: TravelView) {
        let imp = self.imp();
        let before = imp.travel_view.replace(Some(v.clone())).map(|o| o.phase);
        if before.as_ref() != Some(&v.phase) {
            match &v.phase {
                Phase::Applied => {
                    let spoken = v
                        .limits
                        .map(|l| travel::limits_spoken(&l, imp.this_computer.get().map(|t| t.port)))
                        .unwrap_or_default();
                    super::announce(
                        self,
                        &format!("Travel mode limits applied. {spoken}"),
                        gtk::AccessibleAnnouncementPriority::Medium,
                    );
                }
                Phase::Failed(why) => self.toast(why),
                _ => {}
            }
        }
        self.update_travel();
        self.update_charger_page();
    }

    fn setup_load_test(&self) {
        let imp = self.imp();
        let rows = PORT_NAMES
            .iter()
            .map(|name| {
                let row = adw::ActionRow::builder()
                    .title(*name)
                    .subtitle("No reading")
                    .subtitle_lines(0)
                    .use_markup(false)
                    .build();
                let mark = gtk::Image::builder()
                    .icon_name("object-select-symbolic")
                    .visible(false)
                    .accessible_role(gtk::AccessibleRole::Presentation)
                    .build();
                mark.add_css_class("success");
                row.add_suffix(&mark);
                imp.test_details.add_row(&row);
                (row, mark)
            })
            .collect();
        imp.test_rows.replace(rows);

        let w = self.downgrade();
        imp.test_banner.connect_button_clicked(move |_| {
            if let Some(w) = w.upgrade() {
                w.send(Cmd::CancelDetection);
            }
        });
        let w = self.downgrade();
        imp.test_dismiss_button.connect_clicked(move |_| {
            if let Some(w) = w.upgrade() {
                w.hide_load_test();
            }
        });
        let w = self.downgrade();
        imp.switch_button.connect_clicked(move |_| {
            if let Some(w) = w.upgrade() {
                match w.imp().stuck_port.get() {
                    Some(p) => w.write_port(p, true),
                    None => w.send(Cmd::FindThisComputer),
                }
            }
        });
        let w = self.downgrade();
        imp.test_off_row.connect_activated(move |_| {
            if let Some(w) = w.upgrade() {
                w.stop_automatic_detection();
            }
        });
    }

    /// "Don't Do This Automatically": switch the preference off (which also
    /// stops a test that is running), and say where the switch is.
    fn stop_automatic_detection(&self) {
        let imp = self.imp();
        // The switch's handler sends the change.
        imp.detect_row.set_active(false);
        self.toast_with(
            "Automatic detection is off. The switch is under Preferences in the charger list.",
            "_Preferences",
            |w| {
                let imp = w.imp();
                imp.nav.pop_to_tag("chargers");
                imp.detect_row.grab_focus();
            },
        );
    }

    fn hide_load_test(&self) {
        let imp = self.imp();
        if let Some(id) = imp.test_collapse.take() {
            id.remove();
        }
        imp.test_view.replace(None);
        imp.switch_view.set(None);
        imp.showing_switch.set(false);
        imp.test_banner.set_revealed(false);
        imp.test_group.set_visible(false);
        imp.test_chart.set_view(None);
        // A port left off keeps its row (and so the group).
        self.update_switch_row();
    }

    /// The group's status row, banner, and per-port rows from the test
    /// shown (the switch test or the load test).
    fn update_test_rows(&self) {
        let imp = self.imp();
        let load = imp.test_view.borrow().clone();
        let switch = imp.switch_view.get().filter(|_| imp.showing_switch.get());
        let (active, found, banner, headline, detail) = match (&switch, &load) {
            (Some(s), _) => (
                s.active(),
                s.matched().is_some(),
                s.banner(),
                s.headline(),
                s.detail(),
            ),
            (None, Some(l)) => (
                l.active(),
                l.matched().is_some(),
                l.banner(),
                l.headline(),
                l.detail(),
            ),
            (None, None) => return,
        };
        imp.test_banner.set_title(&banner);
        imp.test_banner.set_revealed(active);
        imp.test_spinner.set_visible(active);
        self.set_result_icon(!active, found);
        imp.test_again_button
            .set_visible(!active && imp.stuck_port.get().is_none());
        imp.test_dismiss_button.set_visible(!active);
        imp.test_off_row
            .set_visible(imp.state.borrow().prefs.detect_this_computer);
        imp.test_status_row.set_title(&headline);
        imp.test_status_row.set_subtitle(&detail);
        imp.test_chart_row.set_visible(load.is_some());
        for (p, (row, mark)) in imp.test_rows.borrow().iter().enumerate() {
            let (sub, matched) = match (&switch, &load) {
                (Some(s), _) => (s.port_text(p), s.matched() == Some(p)),
                (None, Some(l)) => {
                    let text = crate::load_test::score_text(p, &l.scores[p]);
                    // "C1: 96% match, …" → the row is titled C1 already.
                    let rest = text.split_once(": ").map_or(text.as_str(), |(_, r)| r);
                    (
                        rest[..1].to_uppercase() + &rest[1..],
                        l.matched() == Some(p),
                    )
                }
                (None, None) => continue,
            };
            row.set_subtitle(&if matched {
                format!("This computer · {sub}")
            } else {
                sub
            });
            mark.set_visible(matched);
        }
        self.update_switch_row();
    }

    /// The status row's icon once a test ended: a check mark for a port
    /// found, else an information sign.
    fn set_result_icon(&self, shown: bool, found: bool) {
        let icon = &*self.imp().test_result_icon;
        icon.set_visible(shown);
        icon.set_icon_name(Some(if found {
            "object-select-symbolic"
        } else {
            "dialog-information-symbolic"
        }));
        if found {
            icon.add_css_class("success");
        } else {
            icon.remove_css_class("success");
        }
    }

    /// The switch test started, moved on, or ended.
    fn switch_test_event(&self, v: SwitchView) {
        let imp = self.imp();
        let before = imp.switch_view.replace(Some(v));
        let started = before.is_none_or(|b| !b.active()) && v.active();
        let ended = before.is_some_and(|b| b.active()) && !v.active();
        if started {
            if let Some(id) = imp.test_collapse.take() {
                id.remove();
            }
            imp.showing_switch.set(true);
            imp.test_group.set_visible(true);
            imp.test_details.set_expanded(false);
            super::announce(
                self,
                &v.announcement(),
                gtk::AccessibleAnnouncementPriority::Medium,
            );
        }
        if let Some(p) = v.stuck() {
            imp.stuck_port.set(Some(p));
        }
        self.update_test_rows();
        self.update_switch_row();
        if ended {
            super::announce(
                self,
                &v.announcement(),
                gtk::AccessibleAnnouncementPriority::High,
            );
            if v.stuck().is_some() {
                imp.switch_button.grab_focus();
            } else if v.stage == crate::switch_test::Stage::Canceled {
                imp.test_status_row.grab_focus();
            }
        }
        // Port switches wait while the switch test owns them.
        self.update_charger_page();
    }

    /// The switch-test row: a port left off and its "Turn Back On", the
    /// offer to find this computer's port, or why the switch test can't
    /// run.
    fn update_switch_row(&self) {
        let imp = self.imp();
        let row = &*imp.switch_row;
        let button = &*imp.switch_button;
        let switching = imp.switch_view.get().is_some_and(|v| v.active());
        // The status row only once a test has something to say.
        imp.test_status_row
            .set_visible(imp.test_view.borrow().is_some() || imp.switch_view.get().is_some());
        if let Some(p) = imp.stuck_port.get() {
            let name = PORT_NAMES[p];
            row.set_title(&format!("{name} Is Still Off"));
            row.set_subtitle(&format!(
                "The switch test couldn't switch it back on. Devices on {name} get no power \
                 until it is on."
            ));
            button.set_label(&format!("_Turn {name} Back On"));
            button.update_property(&[gtk::accessible::Property::Label(&format!(
                "Turn {name} Back On"
            ))]);
            button.set_visible(true);
            button.set_sensitive(imp.conn.borrow().as_ref().is_some_and(|c| c.is_live()));
            row.set_visible(true);
            imp.test_group.set_visible(true);
            return;
        }
        match imp.switch_offer.get() {
            Offer::Find(order) if !switching => {
                row.set_title("Find This Computer's Port");
                row.set_subtitle(&if order.len() == 1 {
                    format!(
                        "Switches {} off for about a second to see whether this laptop goes \
                         onto battery.",
                        order.names()
                    )
                } else {
                    format!(
                        "Switches {} off in turn, each for about a second, until this laptop \
                         goes onto battery. Their devices pause charging briefly.",
                        order.names()
                    )
                });
                button.set_label("_Find");
                button.update_property(&[gtk::accessible::Property::Label(
                    "Find This Computer's Port",
                )]);
                button.set_visible(true);
                button.set_sensitive(true);
                row.set_visible(true);
            }
            Offer::Unavailable(r) if !switching => {
                row.set_title("Switch Test Unavailable");
                row.set_subtitle(&r.text());
                button.set_visible(false);
                row.set_visible(true);
            }
            _ => row.set_visible(false),
        }
    }

    /// What the switch test offers changed.
    fn switch_offer_event(&self, o: Offer) {
        let imp = self.imp();
        imp.switch_offer.set(o);
        // The offer to find the port shows the group; a reason only joins a
        // test's result.
        if matches!(o, Offer::Find(_)) {
            imp.test_group.set_visible(true);
            if imp.test_view.borrow().is_none() && imp.switch_view.get().is_none() {
                imp.test_dismiss_button.set_visible(true);
                imp.test_chart_row.set_visible(false);
            }
        }
        self.update_switch_row();
    }

    /// The load test started, moved on, or ended.
    fn load_test_event(&self, v: RunView) {
        let imp = self.imp();
        let before = imp.test_view.replace(Some(v.clone()));
        let started = before
            .as_ref()
            .is_none_or(|b| !b.active() || b.attempt != v.attempt)
            && v.active();
        // A first try that ends with two ports is run again at once.
        let ended = before.as_ref().is_some_and(|b| b.active()) && !v.active() && !v.retries();

        if started {
            if let Some(id) = imp.test_collapse.take() {
                id.remove();
            }
            imp.showing_switch.set(false);
            imp.test_group.set_visible(true);
            imp.test_details.set_expanded(true);
            if v.attempt == 1 {
                super::announce(
                    self,
                    &v.announcement(),
                    gtk::AccessibleAnnouncementPriority::Medium,
                );
            }
        }
        imp.test_chart.set_view(Some(v.clone()));
        imp.test_chart
            .update_property(&[gtk::accessible::Property::Description(&v.description())]);
        if !imp.showing_switch.get() {
            self.update_test_rows();
        }

        if ended {
            super::announce(
                self,
                &v.announcement(),
                gtk::AccessibleAnnouncementPriority::Medium,
            );
            // Keep the chart a while, then fold the details away; the result
            // stays until dismissed.
            let w = self.downgrade();
            let id = glib::timeout_add_local_once(TEST_DETAILS_FOR, move || {
                if let Some(w) = w.upgrade() {
                    w.imp().test_collapse.take();
                    w.imp().test_details.set_expanded(false);
                }
            });
            imp.test_collapse.replace(Some(id));
        }
        if v.stage == Stage::Canceled && ended {
            imp.test_status_row.grab_focus();
        }
    }

    fn apply_show_history(&self, on: bool) {
        let imp = self.imp();
        imp.history_group.set_visible(on);
        if on {
            self.update_history_summary(true);
            imp.history_chart.resume();
        }
    }

    /// Show the open charger's history in the chart and the summary.
    fn select_history(&self, key: Option<&str>) {
        let imp = self.imp();
        let h = key.map(|k| {
            imp.histories
                .borrow_mut()
                .entry(k.to_string())
                .or_insert_with(|| Rc::new(RefCell::new(History::new())))
                .clone()
        });
        imp.history.replace(h.clone());
        imp.history_chart.set_history(h);
        imp.history_chart
            .set_labels(history::labels(imp.this_computer.get()));
        self.update_history_summary(true);
    }

    fn record_history(&self, s: &Status) {
        let imp = self.imp();
        let Some(h) = imp.history.borrow().clone() else {
            return;
        };
        h.borrow_mut().push(Sample::from_status(Instant::now(), s));
        imp.history_chart.data_changed();
        // The first reading replaces "No readings yet" at once.
        self.update_history_summary(imp.summary_empty.get());
    }

    /// Refresh the visible summary and the chart's accessible description,
    /// at most every [`SUMMARY_INTERVAL`] unless `force`.
    fn update_history_summary(&self, force: bool) {
        let imp = self.imp();
        let now = Instant::now();
        if !force
            && imp
                .summary_at
                .get()
                .is_some_and(|t| now.duration_since(t) < SUMMARY_INTERVAL)
        {
            return;
        }
        imp.summary_at.set(Some(now));
        let labels: [String; SERIES] = history::labels(imp.this_computer.get());
        let summary = imp
            .history
            .borrow()
            .as_ref()
            .map(|h| h.borrow().summary(now))
            .unwrap_or_else(|| History::new().summary(now));
        imp.summary_empty.set(summary.empty);
        imp.history_chart
            .update_property(&[gtk::accessible::Property::Description(
                &summary.text(&labels),
            )]);
        for (row, r) in imp.summary_rows.borrow().iter().zip(summary.rows(&labels)) {
            row.set_title(&r.title);
            row.set_subtitle(&r.subtitle);
            row.update_property(&[gtk::accessible::Property::Description(&r.spoken)]);
        }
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
        let airplane = gio::ActionEntry::builder("airplane-networks")
            .activate(|w: &Self, _, _| w.show_airplane_networks())
            .build();
        let check = gio::ActionEntry::builder("check-this-computer")
            .activate(|w: &Self, _, _| w.send(Cmd::CheckThisComputer))
            .build();
        self.add_action_entries([
            sign_in, sign_out, guest, refresh, reconnect, pair, airplane, check,
        ]);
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
                let background = state.prefs.run_in_background;
                self.set_state(state);
                if imp.started_hidden.get() && !background {
                    // Started at login with the preference since turned off.
                    self.quit_if_hidden();
                }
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
            Event::RefreshFinished => self.show_refreshing(false),
            Event::State(s) => self.set_state(s),
            Event::Toast(s) => self.toast(&s),
            Event::Wifi { connected, kind } => self.show_wifi(connected, kind),
            Event::TravelAutoOn(ssid) if !self.is_visible() => self.notify(
                NOTIFY_TRAVEL,
                "Travel Mode Is On",
                &format!(
                    "Connected to the airplane Wi-Fi “{ssid}”. Power Manager is limiting the \
                     charger's ports for the seat outlet."
                ),
                None,
            ),
            Event::TravelAutoOn(ssid) => self.toast_with(
                &format!("Travel mode is on for the airplane Wi-Fi “{ssid}”"),
                "_Undo",
                |w| w.set_travel_enabled(false),
            ),
            Event::TravelAutoOff(ssid) if !self.is_visible() => self.notify(
                NOTIFY_TRAVEL,
                "Travel Mode Is Off",
                &format!(
                    "Left the airplane Wi-Fi “{ssid}”. Power Manager is putting your own \
                     charging setup back."
                ),
                None,
            ),
            Event::TravelAutoOff(ssid) => self.toast(&glib::markup_escape_text(&format!(
                "Left the airplane Wi-Fi “{ssid}”: travel mode is off and your own setup \
                 comes back"
            ))),
            Event::TravelOffer(ssid) if !self.is_visible() => self.notify(
                NOTIFY_TRAVEL,
                "Airplane Wi-Fi Nearby",
                &format!(
                    "“{ssid}” is in range. Travel mode keeps the charger under a seat outlet's \
                     limit."
                ),
                Some(("Turn On", "app.travel-on")),
            ),
            Event::TravelOffer(ssid) => self.toast_with(
                &format!(
                    "Airplane Wi-Fi “{ssid}” is nearby. Travel mode keeps the charger under a \
                     seat outlet's limit."
                ),
                "_Turn On",
                |w| w.set_travel_enabled(true),
            ),
            Event::Background(r) => {
                self.set_background(match r {
                    Ok(()) => Background::Allowed,
                    Err(why) => Background::Refused(why),
                });
                let on = imp.state.borrow().prefs.run_in_background;
                imp.updating.set(true);
                imp.run_bg_row.set_active(on);
                imp.updating.set(false);
                if self.imp().started_hidden.get() && !self.runs_in_background() {
                    // Started at login, but it may no longer run hidden.
                    self.quit_if_hidden();
                }
            }
            Event::BackgroundTravelProblem(why) if !self.is_visible() => {
                self.notify(NOTIFY_PROBLEM, "Travel Mode Needs Attention", &why, None)
            }
            Event::BackgroundTravelProblem(why) => {
                self.toast(&glib::markup_escape_text(&why));
            }
            Event::Firmware(e) => self.firmware_event(e),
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
        imp.history_pref_row.set_active(s.prefs.show_history);
        // While the portal is asked, the switch shows what the user chose.
        if *imp.background.borrow() != Background::Asking {
            imp.run_bg_row.set_active(s.prefs.run_in_background);
        }
        // A pending amount the user is still choosing wins over the saved one.
        if imp.travel_debounce.borrow().is_none() {
            let l = s.travel.limits.normalized();
            imp.travel_row.set_active(s.travel.enabled);
            imp.travel_budget_row.set_value(f64::from(l.budget_w));
            imp.travel_laptop_row.set_value(f64::from(l.laptop_w));
        }
        imp.updating.set(false);
        self.apply_show_history(s.prefs.show_history);
        let summary = airplane::summary(&airplane::builtin(), &s.airplane);
        imp.airplane_networks_row.set_subtitle(&summary);
        imp.airplane_networks_pref_row.set_subtitle(&summary);
        if let Some(d) = imp.airplane_dialog.borrow().as_ref() {
            d.update(&s.airplane);
        }
        if !imp.card_loaded.get() {
            self.load_contact_card(s.contact_card.clone());
        }
        imp.state.replace(s);
        self.update_travel();
        self.update_charger_page();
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
        // No Bluetooth scan for a hidden window (started at login).
        if !self.is_visible() {
            imp.refresh_on_show.set(true);
            return;
        }
        if imp.refresh_stack.visible_child_name().as_deref() == Some("busy") {
            return;
        }
        self.show_refreshing(true);
        self.send(Cmd::Refresh);
    }

    /// Swap the Refresh button's icon for a spinner while a refresh runs.
    /// The button stays put, so the header bar doesn't shift.
    fn show_refreshing(&self, busy: bool) {
        let imp = self.imp();
        let (page, text) = if busy {
            ("busy", "Looking for chargers")
        } else {
            ("idle", "Refresh")
        };
        imp.refresh_stack.set_visible_child_name(page);
        imp.refresh_button.set_tooltip_text(Some(text));
        imp.refresh_button
            .update_property(&[gtk::accessible::Property::Label(text)]);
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
        imp.serial.replace(e.serial.clone());
        imp.fw.replace(Default::default());
        imp.pic.borrow_mut().result = None;
        imp.identity.set(Some(e.identity()));
        imp.this_computer.set(None);
        imp.placement.set(Placement::Unknown);
        imp.stuck_port.set(None);
        imp.switch_offer.set(Offer::None);
        imp.was_live.set(false);
        self.select_history(e.mac.as_deref());
        imp.current.replace(Some(e));
        if imp.nav.visible_page().and_then(|p| p.tag()).as_deref() != Some("charger") {
            imp.nav.push_by_tag("charger");
        }
        self.connect_current();
    }

    fn reset_live(&self) {
        let imp = self.imp();
        imp.status.replace(None);
        imp.travel_view.replace(None);
        imp.syncs.borrow_mut().reset();
        if let Some(id) = imp.debounce.take() {
            id.remove();
        }
        self.hide_load_test();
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
            model: e.model.clone(),
        });
    }

    fn confirm_pair(&self) {
        let d = adw::AlertDialog::new(
            Some("Pair This Charger?"),
            Some(
                "First reset the charger's Bluetooth: hold its button for about 7 seconds. \
                 Then choose Pair.\n\nPairing binds the charger to this computer. The Anker \
                 phone app cannot connect to it afterward until you reset it again and add \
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
            model: e.model.clone(),
        });
    }

    fn close_charger(&self) {
        let imp = self.imp();
        self.next_session();
        self.send(Cmd::Disconnect);
        imp.current.replace(None);
        imp.conn.replace(None);
        self.select_history(None);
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
                    imp.serial.replace(Some(s));
                }
                self.set_conn(ConnInput::Connected);
            }
            ChargerEvent::Status(s) => {
                self.record_history(&s);
                imp.status.replace(Some(*s));
                self.show_status();
            }
            ChargerEvent::Backfill(readings) => {
                if let Some(h) = imp.history.borrow().clone() {
                    let now = Instant::now();
                    let mut h = h.borrow_mut();
                    for (age, s) in readings {
                        if let Some(at) = now.checked_sub(age) {
                            h.push(Sample::from_status(at, &s));
                        }
                    }
                }
                imp.history_chart.data_changed();
                self.update_history_summary(true);
            }
            ChargerEvent::ThisComputer(p) => {
                imp.placement.set(p);
                // While a new test runs, the port found before stays.
                if !p.testing() {
                    imp.this_computer.set(p.port());
                }
                imp.history_chart
                    .set_labels(history::labels(imp.this_computer.get()));
                self.update_history_summary(true);
                self.show_status();
            }
            ChargerEvent::LoadTest(v) => self.load_test_event(*v),
            ChargerEvent::SwitchTest(v) => self.switch_test_event(v),
            ChargerEvent::SwitchOffer(o) => self.switch_offer_event(o),
            ChargerEvent::Travel(v) => self.travel_event(v),
            ChargerEvent::TravelRestored(what) => self.toast(&format!(
                "Travel mode ended. Your own setup is back: {what}"
            )),
            ChargerEvent::Op(e) => self.op_event(e),
            ChargerEvent::WriteAck { setting, ok } => {
                if !ok {
                    self.toast(&refused_message(setting));
                }
            }
            ChargerEvent::Ended(r) => {
                // The connection ended with a port the switch test switched
                // off not confirmed back on: say so until it is on again.
                if let Some(p) = imp.switch_view.get().and_then(|v| v.port_off()) {
                    if imp.stuck_port.get().is_none() {
                        imp.stuck_port.set(Some(p));
                        self.toast(&format!(
                            "{} may still be off. Reconnect to turn it back on.",
                            PORT_NAMES[p]
                        ));
                    }
                }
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
        // No setting is written during a firmware update or upload.
        let live = conn.is_live() && imp.op.get().is_none();
        imp.travel_row.set_sensitive(imp.op.get().is_none());
        imp.travel_laptop_row.set_sensitive(imp.op.get().is_none());
        imp.travel_budget_row.set_sensitive(imp.op.get().is_none());
        self.set_action_enabled(
            "check-this-computer",
            live && !imp.placement.get().testing(),
        );
        let switching = imp.switch_view.get().is_some_and(|v| v.active());
        imp.switch_button.set_sensitive(live && !switching);
        self.update_firmware();
        self.update_picture();
        let st = imp.status.borrow().clone().unwrap_or_default();
        imp.brightness_row
            .set_sensitive(live && st.brightness.is_some());
        // Travel mode owns the charging mode while it is on or restoring.
        let travel_busy = imp.travel_row.is_active()
            || imp
                .travel_view
                .borrow()
                .as_ref()
                .is_some_and(|v| v.phase == Phase::Restoring);
        imp.charging_mode_row
            .set_sensitive(live && st.charging_mode.is_some() && !travel_busy);
        imp.screen_off_row
            .set_sensitive(live && st.screen_off.is_some());
        imp.orientation_row
            .set_sensitive(live && st.orientation.is_some());
        imp.auto_rotate_row
            .set_sensitive(live && st.auto_rotate.is_some());
        for (g, c) in [&*imp.port1, &*imp.port2, &*imp.port3]
            .iter()
            .zip(st.controls.iter())
        {
            // The switch test owns the port switches while it runs.
            g.output_row()
                .set_sensitive(live && c.is_some() && !switching);
        }
    }

    fn show_status(&self) {
        let imp = self.imp();
        let status = imp.status.borrow().clone().unwrap_or_default();
        let now_unix = now_unix();
        let v = charger_view(&status, imp.this_computer.get(), now_unix);
        let p = imp.placement.get();
        imp.this_computer_row
            .set_subtitle(&this_computer::placement_text(&p, now_unix).line());
        // A port left off is on again once the charger says so.
        if let Some(sp) = imp.stuck_port.get() {
            if status.controls[sp].is_some_and(|c| c.on) {
                imp.stuck_port.set(None);
                self.toast(&format!("{} is back on", PORT_NAMES[sp]));
                if imp.test_view.borrow().is_none() && imp.switch_view.get().is_none() {
                    imp.test_group.set_visible(false);
                }
                self.update_test_rows();
            }
            self.update_switch_row();
        }
        imp.total_row.set_subtitle(&v.total);
        imp.total_row
            .get()
            .update_property(&[gtk::accessible::Property::Description(&v.total_spoken)]);
        imp.firmware_row.set_subtitle(&v.firmware);
        for (g, p) in [&*imp.port1, &*imp.port2, &*imp.port3].iter().zip(&v.ports) {
            g.set_view(p);
        }
        let now = Instant::now();
        imp.updating.set(true);
        if let Some(b) = v.brightness {
            let show = imp.syncs.borrow_mut().brightness.reported(b, now);
            if let Some(b) = show {
                imp.brightness_row.set_value(f64::from(b));
            }
        }
        let set = &v.settings;
        for (row, setting, view) in [
            (
                &*imp.charging_mode_row,
                ComboSetting::ChargingMode,
                &set.charging_mode,
            ),
            (
                &*imp.screen_off_row,
                ComboSetting::ScreenOff,
                &set.screen_off,
            ),
            (
                &*imp.orientation_row,
                ComboSetting::Orientation,
                &set.orientation,
            ),
        ] {
            set_items(row, &view.items);
            if let (Some(raw), Some(index)) = (view.raw, view.selected) {
                let show = setting.sync(&mut imp.syncs.borrow_mut()).reported_within(
                    raw,
                    now,
                    SETTING_GRACE,
                );
                if show.is_some() {
                    row.set_selected(index as u32);
                }
            }
        }
        if let Some(a) = set.auto_rotate {
            let show = imp
                .syncs
                .borrow_mut()
                .auto_rotate
                .reported_within(a, now, SETTING_GRACE);
            if let Some(a) = show {
                imp.auto_rotate_row.set_active(a);
            }
        }
        for (i, g) in [&*imp.port1, &*imp.port2, &*imp.port3].iter().enumerate() {
            if let Some(on) = set.port_on[i] {
                let show = imp.syncs.borrow_mut().ports[i].reported_within(on, now, SETTING_GRACE);
                if let Some(on) = show {
                    g.output_row().set_active(on);
                }
            }
        }
        imp.updating.set(false);
        self.update_travel();
        self.update_charger_page();
    }

    fn combo_changed(&self, setting: ComboSetting, index: usize) {
        let imp = self.imp();
        if imp.updating.get() {
            return;
        }
        // The extra "Custom" or "Other" item writes nothing.
        let Some(w) = setting.write_for(index) else {
            return;
        };
        setting
            .sync(&mut imp.syncs.borrow_mut())
            .sent(w.expected(), Instant::now());
        self.send(Cmd::Write(w));
    }

    fn port_switch_changed(&self, i: usize, row: &adw::SwitchRow) {
        let imp = self.imp();
        if imp.updating.get() {
            return;
        }
        let on = row.is_active();
        if !port_off_needs_confirmation(i, on, imp.this_computer.get()) {
            self.write_port(i, on);
            return;
        }
        let name = PORT_NAMES[i];
        let d = adw::AlertDialog::new(
            Some(&format!("Turn Off Port {name}?")),
            Some(&format!(
                "Port {name} looks like the one powering this computer. Turning it off stops \
                 charging this computer until you turn it on again."
            )),
        );
        d.add_responses(&[("cancel", "_Cancel"), ("off", "_Turn Off")]);
        d.set_response_appearance("off", adw::ResponseAppearance::Destructive);
        d.set_default_response(Some("cancel"));
        d.set_close_response("cancel");
        let w = self.downgrade();
        let row = row.clone();
        d.connect_response(None, move |_, r| {
            let Some(w) = w.upgrade() else { return };
            if r == "off" {
                w.write_port(i, false);
            } else {
                let imp = w.imp();
                imp.updating.set(true);
                row.set_active(true);
                imp.updating.set(false);
            }
        });
        d.present(Some(self));
    }

    fn write_port(&self, i: usize, on: bool) {
        let Some(port) = Port::new(i) else { return };
        self.imp().syncs.borrow_mut().ports[i].sent(on, Instant::now());
        self.send(Cmd::Write(Write::PortSwitch { port, on }));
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
                if let Ok(b) = Brightness::new(v) {
                    imp.syncs.borrow_mut().brightness.sent(v, Instant::now());
                    w.send(Cmd::Write(Write::Brightness(b)));
                }
            }
        });
        imp.debounce.replace(Some(id));
    }

    // -- dialogs -------------------------------------------------------------

    pub(super) fn show_sign_in(&self) {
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

    pub(super) fn show_airplane_networks(&self) {
        let imp = self.imp();
        if imp.airplane_dialog.borrow().is_some() {
            return;
        }
        let lists = imp.state.borrow().airplane.clone();
        let w = self.downgrade();
        let d = AirplaneDialog::new(lists, move |lists| {
            if let Some(w) = w.upgrade() {
                w.send(Cmd::SetAirplaneNetworks(lists));
            }
        });
        let w = self.downgrade();
        d.dialog().connect_closed(move |_| {
            if let Some(w) = w.upgrade() {
                w.imp().airplane_dialog.replace(None);
            }
        });
        imp.airplane_dialog.replace(Some(d.clone()));
        d.dialog().present(Some(self));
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
