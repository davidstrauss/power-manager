//! The charger page's firmware group: check, download, the confirmation and
//! the transfer's progress. **Experimental**: the update has not run on a
//! real charger yet; every lock of `prime-ctl ota` holds here too (see
//! [`crate::backend::FIRMWARE_ALLOWLIST`]).

use super::Window;
use crate::backend::Cmd;
use crate::update::{self, FirmwareEvent, Offer, Op, OpEvent, Readiness};
use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::glib;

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
        imp.fw.borrow_mut().result = None;
        self.hide_load_test();
        imp.charger_page.set_can_pop(false);
        if let Some(app) = self.application() {
            let cookie = app.inhibit(
                Some(self),
                gtk::ApplicationInhibitFlags::SUSPEND | gtk::ApplicationInhibitFlags::LOGOUT,
                Some("Updating the charger's firmware"),
            );
            imp.inhibit.set(Some(cookie));
        }
        imp.firmware_cancel_button.set_sensitive(true);
        self.show_op_progress("Starting", Some(0.0), None);
        let session = self.next_session();
        self.update_charger_page();
        session
    }

    fn show_op_progress(
        &self,
        title: &str,
        fraction: Option<f64>,
        left: Option<std::time::Duration>,
    ) {
        let imp = self.imp();
        if *imp.op_title.borrow() != title {
            imp.op_title.replace(title.to_string());
            if title != "Starting" {
                super::super::announce(self, title, gtk::AccessibleAnnouncementPriority::Medium);
            }
        }
        if !imp.firmware_cancel_button.is_sensitive() {
            // Cancelling: keep saying so until it ends.
            return;
        }
        imp.firmware_progress_title.set_label(title);
        let detail = match (fraction, left) {
            (Some(f), Some(l)) => format!("{}% · {}", (f * 100.0).round(), update::left_text(l)),
            (Some(f), None) => format!("{}%", (f * 100.0).round()),
            (None, Some(l)) => update::left_text(l),
            (None, None) => "Keep the charger plugged in and this window open".into(),
        };
        imp.firmware_progress_detail.set_label(&detail);
        match fraction {
            Some(f) => {
                imp.firmware_bar.set_fraction(f);
                let q = update::quarter(f);
                if q > imp.op_quarter.get() && q < 4 {
                    imp.op_quarter.set(q);
                    super::super::announce(
                        self,
                        &format!("{}% of the update sent", u32::from(q) * 25),
                        gtk::AccessibleAnnouncementPriority::Low,
                    );
                }
            }
            None => imp.firmware_bar.pulse(),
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
            OpEvent::Finished { ok, message, .. } => {
                imp.op.set(None);
                imp.charger_page.set_can_pop(true);
                if let (Some(app), Some(cookie)) = (self.application(), imp.inhibit.take()) {
                    app.uninhibit(cookie);
                }
                {
                    let mut fw = imp.fw.borrow_mut();
                    if ok {
                        // The offer is installed; a new check starts afresh.
                        *fw = FirmwareUi::default();
                    }
                    fw.result = Some((ok, message.clone()));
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
        if self.imp().op.get().is_none() {
            return false;
        }
        self.toast("Wait until the firmware update is finished, or cancel it first.");
        true
    }
}
