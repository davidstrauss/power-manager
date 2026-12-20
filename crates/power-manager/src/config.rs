//! The application ID and display name, in one place.
//!
//! The Flatpak manifest, desktop file, AppStream metainfo, and icon under
//! `flatpak/` carry the same ID in their file names and contents; rename them
//! together with this constant.

pub const APP_ID: &str = "net.davidstrauss.PowerManager";
pub const APP_NAME: &str = "Power Manager";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Directory name under the XDG config dir.
pub const CONFIG_DIR_NAME: &str = "power-manager";
