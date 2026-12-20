//! One port's card: output switch, state, voltage, current, and power.

use crate::model::PortView;
use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::glib;

mod imp {
    use super::*;

    #[derive(Debug, Default, gtk::CompositeTemplate)]
    #[template(file = "port_group.ui")]
    pub struct PortGroup {
        #[template_child]
        pub output_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub state_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub voltage_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub current_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub power_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub check_button: TemplateChild<gtk::Button>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PortGroup {
        const NAME: &'static str = "PmPortGroup";
        type Type = super::PortGroup;
        type ParentType = adw::PreferencesGroup;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for PortGroup {}
    impl WidgetImpl for PortGroup {}
    impl PreferencesGroupImpl for PortGroup {}
}

glib::wrapper! {
    pub struct PortGroup(ObjectSubclass<imp::PortGroup>)
        @extends adw::PreferencesGroup, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

fn set(row: &adw::ActionRow, shown: &str, spoken: &str) {
    row.set_subtitle(shown);
    row.update_property(&[gtk::accessible::Property::Description(spoken)]);
}

impl PortGroup {
    pub fn set_view(&self, v: &PortView) {
        let imp = self.imp();
        self.set_title(&v.title);
        // The "This Computer" match: what it rests on and when it was
        // measured, with a button to measure again.
        self.set_description(v.basis.as_deref());
        imp.check_button.set_visible(v.basis.is_some());
        // Three groups each have an "Output" switch: name the port for
        // screen readers.
        imp.output_row.update_property(&[
            gtk::accessible::Property::Label(&format!("Port {} output", v.name)),
            gtk::accessible::Property::Description(&format!(
                "Switches power on port {} on or off",
                v.name
            )),
        ]);
        set(&imp.state_row, &v.state, &v.state);
        set(&imp.voltage_row, &v.voltage, &v.voltage_spoken);
        set(&imp.current_row, &v.current, &v.current_spoken);
        set(&imp.power_row, &v.power, &v.power_spoken);
    }

    /// The output on/off switch.
    pub fn output_row(&self) -> adw::SwitchRow {
        self.imp().output_row.get()
    }
}
