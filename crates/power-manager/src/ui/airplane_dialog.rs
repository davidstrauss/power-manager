//! The airplane network editor: the built-in in-flight network names, each
//! of which can be switched off, and the user's own names, which can be
//! added, edited, and removed. Every change goes out through `on_change`;
//! the window passes the saved lists back with [`AirplaneDialog::update`].

use crate::airplane::{self, Entry, NameProblem, UserEntry, UserLists};
use adw::prelude::*;
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

struct Inner {
    dialog: adw::PreferencesDialog,
    user_group: adw::PreferencesGroup,
    user_rows: RefCell<Vec<gtk::Widget>>,
    builtin_rows: Vec<(Entry, adw::SwitchRow)>,
    lists: RefCell<UserLists>,
    /// Set while the code (not the user) changes a switch.
    updating: Cell<bool>,
    on_change: Box<dyn Fn(UserLists)>,
}

#[derive(Clone)]
pub struct AirplaneDialog(Rc<Inner>);

impl AirplaneDialog {
    pub fn new(lists: UserLists, on_change: impl Fn(UserLists) + 'static) -> Self {
        let dialog = adw::PreferencesDialog::builder()
            .title("Airplane Networks")
            .content_width(560)
            .content_height(720)
            .search_enabled(false)
            .build();
        let page = adw::PreferencesPage::new();

        // What "automatic" and "offer" mean, and that being connected and
        // only seeing a network in range are treated differently.
        let how_group = adw::PreferencesGroup::builder()
            .title("How Airplane Networks Work")
            .description(
                "Automatic: when this computer connects to the network, travel mode turns on, \
                 with Undo. When the network is only in range, not connected, travel mode is \
                 offered instead.\n\
                 Offer only: travel mode is offered, never turned on, whether this computer is \
                 connected to the network or only sees it in range.\n\
                 Offers come at most once per network per day. Travel mode that an automatic \
                 network turned on ends when this computer leaves that network.",
            )
            .build();
        page.add(&how_group);

        let user_group = adw::PreferencesGroup::builder()
            .title("Your Networks")
            .description(
                "Wi-Fi names you add count as airplane networks. Matching ignores case, \
                 spaces, and punctuation, and your entry wins over a built-in name.",
            )
            .build();
        let add = gtk::Button::builder()
            .child(
                &adw::ButtonContent::builder()
                    .icon_name("list-add-symbolic")
                    .label("_Add")
                    .use_underline(true)
                    .build(),
            )
            .valign(gtk::Align::Center)
            .tooltip_text("Add a network")
            .build();
        add.add_css_class("flat");
        add.update_property(&[gtk::accessible::Property::Label("Add a network")]);
        user_group.set_header_suffix(Some(&add));
        page.add(&user_group);

        let builtin_group = adw::PreferencesGroup::builder()
            .title("Built-In Networks")
            .description(
                "Known in-flight Wi-Fi names. Switch one off if it is not an airplane's where \
                 you travel. Generic names, which ground networks may also use, are offer only.",
            )
            .build();
        let mut builtin_rows = Vec::new();
        for e in airplane::builtin() {
            let row = adw::SwitchRow::builder()
                .title(e.name.as_str())
                .subtitle(format!("{} · {}", e.airline, airplane::behavior(e.auto)))
                .subtitle_lines(0)
                .use_markup(false)
                .active(lists.builtin_enabled(&e.name))
                .build();
            builtin_group.add(&row);
            builtin_rows.push((e, row));
        }
        page.add(&builtin_group);
        dialog.add(&page);

        let this = AirplaneDialog(Rc::new(Inner {
            dialog,
            user_group,
            user_rows: RefCell::new(Vec::new()),
            builtin_rows,
            lists: RefCell::new(lists),
            updating: Cell::new(false),
            on_change: Box::new(on_change),
        }));

        for (e, row) in &this.0.builtin_rows {
            let weak = Rc::downgrade(&this.0);
            let name = e.name.clone();
            row.connect_active_notify(move |row| {
                let Some(inner) = weak.upgrade() else { return };
                if inner.updating.get() {
                    return;
                }
                let d = AirplaneDialog(inner);
                d.change(|l| l.set_builtin_enabled(&name, row.is_active()));
            });
        }
        let weak = Rc::downgrade(&this.0);
        add.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                AirplaneDialog(inner).edit(None);
            }
        });
        this.rebuild_user_rows();
        this
    }

    pub fn dialog(&self) -> &adw::PreferencesDialog {
        &self.0.dialog
    }

    /// The saved lists, after a change from here or elsewhere (the
    /// "Airplane Network" switch).
    pub fn update(&self, lists: &UserLists) {
        if *self.0.lists.borrow() == *lists {
            return;
        }
        self.0.lists.replace(lists.clone());
        self.0.updating.set(true);
        for (e, row) in &self.0.builtin_rows {
            row.set_active(lists.builtin_enabled(&e.name));
        }
        self.0.updating.set(false);
        self.rebuild_user_rows();
    }

    fn change(&self, f: impl FnOnce(&mut UserLists)) {
        let lists = {
            let mut l = self.0.lists.borrow_mut();
            f(&mut l);
            l.clone()
        };
        (self.0.on_change)(lists);
    }

    fn rebuild_user_rows(&self) {
        let inner = &self.0;
        for r in inner.user_rows.take() {
            inner.user_group.remove(&r);
        }
        let entries = inner.lists.borrow().entries.clone();
        let mut rows = Vec::new();
        if entries.is_empty() {
            let row = adw::ActionRow::builder()
                .title("No Networks of Your Own")
                .subtitle(
                    "Add an airplane's Wi-Fi name, or switch on “Airplane Network” on the \
                     charger page while connected to it.",
                )
                .subtitle_lines(0)
                .build();
            rows.push(row.upcast());
        }
        for e in entries {
            rows.push(self.user_row(&e).upcast());
        }
        for r in &rows {
            inner.user_group.add(r);
        }
        inner.user_rows.replace(rows);
    }

    fn user_row(&self, e: &UserEntry) -> adw::ActionRow {
        let row = adw::ActionRow::builder()
            .title(e.name.as_str())
            .subtitle(airplane::behavior(e.auto))
            .use_markup(false)
            .activatable(true)
            .build();
        let edit = icon_button(
            "document-edit-symbolic",
            "Edit",
            &format!("Edit “{}”", e.name),
        );
        let remove = icon_button(
            "user-trash-symbolic",
            "Remove",
            &format!("Remove “{}”", e.name),
        );
        row.add_suffix(&edit);
        row.add_suffix(&remove);

        let name = e.name.clone();
        let weak = Rc::downgrade(&self.0);
        let open = move || {
            if let Some(inner) = weak.upgrade() {
                AirplaneDialog(inner).edit(Some(&name));
            }
        };
        let open = Rc::new(open);
        let o = open.clone();
        row.connect_activated(move |_| o());
        edit.connect_clicked(move |_| open());

        let name = e.name.clone();
        let weak = Rc::downgrade(&self.0);
        remove.connect_clicked(move |_| {
            let Some(inner) = weak.upgrade() else { return };
            let d = AirplaneDialog(inner);
            d.change(|l| l.remove(&name));
            d.rebuild_user_rows();
            d.0.dialog.add_toast(
                adw::Toast::builder()
                    .title(glib::markup_escape_text(&format!("Removed “{name}”")))
                    .build(),
            );
        });
        row
    }

    /// Add a network (`editing` is `None`) or edit the one named `editing`.
    fn edit(&self, editing: Option<&str>) {
        let current = editing.and_then(|n| self.0.lists.borrow().find(n).cloned());
        let (heading, save) = match &current {
            Some(_) => ("Edit Airplane Network", "_Save"),
            None => ("Add Airplane Network", "_Add"),
        };
        let hint = "Matching ignores case, spaces, and punctuation.";
        let d = adw::AlertDialog::new(Some(heading), Some(hint));
        let name_row = adw::EntryRow::builder()
            .title("Network Name")
            .activates_default(true)
            .text(current.as_ref().map(|c| c.name.as_str()).unwrap_or(""))
            .build();
        let auto_row = adw::SwitchRow::builder()
            .title("Automatic")
            .subtitle(
                "On: connecting turns travel mode on. Off: it is only offered. Either way, \
                 seeing the network in range only offers it.",
            )
            .subtitle_lines(0)
            .active(current.as_ref().is_none_or(|c| c.auto))
            .build();
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        list.add_css_class("boxed-list");
        list.append(&name_row);
        list.append(&auto_row);
        d.set_extra_child(Some(&list));
        d.add_responses(&[("cancel", "_Cancel"), ("save", save)]);
        d.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        d.set_default_response(Some("save"));
        d.set_close_response("cancel");

        let editing_name = current.as_ref().map(|c| c.name.clone());
        let check = {
            let weak = Rc::downgrade(&self.0);
            let editing_name = editing_name.clone();
            // Weak: the dialog owns the entry that owns this.
            let d = d.downgrade();
            move |text: &str| {
                let (Some(inner), Some(d)) = (weak.upgrade(), d.upgrade()) else {
                    return;
                };
                let r = inner
                    .lists
                    .borrow()
                    .check_name(text, editing_name.as_deref());
                d.set_response_enabled("save", r.is_ok());
                d.set_body(&match r {
                    Err(p @ NameProblem::Duplicate(_)) => p.message(),
                    _ => hint.to_string(),
                });
            }
        };
        check(&name_row.text());
        name_row.connect_changed(move |row| check(&row.text()));

        let weak = Rc::downgrade(&self.0);
        let (name_row, auto_row) = (name_row.downgrade(), auto_row.downgrade());
        d.connect_response(Some("save"), move |_, _| {
            let (Some(inner), Some(name_row), Some(auto_row)) =
                (weak.upgrade(), name_row.upgrade(), auto_row.upgrade())
            else {
                return;
            };
            let this = AirplaneDialog(inner);
            let entry = UserEntry {
                name: name_row.text().to_string(),
                auto: auto_row.is_active(),
            };
            let ok = this
                .0
                .lists
                .borrow()
                .check_name(&entry.name, editing_name.as_deref());
            if ok.is_ok() {
                this.change(|l| {
                    let _ = l.save(editing_name.as_deref(), entry);
                });
                this.rebuild_user_rows();
            }
        });
        d.present(Some(&self.0.dialog));
    }
}

fn icon_button(icon: &str, tooltip: &str, label: &str) -> gtk::Button {
    let b = gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .valign(gtk::Align::Center)
        .build();
    b.add_css_class("flat");
    b.update_property(&[gtk::accessible::Property::Label(label)]);
    b
}
