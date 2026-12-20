//! GTK widgets. All state changes go through the backend's command channel.

mod airplane_dialog;
mod history_chart;
mod load_test_chart;
mod port_group;
mod screenshot;
mod sign_in;
mod window;

pub use window::Window;

use gtk::prelude::*;

/// Announce `message` to screen readers.
///
/// GTK 4.24 calls the accessibility context's announce hook without checking
/// that it has one. The AT-SPI context does; the fallback context GTK uses
/// when no accessibility bus is reachable (a headless or Broadway display,
/// or a sandbox without the bus) does not, and announcing there crashes the
/// app. With no bus there is no screen reader to hear it, so skip it.
fn announce(
    widget: &impl IsA<gtk::Accessible>,
    message: &str,
    priority: gtk::AccessibleAnnouncementPriority,
) {
    use gtk::glib::translate::{from_glib_full, ToGlibPtr};
    // With GTK_A11Y=none there is no context at all, which the binding's
    // `at_context()` does not allow for.
    let context: Option<gtk::ATContext> = unsafe {
        from_glib_full(gtk::ffi::gtk_accessible_get_at_context(
            widget.as_ref().to_glib_none().0,
        ))
    };
    if context.is_some_and(|c| c.type_().name() == "GtkAtSpiContext") {
        widget.announce(message, priority);
    }
}
