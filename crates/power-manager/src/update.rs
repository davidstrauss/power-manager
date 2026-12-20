//! Firmware updates and screen pictures in the app: the parts of the flows
//! that need no Bluetooth, network or GTK (what an offer is, the time left,
//! the texts), so they can be tested.
//!
//! **Both are experimental: neither has run on a real charger yet.** The
//! checks and the transfer itself are prime-ctl's ([`prime_update`]); the
//! backend opens a session with the operation's own allowlist only for the
//! transfer the user confirmed.

use anker_cloud::{FirmwareImage, OtaUpdate};
use prime_proto::ota::ImageKind;
use prime_update::firmware::{classify, compare_versions};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::time::Duration;

/// The operations that take the charger over for a while.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Firmware,
}

/// Where an operation stands, for the progress rows.
#[derive(Clone, Debug, PartialEq)]
pub enum OpEvent {
    Progress {
        op: Op,
        /// The stage, e.g. "Sending the update".
        title: String,
        /// 0..=1, `None` while the stage has no measure.
        fraction: Option<f64>,
        left: Option<Duration>,
    },
    /// Done: what happened, as a sentence, and whether it worked.
    Finished { op: Op, ok: bool, message: String },
}

/// An update Anker offers for a charger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    pub version: String,
    /// All the images together, as downloaded.
    pub size: Option<u64>,
    pub notes: Option<String>,
}

/// The downloaded update, checked against the charger.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Readiness {
    /// Why it cannot be installed; empty when it can.
    pub problems: Vec<String>,
}

/// Firmware events that belong to no session.
#[derive(Clone, Debug, PartialEq)]
pub enum FirmwareEvent {
    /// The answer to "Check for Updates": an offer, none, or why not.
    Checked(Result<Option<Offer>, String>),
    Downloading {
        received: u64,
        total: Option<u64>,
    },
    Downloaded(Result<Readiness, String>),
}

/// The images to download: those with a URL, each once, in answer order.
pub fn downloads(updates: &[OtaUpdate]) -> Vec<FirmwareImage> {
    let mut seen = HashSet::new();
    updates
        .iter()
        .flat_map(|u| u.downloadable())
        .filter(|i| seen.insert(i.url.clone().unwrap_or_default()))
        .cloned()
        .collect()
}

/// The image whose version the offer names: the MCU image, else the whole
/// package (which the flash takes as the MCU image when it is alone).
fn main_image(images: &[FirmwareImage]) -> Option<&FirmwareImage> {
    images
        .iter()
        .find(|i| i.source != "lastPackage" && classify(&i.component) == Some(ImageKind::Mcu))
        .or_else(|| images.iter().find(|i| i.source == "lastPackage"))
}

/// What Anker's answer offers over `installed` (e.g. "v1.6.1.0"): `None`
/// when nothing newer can be downloaded.
pub fn offer_of(updates: &[OtaUpdate], installed: &str) -> Option<Offer> {
    let images = downloads(updates);
    let main = main_image(&images)?;
    let version = main.version.clone()?;
    if compare_versions(&version, installed) != Some(Ordering::Greater) {
        return None;
    }
    let sizes: Option<Vec<u64>> = images.iter().map(|i| i.size).collect();
    let notes = updates
        .iter()
        .filter_map(|u| u.change_log.clone())
        .chain(images.iter().filter_map(|i| i.change_log.clone()))
        .map(|n| n.trim().to_string())
        .find(|n| !n.is_empty());
    Some(Offer {
        version,
        size: sizes.map(|s| s.iter().sum()),
        notes,
    })
}

/// The version the cloud is asked about: "v1.6.1.0" → "1.6.1.0".
pub fn cloud_version(installed: &str) -> String {
    installed.trim().trim_start_matches(['v', 'V']).to_string()
}

/// "1.2 MB", "340 kB".
pub fn size_text(bytes: u64) -> String {
    if bytes >= 1_000_000 {
        format!("{:.1} MB", bytes as f64 / 1e6)
    } else {
        format!("{} kB", bytes.div_ceil(1000))
    }
}

/// The time left in a transfer: from the pace so far once a little has
/// been acknowledged, else from the plan.
pub fn time_left(elapsed: Duration, acked: u16, total: u16, planned: Duration) -> Duration {
    if total == 0 {
        return Duration::ZERO;
    }
    if acked > 0 && u32::from(acked) * 50 >= u32::from(total) {
        let per = elapsed.as_secs_f64() / f64::from(acked);
        Duration::from_secs_f64(per * f64::from(total - acked.min(total)))
    } else {
        planned.saturating_sub(elapsed)
    }
}

/// "About 3 minutes left", "Less than a minute left".
pub fn left_text(left: Duration) -> String {
    let s = left.as_secs();
    if s < 60 {
        "Less than a minute left".into()
    } else {
        let m = s.div_ceil(60);
        format!("About {m} minute{} left", if m == 1 { "" } else { "s" })
    }
}

/// Which quarter of the way a transfer is (0–4), to announce each one.
pub fn quarter(fraction: f64) -> u8 {
    (fraction.clamp(0.0, 1.0) * 4.0).floor() as u8
}

/// Why there is no update check without an account.
pub const GUEST_CHECK: &str = "Sign in to check for updates. Anker's servers give no useful \
                               answer to the app's guest mode.";

/// The confirmation dialog's text.
pub const INSTALL_WARNING: &str = "EXPERIMENTAL: installing firmware from this app has never \
been tested on a real charger. The transfer follows an unverified description of the \
protocol. If the charger accepts a bad or incomplete image it could stop working for good, \
and Anker's warranty may not cover that.\n\nKeep the charger plugged into the wall the whole \
time, and keep Power Manager open and this computer close by until it is done. Unplug the \
devices on the charger and close the Anker app on your phone.";

/// What Cancel does, in the group's description.
pub const CANCEL_EXPLAINED: &str = "Cancel stops sending at once. No abort command is known, \
so the charger is left to time out; it should keep its current firmware, but that is \
unverified too.";

/// After a transfer stopped part way.
pub const AFTER_STOP: &str = "Nothing more was sent. The charger should time out and keep \
its current firmware (unverified). Leave it plugged in for a few minutes; if it does not come \
back, unplug it for 10 seconds.";

#[cfg(test)]
mod tests {
    use super::*;

    fn image(component: &str, source: &str, version: &str, url: &str) -> FirmwareImage {
        FirmwareImage {
            component: component.into(),
            source: source.into(),
            version: Some(version.into()),
            url: Some(url.into()),
            size: Some(500_000),
            md5: Some("00".repeat(16)),
            need_update: Some(true),
            forced: None,
            change_log: None,
            current_version: None,
        }
    }

    fn update(images: Vec<FirmwareImage>, notes: Option<&str>) -> OtaUpdate {
        OtaUpdate {
            device_sn: Some("SN".into()),
            need_update: Some(true),
            current_version: None,
            change_log: notes.map(str::to_string),
            images,
        }
    }

    #[test]
    fn an_offer_names_the_mcu_version_and_the_whole_size() {
        let u = update(
            vec![
                image("A2687", "lastPackage", "v1.8.0.0", "https://x/all"),
                image("A2687_mcu", "children[0]", "v1.7.0.0", "https://x/mcu"),
                image(
                    "A2687_module",
                    "children[1]",
                    "v0.0.6.0",
                    "https://x/module",
                ),
            ],
            Some("  Fixes.  "),
        );
        // The same answer twice (single and batch) counts once.
        let o = offer_of(&[u.clone(), u], "v1.6.1.0").unwrap();
        assert_eq!(o.version, "v1.7.0.0");
        assert_eq!(o.size, Some(1_500_000));
        assert_eq!(o.notes.as_deref(), Some("Fixes."));
    }

    #[test]
    fn nothing_newer_is_no_offer() {
        let u = update(
            vec![image("A2687_mcu", "children[0]", "v1.6.1.0", "https://x")],
            None,
        );
        assert_eq!(offer_of(std::slice::from_ref(&u), "v1.6.1.0"), None);
        assert_eq!(offer_of(&[u], "v1.7.0.0"), None);
        assert_eq!(offer_of(&[update(vec![], None)], "v1.6.1.0"), None);
        let alone = update(
            vec![image("A2687", "lastPackage", "v1.7.0.0", "https://x")],
            None,
        );
        assert_eq!(offer_of(&[alone], "v1.6.1.0").unwrap().version, "v1.7.0.0");
    }

    #[test]
    fn time_left_follows_the_pace() {
        let plan = Duration::from_secs(200);
        assert_eq!(
            time_left(Duration::from_secs(5), 0, 1000, plan).as_secs(),
            195
        );
        assert_eq!(
            time_left(Duration::from_secs(50), 250, 1000, plan).as_secs(),
            150
        );
        assert_eq!(time_left(Duration::ZERO, 0, 0, plan), Duration::ZERO);
        assert_eq!(
            left_text(Duration::from_secs(30)),
            "Less than a minute left"
        );
        assert_eq!(left_text(Duration::from_secs(61)), "About 2 minutes left");
        assert_eq!(left_text(Duration::from_secs(60)), "About 1 minute left");
        assert_eq!(quarter(0.49), 1);
        assert_eq!(quarter(1.0), 4);
        assert_eq!(size_text(1_234_567), "1.2 MB");
        assert_eq!(size_text(23_001), "24 kB");
        assert_eq!(cloud_version("v1.6.1.0"), "1.6.1.0");
    }
}
