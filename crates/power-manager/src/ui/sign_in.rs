//! The sign-in dialog: email, password, and region. The window owns the
//! request; the dialog only collects input and shows progress and errors.

use adw::prelude::*;
use adw::subclass::prelude::*;
use anker_cloud::Region;
use gtk::glib;
use std::cell::RefCell;

type Submit = Box<dyn Fn(String, String, Region)>;

mod imp {
    use super::*;

    #[derive(Default, gtk::CompositeTemplate)]
    #[template(file = "sign_in.ui")]
    pub struct SignInDialog {
        #[template_child]
        pub email_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub password_row: TemplateChild<adw::PasswordEntryRow>,
        #[template_child]
        pub region_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub error_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub sign_in_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub spinner: TemplateChild<adw::Spinner>,
        pub submit: RefCell<Option<Submit>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SignInDialog {
        const NAME: &'static str = "PmSignInDialog";
        type Type = super::SignInDialog;
        type ParentType = adw::Dialog;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for SignInDialog {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            let update = glib::clone!(
                #[weak]
                obj,
                move || obj.update_sensitivity()
            );
            let u = update.clone();
            self.email_row.connect_changed(move |_| u());
            self.password_row.connect_changed(move |_| update());
            self.sign_in_button.connect_clicked(glib::clone!(
                #[weak]
                obj,
                move |_| obj.submit()
            ));
        }
    }

    impl WidgetImpl for SignInDialog {}
    impl AdwDialogImpl for SignInDialog {}
}

glib::wrapper! {
    pub struct SignInDialog(ObjectSubclass<imp::SignInDialog>)
        @extends adw::Dialog, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::ShortcutManager;
}

/// Region choices, in the order of the combo row's model.
const REGIONS: [Region; 2] = [Region::Com, Region::Eu];

impl SignInDialog {
    pub fn new(submit: impl Fn(String, String, Region) + 'static) -> Self {
        let d: Self = glib::Object::new();
        d.imp().submit.replace(Some(Box::new(submit)));
        d
    }

    fn busy(&self) -> bool {
        self.imp().spinner.is_visible()
    }

    fn ready(&self) -> bool {
        let imp = self.imp();
        imp.email_row.text().contains('@') && !imp.password_row.text().is_empty()
    }

    fn update_sensitivity(&self) {
        self.imp()
            .sign_in_button
            .set_sensitive(self.ready() && !self.busy());
    }

    fn submit(&self) {
        if !self.ready() || self.busy() {
            return;
        }
        let imp = self.imp();
        let region = REGIONS
            .get(imp.region_row.selected() as usize)
            .copied()
            .unwrap_or(Region::Com);
        self.set_busy(true);
        imp.error_label.set_visible(false);
        if let Some(f) = imp.submit.borrow().as_ref() {
            f(
                imp.email_row.text().trim().to_string(),
                imp.password_row.text().to_string(),
                region,
            );
        }
    }

    pub fn set_busy(&self, busy: bool) {
        let imp = self.imp();
        imp.spinner.set_visible(busy);
        imp.email_row.set_sensitive(!busy);
        imp.password_row.set_sensitive(!busy);
        imp.region_row.set_sensitive(!busy);
        self.update_sensitivity();
    }

    pub fn show_error(&self, msg: &str) {
        let imp = self.imp();
        self.set_busy(false);
        imp.error_label.set_label(msg);
        imp.error_label.set_visible(true);
        super::announce(
            &*imp.error_label,
            msg,
            gtk::AccessibleAnnouncementPriority::High,
        );
        imp.password_row.grab_focus();
    }
}
