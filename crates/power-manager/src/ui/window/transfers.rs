//! The charger page's firmware group (check, download, the confirmation and
//! the transfer's progress) and screen picture group (choose, preview,
//! upload). **Experimental**: neither has run on a real charger yet; every
//! lock of `prime-ctl ota` and `prime-ctl screensaver upload` holds here
//! too (see [`crate::backend::FIRMWARE_ALLOWLIST`] and
//! [`crate::backend::PICTURE_ALLOWLIST`]).

use super::Window;
use crate::backend::Cmd;
use crate::contact_card::{self, render, ContactCard, Ec};
use crate::update::{self, FirmwareEvent, Offer, Op, OpEvent, Readiness};
use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::{gdk, gio, glib};
use prime_proto::screensaver::picture::{self, Fit};

/// What the firmware group shows.
#[derive(Debug, Default)]
pub struct FirmwareUi {
    checking: bool,
    /// The last check's answer.
    offer: Option<Result<Option<Offer>, String>>,
    /// Bytes received, while downloading.
    download: Option<(u64, Option<u64>)>,
    /// The download, verified and checked against the charger.
    ready: Option<Result<Readiness, String>>,
    /// The last install: whether it worked, and what happened.
    result: Option<(bool, String)>,
}

impl FirmwareUi {
    fn offered(&self) -> Option<&Offer> {
        self.offer.as_ref()?.as_ref().ok()?.as_ref()
    }

    fn installable(&self) -> bool {
        self.offered().is_some() && matches!(&self.ready, Some(Ok(r)) if r.problems.is_empty())
    }
}

/// What the screen picture group shows.
#[derive(Debug, Default)]
pub struct PictureUi {
    /// The file chosen, by name, and its bytes.
    name: Option<String>,
    bytes: Option<glib::Bytes>,
    /// Reading or converting it.
    busy: bool,
    /// Counts conversions, so that a stale one is dropped.
    generation: u64,
    /// The picture as it will be sent, or why it cannot be.
    converted: Option<Result<Converted, String>>,
    /// The last upload: whether it worked, and what happened.
    pub(super) result: Option<(bool, String)>,
}

/// A chosen picture, converted for the charger.
#[derive(Debug)]
struct Converted {
    jpeg: Vec<u8>,
    /// The JPEG decoded again, as the charger will show it.
    preview: gdk::Texture,
    /// For a contact card, its QR code.
    qr: Option<QrInfo>,
}

/// A contact card's QR code, for the preview's caption.
#[derive(Clone, Copy, Debug)]
struct QrInfo {
    version: i16,
    ec: Ec,
    module: u32,
    left_out: usize,
}

/// How long typing rests before the contact card is saved and redrawn.
const CARD_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(300);

impl PictureUi {
    fn ready(&self) -> Option<&Converted> {
        self.converted.as_ref()?.as_ref().ok()
    }
}

const EXPERIMENTAL: &str = "Experimental: installing firmware from this app has not been tested \
                            on a real charger yet.";

impl Window {
    pub(super) fn setup_firmware(&self) {
        let imp = self.imp();
        let w = self.downgrade();
        imp.firmware_check_button.connect_clicked(move |_| {
            if let Some(w) = w.upgrade() {
                w.check_firmware();
            }
        });
        let w = self.downgrade();
        imp.firmware_action_button.connect_clicked(move |_| {
            if let Some(w) = w.upgrade() {
                if w.imp().fw.borrow().installable() {
                    w.confirm_install();
                } else {
                    w.download_firmware();
                }
            }
        });
        let w = self.downgrade();
        imp.firmware_cancel_button.connect_clicked(move |b| {
            if let Some(w) = w.upgrade() {
                b.set_sensitive(false);
                w.imp().firmware_progress_title.set_label("Cancelling…");
                w.send(Cmd::CancelTransfer);
            }
        });
    }

    /// The installed version as the charger reports it, e.g. "v1.6.1.0".
    fn installed_version(&self) -> Option<String> {
        self.imp()
            .status
            .borrow()
            .as_ref()
            .and_then(|s| s.firmware)
            .map(|f| f.to_string())
    }

    pub(super) fn check_firmware(&self) {
        let imp = self.imp();
        let (Some(serial), Some(installed)) =
            (imp.serial.borrow().clone(), self.installed_version())
        else {
            return;
        };
        let mac = imp.current.borrow().as_ref().and_then(|e| e.mac.clone());
        imp.fw.replace(FirmwareUi {
            checking: true,
            ..FirmwareUi::default()
        });
        self.update_firmware();
        self.send(Cmd::CheckFirmware {
            serial,
            installed,
            mac,
        });
    }

    pub(super) fn download_firmware(&self) {
        let imp = self.imp();
        let (Some(serial), Some(installed)) =
            (imp.serial.borrow().clone(), self.installed_version())
        else {
            return;
        };
        {
            let mut fw = imp.fw.borrow_mut();
            fw.download = Some((0, None));
            fw.ready = None;
        }
        super::super::announce(
            self,
            "Downloading the firmware update",
            gtk::AccessibleAnnouncementPriority::Medium,
        );
        self.update_firmware();
        self.send(Cmd::DownloadFirmware { serial, installed });
    }

    pub(super) fn firmware_event(&self, e: FirmwareEvent) {
        let imp = self.imp();
        let spoken = {
            let mut fw = imp.fw.borrow_mut();
            match e {
                FirmwareEvent::Checked(r) => {
                    let spoken = match &r {
                        Ok(Some(o)) => format!("Firmware {} is available", o.version),
                        Ok(None) => "The firmware is up to date".into(),
                        Err(e) => e.clone(),
                    };
                    *fw = FirmwareUi {
                        offer: Some(r),
                        ..FirmwareUi::default()
                    };
                    Some(spoken)
                }
                FirmwareEvent::Downloading { received, total } => {
                    fw.download = Some((received, total));
                    None
                }
                FirmwareEvent::Downloaded(r) => {
                    fw.download = None;
                    let spoken = match &r {
                        Ok(r) if r.problems.is_empty() => {
                            "The update is downloaded and verified. It can be installed.".into()
                        }
                        Ok(r) => {
                            format!("The update cannot be installed: {}", r.problems.join("; "))
                        }
                        Err(e) => e.clone(),
                    };
                    fw.ready = Some(r);
                    Some(spoken)
                }
            }
        };
        if let Some(s) = spoken {
            super::super::announce(self, &s, gtk::AccessibleAnnouncementPriority::Medium);
        }
        self.update_firmware();
    }

    /// Refresh the firmware group from the state.
    pub(super) fn update_firmware(&self) {
        let imp = self.imp();
        let fw = imp.fw.borrow();
        let op = imp.op.get();
        let installed = self.installed_version();
        let signed_in = imp.account.borrow().is_some();
        let live = imp.conn.borrow().as_ref().is_some_and(|c| c.is_live());

        imp.firmware_row
            .set_subtitle(installed.as_deref().unwrap_or("—"));
        let mut description = EXPERIMENTAL.to_string();
        if !signed_in {
            description = format!("{} {description}", update::GUEST_CHECK);
        }
        if op == Some(Op::Firmware) {
            description = format!("{description} {}", update::CANCEL_EXPLAINED);
        }
        imp.firmware_group.set_description(Some(&description));

        imp.firmware_check_button.set_sensitive(
            live && signed_in
                && op.is_none()
                && !fw.checking
                && fw.download.is_none()
                && installed.is_some()
                && imp.serial.borrow().is_some(),
        );
        imp.firmware_check_button.set_label(if fw.checking {
            "Checking…"
        } else {
            "_Check for Updates"
        });

        // The offer row: the result of the last install, else the offer.
        let row = &imp.firmware_offer_row;
        let button = &imp.firmware_action_button;
        let mut button_label = None;
        let (title, subtitle) = if let Some((ok, message)) = &fw.result {
            let t = if *ok {
                "Update Installed"
            } else {
                "Update Not Installed"
            };
            (Some(t.to_string()), message.clone())
        } else {
            match &fw.offer {
                None => (None, String::new()),
                Some(Err(e)) => (Some("Could Not Check".into()), e.clone()),
                Some(Ok(None)) => (
                    Some("Up to Date".into()),
                    format!(
                        "Anker offers nothing newer than {}.",
                        installed.as_deref().unwrap_or("the installed version")
                    ),
                ),
                Some(Ok(Some(o))) => {
                    let size = o.size.map(update::size_text);
                    let state = match (&fw.download, &fw.ready) {
                        (Some((received, total)), _) => {
                            button_label = Some(("Downloading…", false));
                            match total {
                                Some(t) if *t > 0 => {
                                    format!("Downloading: {}%", received * 100 / t)
                                }
                                _ => "Downloading…".into(),
                            }
                        }
                        (None, Some(Ok(r))) if r.problems.is_empty() => {
                            button_label = Some(("_Install Update…", op.is_none() && live));
                            "Downloaded and verified".into()
                        }
                        (None, Some(Ok(r))) => {
                            format!("Cannot be installed: {}", r.problems.join("; "))
                        }
                        (None, Some(Err(e))) => {
                            button_label = Some(("_Download", op.is_none()));
                            format!("Download failed: {e}")
                        }
                        (None, None) => {
                            button_label = Some(("_Download", op.is_none()));
                            "Not downloaded yet".into()
                        }
                    };
                    let subtitle = match size {
                        Some(s) => format!("{s} · {state}"),
                        None => state,
                    };
                    (Some(format!("Version {} Available", o.version)), subtitle)
                }
            }
        };
        row.set_visible(title.is_some());
        if let Some(t) = title {
            row.set_title(&t);
            row.set_subtitle(&subtitle);
        }
        button.set_visible(button_label.is_some());
        if let Some((label, sensitive)) = button_label {
            button.set_label(label);
            button.set_use_underline(true);
            button.set_sensitive(sensitive);
            let spoken = label.replace(['_', '…'], "");
            button.update_property(&[gtk::accessible::Property::Label(&format!(
                "{spoken} firmware {}",
                fw.offered().map(|o| o.version.as_str()).unwrap_or_default()
            ))]);
            if fw.installable() {
                button.add_css_class("destructive-action");
            } else {
                button.remove_css_class("destructive-action");
            }
        }

        let notes = fw
            .offered()
            .and_then(|o| o.notes.clone())
            .filter(|_| fw.result.is_none());
        imp.firmware_notes_row.set_visible(notes.is_some());
        imp.firmware_notes_label
            .set_label(notes.as_deref().unwrap_or_default());

        imp.firmware_progress_row
            .set_visible(op == Some(Op::Firmware));
    }

    /// The confirmation: what can go wrong, and the serial number typed
    /// before Install becomes active.
    pub(super) fn confirm_install(&self) {
        let imp = self.imp();
        let Some(serial) = imp.serial.borrow().clone() else {
            return;
        };
        let version = imp
            .fw
            .borrow()
            .offered()
            .map(|o| o.version.clone())
            .unwrap_or_default();
        let installed = self.installed_version().unwrap_or_else(|| "?".into());
        let d = adw::AlertDialog::new(
            Some(&format!("Install Firmware {version}?")),
            Some(&format!(
                "{}\n\nThe charger has {installed}. To confirm, type its serial number, {serial}.",
                update::INSTALL_WARNING
            )),
        );
        let entry = gtk::Entry::builder()
            .placeholder_text("Serial number")
            .activates_default(false)
            .build();
        entry.update_property(&[gtk::accessible::Property::Label(
            "Serial number of the charger, typed to confirm",
        )]);
        d.set_extra_child(Some(&entry));
        d.add_responses(&[("cancel", "_Cancel"), ("install", "_Install")]);
        d.set_response_appearance("install", adw::ResponseAppearance::Destructive);
        d.set_response_enabled("install", false);
        d.set_default_response(Some("cancel"));
        d.set_close_response("cancel");
        let dialog = d.downgrade();
        entry.connect_changed(move |e| {
            if let Some(d) = dialog.upgrade() {
                d.set_response_enabled("install", e.text().trim() == serial);
            }
        });
        let w = self.downgrade();
        let typed = entry.clone();
        d.connect_response(None, move |_, r| {
            if r == "install" {
                if let Some(w) = w.upgrade() {
                    w.install_firmware(typed.text().trim().to_string());
                }
            }
        });
        d.present(Some(self));
        entry.grab_focus();
    }

    fn install_firmware(&self, typed_serial: String) {
        if self.imp().op.get().is_some() || !self.imp().fw.borrow().installable() {
            return;
        }
        let session = self.start_op(Op::Firmware);
        self.send(Cmd::InstallFirmware {
            session,
            typed_serial,
        });
    }

    /// A firmware update (or upload) starts: the page stays put, the app
    /// keeps the session from suspending, and every other write waits.
    /// Returns the session id of its events.
    fn start_op(&self, op: Op) -> u64 {
        let imp = self.imp();
        imp.op.set(Some(op));
        imp.op_quarter.set(0);
        imp.op_title.replace(String::new());
        let reason = match op {
            Op::Firmware => {
                imp.fw.borrow_mut().result = None;
                "Updating the charger's firmware"
            }
            Op::Picture => {
                imp.pic.borrow_mut().result = None;
                "Uploading a picture to the charger"
            }
        };
        self.hide_load_test();
        imp.charger_page.set_can_pop(false);
        if let Some(app) = self.application() {
            let cookie = app.inhibit(
                Some(self),
                gtk::ApplicationInhibitFlags::SUSPEND | gtk::ApplicationInhibitFlags::LOGOUT,
                Some(reason),
            );
            imp.inhibit.set(Some(cookie));
        }
        self.op_widgets(op).cancel.set_sensitive(true);
        self.show_op_progress("Starting", Some(0.0), None);
        let session = self.next_session();
        self.update_charger_page();
        session
    }

    /// The progress row's parts for `op`.
    fn op_widgets(&self, op: Op) -> OpWidgets {
        let imp = self.imp();
        match op {
            Op::Firmware => OpWidgets {
                title: imp.firmware_progress_title.get(),
                detail: imp.firmware_progress_detail.get(),
                cancel: imp.firmware_cancel_button.get(),
                bar: imp.firmware_bar.get(),
                what: "update",
            },
            Op::Picture => OpWidgets {
                title: imp.picture_progress_title.get(),
                detail: imp.picture_progress_detail.get(),
                cancel: imp.picture_cancel_button.get(),
                bar: imp.picture_bar.get(),
                what: "picture",
            },
        }
    }

    fn show_op_progress(
        &self,
        title: &str,
        fraction: Option<f64>,
        left: Option<std::time::Duration>,
    ) {
        let imp = self.imp();
        let Some(op) = imp.op.get() else { return };
        let w = self.op_widgets(op);
        if *imp.op_title.borrow() != title {
            imp.op_title.replace(title.to_string());
            if title != "Starting" {
                super::super::announce(self, title, gtk::AccessibleAnnouncementPriority::Medium);
            }
        }
        if !w.cancel.is_sensitive() {
            // Cancelling: keep saying so until it ends.
            return;
        }
        w.title.set_label(title);
        let detail = match (fraction, left) {
            (Some(f), Some(l)) => format!("{}% · {}", (f * 100.0).round(), update::left_text(l)),
            (Some(f), None) => format!("{}%", (f * 100.0).round()),
            (None, Some(l)) => update::left_text(l),
            (None, None) => "Keep the charger plugged in and this window open".into(),
        };
        w.detail.set_label(&detail);
        match fraction {
            Some(f) => {
                w.bar.set_fraction(f);
                let q = update::quarter(f);
                if q > imp.op_quarter.get() && q < 4 {
                    imp.op_quarter.set(q);
                    super::super::announce(
                        self,
                        &format!("{}% of the {} sent", u32::from(q) * 25, w.what),
                        gtk::AccessibleAnnouncementPriority::Low,
                    );
                }
            }
            None => w.bar.pulse(),
        }
    }

    pub(super) fn op_event(&self, e: OpEvent) {
        let imp = self.imp();
        match e {
            OpEvent::Progress {
                title,
                fraction,
                left,
                ..
            } => self.show_op_progress(&title, fraction, left),
            OpEvent::Finished { op, ok, message } => {
                imp.op.set(None);
                imp.charger_page.set_can_pop(true);
                if let (Some(app), Some(cookie)) = (self.application(), imp.inhibit.take()) {
                    app.uninhibit(cookie);
                }
                match op {
                    Op::Firmware => {
                        let mut fw = imp.fw.borrow_mut();
                        if ok {
                            // The offer is installed; a new check starts afresh.
                            *fw = FirmwareUi::default();
                        }
                        fw.result = Some((ok, message.clone()));
                    }
                    Op::Picture => imp.pic.borrow_mut().result = Some((ok, message.clone())),
                }
                self.toast(&glib::markup_escape_text(&message));
                super::super::announce(self, &message, gtk::AccessibleAnnouncementPriority::High);
                self.update_charger_page();
            }
        }
    }

    /// For screenshots: check, download, then open the confirmation
    /// (`confirm`) or start the (fake) update. True once done.
    pub(in crate::ui) fn screenshot_install_step(&self, confirm: bool) -> bool {
        if !self.open_demo_charger() {
            return false;
        }
        let imp = self.imp();
        let live = imp.conn.borrow().as_ref().is_some_and(|c| c.is_live());
        if !live || self.installed_version().is_none() {
            return false;
        }
        let (checked, offered, busy, installable) = {
            let fw = imp.fw.borrow();
            (
                fw.offer.is_some(),
                fw.offered().is_some(),
                fw.checking || fw.download.is_some() || fw.ready.is_some(),
                fw.installable(),
            )
        };
        if installable {
            match (confirm, imp.serial.borrow().clone()) {
                (true, _) => self.confirm_install(),
                // As if the serial number had been typed.
                (false, Some(serial)) => self.install_firmware(serial),
                (false, None) => return false,
            }
            return true;
        }
        if !checked && !busy {
            self.check_firmware();
        } else if offered && !busy {
            self.download_firmware();
        }
        false
    }

    /// Closing the window would stop the operation part way: refuse, and
    /// say why.
    pub(super) fn refuse_close_during_op(&self) -> bool {
        let what = match self.imp().op.get() {
            None => return false,
            Some(Op::Firmware) => "firmware update",
            Some(Op::Picture) => "picture upload",
        };
        self.toast(&format!(
            "Wait until the {what} is finished, or cancel it first."
        ));
        true
    }
}

/// The Fit row's choices, in its order.
const FITS: [Fit; 2] = [Fit::Crop, Fit::Letterbox];

impl Window {
    pub(super) fn setup_picture(&self) {
        let imp = self.imp();
        let w = self.downgrade();
        imp.picture_choose_button.connect_clicked(move |_| {
            if let Some(w) = w.upgrade() {
                w.choose_picture();
            }
        });
        let w = self.downgrade();
        imp.picture_fit_row.connect_selected_notify(move |_| {
            if let Some(w) = w.upgrade() {
                w.convert_picture();
            }
        });
        let w = self.downgrade();
        imp.picture_upload_button.connect_clicked(move |_| {
            if let Some(w) = w.upgrade() {
                w.upload_picture();
            }
        });
        let w = self.downgrade();
        imp.picture_cancel_button.connect_clicked(move |b| {
            if let Some(w) = w.upgrade() {
                b.set_sensitive(false);
                w.imp().picture_progress_title.set_label("Cancelling…");
                w.send(Cmd::CancelTransfer);
            }
        });
        let w = self.downgrade();
        imp.picture_source_card.connect_toggled(move |b| {
            if let Some(w) = w.upgrade() {
                w.source_changed(b.is_active());
            }
        });
        self.connect_card_entry(&imp.contact_heading_row, |c, t| c.heading = t);
        self.connect_card_entry(&imp.contact_name_row, |c, t| c.name = Some(t));
        self.connect_card_entry(&imp.contact_email_row, |c, t| c.email = Some(t));
        self.connect_card_entry(&imp.contact_phone_row, |c, t| c.phone = t);
        self.connect_card_check(&imp.contact_name_shown, |c, on| c.show_name = on);
        self.connect_card_check(&imp.contact_email_shown, |c, on| c.show_email = on);
        self.connect_card_check(&imp.contact_phone_shown, |c, on| c.show_phone = on);
        self.update_picture();
    }

    fn connect_card_entry(&self, row: &adw::EntryRow, set: fn(&mut ContactCard, String)) {
        let w = self.downgrade();
        row.connect_changed(move |r| {
            let Some(w) = w.upgrade() else { return };
            if !w.imp().card_filling.get() {
                set(&mut w.imp().card.borrow_mut(), r.text().to_string());
                w.card_edited();
            }
        });
    }

    fn connect_card_check(&self, check: &gtk::CheckButton, set: fn(&mut ContactCard, bool)) {
        let w = self.downgrade();
        check.connect_toggled(move |c| {
            let Some(w) = w.upgrade() else { return };
            if !w.imp().card_filling.get() {
                set(&mut w.imp().card.borrow_mut(), c.is_active());
                w.card_edited();
            }
        });
    }

    /// The Screen Picture group makes a contact card.
    fn is_card(&self) -> bool {
        self.imp().picture_source_card.is_active()
    }

    /// Put the saved contact card in the rows, with suggestions in the
    /// fields the user has never had (never in demo mode).
    pub(super) fn load_contact_card(&self, card: ContactCard) {
        let imp = self.imp();
        let suggested = if crate::demo::scenario().is_none() {
            let real = glib::real_name().to_string_lossy().into_owned();
            let home = glib::home_dir();
            // Inside the Flatpak XDG_CONFIG_HOME is the app's own folder;
            // the host's Git settings are under the home folder.
            let xdg = (!std::path::Path::new("/.flatpak-info").exists())
                .then(|| std::env::var_os("XDG_CONFIG_HOME"))
                .flatten()
                .filter(|x| !x.is_empty())
                .map(std::path::PathBuf::from);
            let git =
                contact_card::read_git_user(&contact_card::git_config_paths(&home, xdg.as_deref()));
            contact_card::suggestions(&card, Some(&real), &git)
        } else {
            contact_card::GitUser::default()
        };
        imp.card_filling.set(true);
        imp.contact_heading_row.set_text(&card.heading);
        imp.contact_name_row.set_text(
            card.name
                .as_deref()
                .or(suggested.name.as_deref())
                .unwrap_or_default(),
        );
        imp.contact_email_row.set_text(
            card.email
                .as_deref()
                .or(suggested.email.as_deref())
                .unwrap_or_default(),
        );
        imp.contact_phone_row.set_text(&card.phone);
        imp.contact_name_shown.set_active(card.show_name);
        imp.contact_email_shown.set_active(card.show_email);
        imp.contact_phone_shown.set_active(card.show_phone);
        if card.selected {
            imp.picture_source_card.set_active(true);
        }
        imp.card_filling.set(false);
        imp.card.replace(card);
        imp.card_loaded.set(true);
        self.convert_picture();
        self.update_picture();
    }

    /// The source changed: save it, and show what the new one makes.
    fn source_changed(&self, card: bool) {
        let imp = self.imp();
        if imp.card_filling.get() {
            return;
        }
        imp.card.borrow_mut().selected = card;
        self.save_contact_card();
        {
            let mut pic = imp.pic.borrow_mut();
            // Drop a conversion still running for the other source.
            pic.generation += 1;
            pic.busy = false;
            pic.converted = None;
            pic.result = None;
        }
        self.convert_picture();
        self.update_picture();
    }

    fn save_contact_card(&self) {
        let card = self.imp().card.borrow().clone();
        self.send(Cmd::SetContactCard(card));
    }

    /// A field changed: save and redraw once typing rests.
    fn card_edited(&self) {
        let imp = self.imp();
        imp.pic.borrow_mut().result = None;
        if let Some(id) = imp.card_debounce.take() {
            id.remove();
        }
        let w = self.downgrade();
        let id = glib::timeout_add_local_once(CARD_DEBOUNCE, move || {
            if let Some(w) = w.upgrade() {
                w.imp().card_debounce.take();
                w.save_contact_card();
                w.convert_picture();
            }
        });
        imp.card_debounce.replace(Some(id));
        self.update_picture();
    }

    /// The card as the rows show it, suggestions included.
    fn card_for_drawing(&self) -> ContactCard {
        let imp = self.imp();
        ContactCard {
            selected: true,
            heading: imp.contact_heading_row.text().into(),
            name: Some(imp.contact_name_row.text().into()),
            email: Some(imp.contact_email_row.text().into()),
            phone: imp.contact_phone_row.text().into(),
            show_name: imp.contact_name_shown.is_active(),
            show_email: imp.contact_email_shown.is_active(),
            show_phone: imp.contact_phone_shown.is_active(),
        }
    }

    /// Draw the contact card and convert it as an upload would, off the
    /// main thread: at a high JPEG quality, so the QR code stays sharp.
    fn convert_card(&self) {
        let imp = self.imp();
        let card = self.card_for_drawing();
        let generation = {
            let mut pic = imp.pic.borrow_mut();
            pic.generation += 1;
            pic.busy = true;
            pic.generation
        };
        self.update_picture();
        let w = self.downgrade();
        glib::spawn_future_local(async move {
            let r = gio::spawn_blocking(move || {
                let d = render::draw(&card)?;
                let qr = QrInfo {
                    version: d.version,
                    ec: d.ec,
                    module: d.module,
                    left_out: d.left_out,
                };
                let (jpeg, _) = picture::encode_rgb(d.rgb, &picture::SHARP_QUALITIES)
                    .map_err(|e| format!("The card cannot be used: {e}"))?;
                let png = picture::preview_png(&jpeg)?;
                Ok::<_, String>((jpeg.jpeg().to_vec(), png, qr))
            })
            .await
            .unwrap_or_else(|_| Err("Drawing the card stopped unexpectedly.".into()));
            let Some(w) = w.upgrade() else { return };
            let r = r.and_then(|(jpeg, png, qr)| {
                let preview = gdk::Texture::from_bytes(&glib::Bytes::from_owned(png))
                    .map_err(|e| format!("Could not show the preview: {e}"))?;
                Ok(Converted {
                    jpeg,
                    preview,
                    qr: Some(qr),
                })
            });
            let spoken = {
                let mut pic = w.imp().pic.borrow_mut();
                if pic.generation != generation {
                    return;
                }
                pic.busy = false;
                // Speak only a new problem: the preview redraws as the user
                // types, and saying so each time would talk over them.
                let was = pic
                    .converted
                    .as_ref()
                    .and_then(|c| c.as_ref().err())
                    .cloned();
                let spoken = r
                    .as_ref()
                    .err()
                    .filter(|e| Some(*e) != was.as_ref())
                    .cloned();
                pic.converted = Some(r);
                spoken
            };
            if let Some(s) = spoken {
                super::super::announce(&w, &s, gtk::AccessibleAnnouncementPriority::Medium);
            }
            w.update_picture();
        });
    }

    fn fit(&self) -> Fit {
        FITS.get(self.imp().picture_fit_row.selected() as usize)
            .copied()
            .unwrap_or(Fit::Crop)
    }

    /// Ask for a picture file (through the file chooser portal in the
    /// sandbox), then read and convert it.
    fn choose_picture(&self) {
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("Pictures"));
        for mime in [
            "image/png",
            "image/jpeg",
            "image/gif",
            "image/bmp",
            "image/webp",
        ] {
            filter.add_mime_type(mime);
        }
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        let dialog = gtk::FileDialog::builder()
            .title("Choose a Screen Picture")
            .modal(true)
            .filters(&filters)
            .default_filter(&filter)
            .build();
        let w = self.downgrade();
        glib::spawn_future_local(async move {
            let Some(win) = w.upgrade() else { return };
            // Dismissing the chooser is not an error.
            let Ok(file) = dialog.open_future(Some(&win)).await else {
                return;
            };
            win.load_picture(file).await;
        });
    }

    async fn load_picture(&self, file: gio::File) {
        let mut name = file
            .basename()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "Picture".into());
        {
            let mut pic = self.imp().pic.borrow_mut();
            pic.busy = true;
            pic.result = None;
        }
        self.update_picture();
        let info = file
            .query_info_future(
                "standard::size,standard::display-name",
                gio::FileQueryInfoFlags::NONE,
                glib::Priority::DEFAULT,
            )
            .await;
        let r = match info {
            Ok(info) if info.size() > update::MAX_PICTURE_FILE as i64 => Err(format!(
                "The file is larger than {} MB.",
                update::MAX_PICTURE_FILE >> 20
            )),
            Ok(info) => {
                name = info.display_name().to_string();
                Ok(())
            }
            Err(e) => Err(format!("Could not read the file: {e}")),
        };
        let r = match r {
            Ok(()) => match file.load_bytes_future().await {
                Ok((bytes, _)) if bytes.len() > update::MAX_PICTURE_FILE => Err(format!(
                    "The file is larger than {} MB.",
                    update::MAX_PICTURE_FILE >> 20
                )),
                Ok((bytes, _)) => Ok(bytes),
                Err(e) => Err(format!("Could not read the file: {e}")),
            },
            Err(e) => Err(e),
        };
        match r {
            Ok(bytes) => self.set_picture(name, bytes),
            Err(e) => {
                {
                    let mut pic = self.imp().pic.borrow_mut();
                    pic.name = Some(name);
                    pic.bytes = None;
                    pic.busy = false;
                    pic.converted = Some(Err(e.clone()));
                }
                super::super::announce(self, &e, gtk::AccessibleAnnouncementPriority::Medium);
                self.update_picture();
            }
        }
    }

    fn set_picture(&self, name: String, bytes: glib::Bytes) {
        {
            let mut pic = self.imp().pic.borrow_mut();
            pic.name = Some(name);
            pic.bytes = Some(bytes);
            pic.result = None;
        }
        self.convert_picture();
    }

    /// Convert the chosen picture with the chosen fit, off the main thread:
    /// the JPEG that will be sent, and the preview decoded from it.
    fn convert_picture(&self) {
        if self.is_card() {
            self.convert_card();
            return;
        }
        let imp = self.imp();
        let fit = self.fit();
        let (bytes, generation) = {
            let mut pic = imp.pic.borrow_mut();
            let Some(bytes) = pic.bytes.clone() else {
                return;
            };
            pic.generation += 1;
            pic.busy = true;
            (bytes, pic.generation)
        };
        self.update_picture();
        let w = self.downgrade();
        glib::spawn_future_local(async move {
            let r = gio::spawn_blocking(move || {
                let c = picture::convert(&bytes, fit)?;
                let png = picture::preview_png(&c.picture)?;
                Ok::<_, String>((c.picture.jpeg().to_vec(), png))
            })
            .await
            .unwrap_or_else(|_| Err("The conversion stopped unexpectedly.".into()));
            let Some(w) = w.upgrade() else { return };
            let r = r.and_then(|(jpeg, png)| {
                let preview = gdk::Texture::from_bytes(&glib::Bytes::from_owned(png))
                    .map_err(|e| format!("Could not show the preview: {e}"))?;
                Ok(Converted {
                    jpeg,
                    preview,
                    qr: None,
                })
            });
            let r = r.map_err(|e| format!("This picture cannot be used: {e}"));
            let spoken = {
                let mut pic = w.imp().pic.borrow_mut();
                if pic.generation != generation {
                    return;
                }
                pic.busy = false;
                let spoken = match &r {
                    Ok(c) => format!(
                        "Preview ready: {} to send",
                        update::size_text(c.jpeg.len() as u64)
                    ),
                    Err(e) => e.clone(),
                };
                pic.converted = Some(r);
                spoken
            };
            super::super::announce(&w, &spoken, gtk::AccessibleAnnouncementPriority::Medium);
            w.update_picture();
        });
    }

    fn upload_picture(&self) {
        let imp = self.imp();
        if imp.op.get().is_some() || imp.card_debounce.borrow().is_some() {
            return;
        }
        let Some(jpeg) = imp.pic.borrow().ready().map(|c| c.jpeg.clone()) else {
            return;
        };
        let session = self.start_op(Op::Picture);
        self.send(Cmd::UploadPicture { session, jpeg });
    }

    /// Refresh the screen picture group from the state.
    pub(super) fn update_picture(&self) {
        let imp = self.imp();
        let pic = imp.pic.borrow();
        let op = imp.op.get();
        let live = imp.conn.borrow().as_ref().is_some_and(|c| c.is_live());

        let card = self.is_card();
        let mut description = update::PICTURE_NOTE.to_string();
        if card {
            description = format!("{description} {}", update::CONTACT_CARD_NOTE);
        }
        if op == Some(Op::Picture) {
            description = format!("{description} {}", update::PICTURE_CANCEL_EXPLAINED);
        }
        imp.picture_group.set_description(Some(&description));

        imp.picture_source_file.set_sensitive(op.is_none());
        imp.picture_source_card.set_sensitive(op.is_none());
        imp.picture_file_row.set_visible(!card);
        imp.picture_fit_row.set_visible(!card);
        for row in [
            &*imp.contact_heading_row,
            &*imp.contact_name_row,
            &*imp.contact_email_row,
            &*imp.contact_phone_row,
        ] {
            row.set_visible(card);
            row.set_sensitive(op.is_none());
        }
        imp.picture_test_note.set_visible(card);
        imp.picture_file_row
            .set_subtitle(pic.name.as_deref().unwrap_or("None chosen"));
        imp.picture_choose_button
            .set_sensitive(op.is_none() && !pic.busy);
        imp.picture_fit_row
            .set_sensitive(op.is_none() && pic.bytes.is_some());

        let ready = pic.ready();
        imp.picture_preview_row.set_visible(ready.is_some());
        if let Some(c) = ready {
            imp.picture_preview.set_paintable(Some(&c.preview));
            let mut caption = format!(
                "As the charger will show it · {} JPEG",
                update::size_text(c.jpeg.len() as u64)
            );
            if let Some(q) = c.qr {
                caption.push_str(&format!(
                    " · QR code version {}-{}, {} px per module",
                    q.version,
                    q.ec.letter(),
                    q.module
                ));
                if q.left_out > 0 {
                    caption.push_str(" · Some text is left out to keep the code large enough");
                }
            }
            imp.picture_preview_caption.set_label(&caption);
            imp.picture_preview
                .update_property(&[gtk::accessible::Property::Label(if card {
                    "Preview of the contact card as the charger will show it"
                } else {
                    "Preview of the picture as the charger will show it"
                })]);
        }

        let (title, subtitle) = match (&pic.result, &pic.converted) {
            (Some((true, m)), _) => ("Picture Uploaded", m.clone()),
            (Some((false, m)), _) => ("Picture Not Uploaded", m.clone()),
            // The card redraws as the user types: keep the last state.
            _ if pic.busy && !card => ("Charger Screen", "Preparing the picture…".into()),
            (None, None) if card => ("Charger Screen", "Preparing the card…".into()),
            (None, Some(Err(e))) => ("Charger Screen", e.clone()),
            (None, Some(Ok(_))) if !live => (
                "Charger Screen",
                "Connect to the charger to upload the picture.".into(),
            ),
            (None, Some(Ok(_))) => (
                "Charger Screen",
                "Ready to upload. It replaces the oldest of the charger's four pictures.".into(),
            ),
            (None, None) => ("Charger Screen", "Choose a picture first.".into()),
        };
        imp.picture_upload_row.set_title(title);
        imp.picture_upload_row.set_subtitle(&subtitle);
        // Not while the card waits to be redrawn: the preview is stale.
        let pending = card && imp.card_debounce.borrow().is_some();
        imp.picture_upload_button
            .set_sensitive(live && op.is_none() && !pic.busy && !pending && ready.is_some());
        imp.picture_progress_row
            .set_visible(op == Some(Op::Picture));
    }

    /// For screenshots: choose the demo's sample picture once the charger
    /// is live. True once its preview is shown.
    pub(in crate::ui) fn screenshot_picture_step(&self) -> bool {
        if !self.open_demo_charger() {
            return false;
        }
        let imp = self.imp();
        if !imp.conn.borrow().as_ref().is_some_and(|c| c.is_live()) {
            return false;
        }
        let (chosen, ready) = {
            let pic = imp.pic.borrow();
            (pic.bytes.is_some(), pic.ready().is_some())
        };
        if !chosen {
            self.set_picture(
                "Sunset.bmp".into(),
                glib::Bytes::from_owned(crate::demo::sample_picture()),
            );
        }
        ready
    }

    /// For screenshots: switch to the contact card (the demo's made-up
    /// details) once the charger is live. True once its preview is shown.
    pub(in crate::ui) fn screenshot_card_step(&self) -> bool {
        if !self.open_demo_charger() {
            return false;
        }
        let imp = self.imp();
        if !imp.conn.borrow().as_ref().is_some_and(|c| c.is_live()) || !imp.card_loaded.get() {
            return false;
        }
        if !self.is_card() {
            imp.picture_source_card.set_active(true);
        }
        let pic = imp.pic.borrow();
        !pic.busy && pic.ready().is_some_and(|c| c.qr.is_some())
    }
}

/// A progress row's parts.
struct OpWidgets {
    title: gtk::Label,
    detail: gtk::Label,
    cancel: gtk::Button,
    bar: gtk::ProgressBar,
    /// "update" or "picture", for "25% of the … sent".
    what: &'static str,
}
