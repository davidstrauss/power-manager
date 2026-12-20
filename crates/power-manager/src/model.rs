//! Non-UI logic: the charger list, the connection state machine, status →
//! view-model mapping, and brightness syncing. Everything here is unit-tested.

use prime_proto::a2687::{PortReading, Status, PORT_COUNT, PORT_NAMES};
use prime_proto::models::{Model, SupportLevel};
use prime_proto::settings::{ChargingMode, Choice, Orientation, ScreenOffTime};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

/// Which ID a charger is reached with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IdentityKind {
    /// The signed-in Anker account's ID.
    Account,
    /// Our own guest ID (the charger was paired in guest mode).
    Guest,
}

/// How far the app supports a model code (from Anker's device list or the
/// advert). An unknown or missing code is never connected to.
pub fn support_of(model: Option<&str>) -> SupportLevel {
    model
        .and_then(Model::by_code)
        .map_or(SupportLevel::DetectOnly, |m| m.support)
}

/// The marketing name of a known model code.
fn model_name(model: Option<&str>) -> Option<String> {
    model.and_then(Model::by_code).map(|m| m.name.to_string())
}

/// The model assumed for a guest-paired charger saved before the app told
/// models apart. Pairing is offered only for supported models, and the
/// versions that saved such entries spoke only the A2687 handshake.
const LEGACY_PAIRED_MODEL: &str = "A2687";

/// Normalize a Bluetooth address to `AA:BB:CC:DD:EE:FF`.
pub fn normalize_mac(s: &str) -> Option<String> {
    prime_ble::parse_address(s).map(|a| a.to_string())
}

/// The same address with its bytes reversed (some sources report it that way).
pub fn reversed_mac(mac: &str) -> Option<String> {
    let a = prime_ble::parse_address(mac)?;
    let mut b = a.0;
    b.reverse();
    Some(prime_ble::Address::new(b).to_string())
}

/// One charger from the account's device list (subset of `anker_cloud::Device`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountDevice {
    pub sn: String,
    pub model: Option<String>,
    pub name: Option<String>,
    pub firmware: Option<String>,
    pub mac: Option<String>,
}

impl From<&anker_cloud::Device> for AccountDevice {
    fn from(d: &anker_cloud::Device) -> Self {
        AccountDevice {
            sn: d.sn.clone(),
            model: d.product_code.clone(),
            name: d.name.clone(),
            firmware: d.firmware.clone(),
            mac: d.ble_mac.as_deref().and_then(normalize_mac),
        }
    }
}

/// A device seen advertising an Anker service (0xFF09 or 0x2215).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NearbyCharger {
    pub mac: String,
    /// The advertised name (the serial number on the A2687).
    pub name: Option<String>,
    /// The model code the advert identifies; `None` when it names none
    /// (most 0xFF09 devices: other Prime models, power stations).
    pub model: Option<String>,
}

/// A charger paired in guest mode, as remembered on disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedCharger {
    pub mac: String,
    pub name: Option<String>,
    /// The model code; missing in entries saved before models were told
    /// apart (see [`LEGACY_PAIRED_MODEL`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// Where a list entry came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Account,
    GuestPaired,
    /// Seen nearby, neither in the account nor paired yet.
    Nearby,
}

/// One row of the charger list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChargerEntry {
    pub source: Source,
    pub name: String,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub firmware: Option<String>,
    /// The address to connect to (the one seen nearby when known).
    pub mac: Option<String>,
    /// `None` when no scan has run.
    pub in_range: Option<bool>,
    /// From the model registry; an unknown model is `DetectOnly`.
    pub support: SupportLevel,
}

impl ChargerEntry {
    pub fn identity(&self) -> IdentityKind {
        match self.source {
            Source::Account => IdentityKind::Account,
            Source::GuestPaired | Source::Nearby => IdentityKind::Guest,
        }
    }

    /// Only a supported (tested) model is opened: the app has no read-only
    /// view for untested models, and never connects to one.
    pub fn can_open(&self) -> bool {
        self.support == SupportLevel::Supported && self.mac.is_some()
    }

    /// The row's subtitle: every fact as text (read out by screen readers).
    pub fn subtitle(&self) -> String {
        let mut parts = Vec::new();
        match &self.model {
            Some(m) => parts.push(m.clone()),
            None if self.source == Source::Nearby => parts.push("Model not recognized".into()),
            None => {}
        }
        if let Some(s) = &self.serial {
            parts.push(format!("Serial {s}"));
        }
        if let Some(f) = &self.firmware {
            parts.push(format!("Firmware {f}"));
        }
        if let Some(m) = &self.mac {
            parts.push(format!("Bluetooth {m}"));
        }
        let mut line = parts.join(" · ");
        let state = if self.support != SupportLevel::Supported {
            Some(self.support.label())
        } else if self.mac.is_none() {
            Some("No Bluetooth address known")
        } else {
            match (self.source, self.in_range) {
                (Source::Nearby, _) => Some("Nearby, not paired with this computer"),
                (_, Some(true)) => Some("In Bluetooth range"),
                (_, Some(false)) => Some("Not in Bluetooth range"),
                (_, None) => None,
            }
        };
        if let Some(s) = state {
            if !line.is_empty() {
                line.push('\n');
            }
            line.push_str(s);
        }
        line
    }
}

/// Build the list: account devices first, then guest-paired chargers, then
/// other chargers seen nearby. `nearby` is `None` when no scan has run.
pub fn merge_entries(
    account: &[AccountDevice],
    paired: &[PairedCharger],
    nearby: Option<&[NearbyCharger]>,
) -> Vec<ChargerEntry> {
    let seen: BTreeSet<&str> = nearby
        .unwrap_or(&[])
        .iter()
        .map(|n| n.mac.as_str())
        .collect();
    let mut used: BTreeSet<String> = BTreeSet::new();
    let mut out = Vec::new();
    for d in account {
        // Prefer the address as seen nearby, also matching a reversed one.
        let mac = d.mac.as_ref().map(|m| match reversed_mac(m) {
            Some(r) if !seen.contains(m.as_str()) && seen.contains(r.as_str()) => r,
            _ => m.clone(),
        });
        let in_range = nearby.map(|_| mac.as_deref().is_some_and(|m| seen.contains(m)));
        if let Some(m) = &mac {
            used.insert(m.clone());
            if let Some(r) = reversed_mac(m) {
                used.insert(r);
            }
        }
        out.push(ChargerEntry {
            source: Source::Account,
            name: d
                .name
                .clone()
                .or_else(|| model_name(d.model.as_deref()))
                .or_else(|| d.model.clone())
                .unwrap_or_else(|| d.sn.clone()),
            model: d.model.clone(),
            serial: Some(d.sn.clone()),
            firmware: d.firmware.clone(),
            mac,
            in_range,
            support: support_of(d.model.as_deref()),
        });
    }
    for p in paired {
        if !used.insert(p.mac.clone()) {
            continue;
        }
        let model = p
            .model
            .clone()
            .unwrap_or_else(|| LEGACY_PAIRED_MODEL.into());
        out.push(ChargerEntry {
            source: Source::GuestPaired,
            name: model_name(Some(&model))
                .or_else(|| p.name.clone())
                .unwrap_or_else(|| "Anker Prime charger".into()),
            support: support_of(Some(&model)),
            model: Some(model),
            serial: p.name.clone(),
            firmware: None,
            mac: Some(p.mac.clone()),
            in_range: nearby.map(|_| seen.contains(p.mac.as_str())),
        });
    }
    for n in nearby.unwrap_or(&[]) {
        if !used.insert(n.mac.clone()) {
            continue;
        }
        // An advert that names no model is never taken for a charger the
        // app supports: 0xFF09 is shared by every 8c85 model and by other
        // Anker products. Its name is shown as it is.
        let (name, serial) = match model_name(n.model.as_deref()) {
            Some(m) => (m, n.name.clone()),
            None => (
                n.name
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "Anker device".into()),
                None,
            ),
        };
        out.push(ChargerEntry {
            source: Source::Nearby,
            name,
            model: n.model.clone(),
            serial,
            firmware: None,
            mac: Some(n.mac.clone()),
            in_range: Some(true),
            support: support_of(n.model.as_deref()),
        });
    }
    out
}

/// What the app shows first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartPage {
    /// Neither signed in nor in guest mode: offer both.
    Welcome,
    Chargers,
}

pub fn start_page(signed_in: bool, guest_enabled: bool) -> StartPage {
    if signed_in || guest_enabled {
        StartPage::Chargers
    } else {
        StartPage::Welcome
    }
}

// ---------------------------------------------------------------------------
// Connection state machine

/// Why a session ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EndReason {
    /// The charger refused the ID at `00 27`.
    Refused,
    /// The charger was not found nearby.
    OutOfRange,
    /// Setup failed (Bluetooth off, connect error, handshake error ...).
    Failed(String),
    /// An established session dropped.
    Lost(String),
    /// We disconnected on purpose.
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnState {
    Idle,
    Connecting { step: Option<String> },
    Pairing,
    Live,
    Refused,
    OutOfRange,
    Failed(String),
    Disconnected(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnInput {
    Connect,
    Pair,
    Progress(String),
    Connected,
    Ended(EndReason),
}

/// What the charger page shows for a state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateView {
    pub title: String,
    pub description: String,
    pub icon: &'static str,
    pub busy: bool,
    pub can_reconnect: bool,
    pub can_pair: bool,
}

impl ConnState {
    pub fn next(&self, input: ConnInput) -> ConnState {
        use ConnInput as I;
        match (self, input) {
            (_, I::Connect) => ConnState::Connecting { step: None },
            (_, I::Pair) => ConnState::Pairing,
            (ConnState::Connecting { .. }, I::Progress(s)) => {
                ConnState::Connecting { step: Some(s) }
            }
            (ConnState::Pairing, I::Progress(_)) => ConnState::Pairing,
            (s, I::Progress(_)) => s.clone(),
            (_, I::Connected) => ConnState::Live,
            (_, I::Ended(r)) => match r {
                EndReason::Refused => ConnState::Refused,
                EndReason::OutOfRange => ConnState::OutOfRange,
                EndReason::Failed(m) => ConnState::Failed(m),
                EndReason::Lost(m) => ConnState::Disconnected(m),
                EndReason::Closed => ConnState::Idle,
            },
        }
    }

    pub fn is_live(&self) -> bool {
        *self == ConnState::Live
    }

    pub fn view(&self, identity: IdentityKind) -> StateView {
        let v = |title: &str, description: String, icon, busy, can_reconnect, can_pair| StateView {
            title: title.into(),
            description,
            icon,
            busy,
            can_reconnect,
            can_pair,
        };
        match self {
            ConnState::Idle => v(
                "Not Connected",
                "Connect to see the charger's ports and change its screen brightness.".into(),
                "network-wireless-disabled-symbolic",
                false,
                true,
                false,
            ),
            ConnState::Connecting { step } => v(
                "Connecting…",
                match step {
                    Some(s) => format!("Talking to the charger: {s}."),
                    None => "Looking for the charger nearby.".into(),
                },
                "bluetooth-symbolic",
                true,
                false,
                false,
            ),
            ConnState::Pairing => v(
                "Pairing…",
                "Binding the charger to this computer's guest ID. Keep it nearby.".into(),
                "bluetooth-symbolic",
                true,
                false,
                false,
            ),
            ConnState::Live => v(
                "Connected",
                String::new(),
                "bluetooth-active-symbolic",
                false,
                false,
                false,
            ),
            ConnState::Refused => match identity {
                IdentityKind::Account => v(
                    "Charger Belongs to Another Account",
                    "The charger only answers the Anker account it is bound to, and it refused \
                     this one. Open the Anker app on your phone, sign in with the same account \
                     as here, and add the charger there. Then reconnect."
                        .into(),
                    "dialog-password-symbolic",
                    false,
                    true,
                    false,
                ),
                IdentityKind::Guest => v(
                    "Not Paired with This Computer",
                    "The charger is bound to another ID, such as an Anker account. To use it \
                     without an account, pair it with this computer. Pairing takes it away from \
                     the Anker phone app until you reset it again."
                        .into(),
                    "dialog-password-symbolic",
                    false,
                    true,
                    true,
                ),
            },
            ConnState::OutOfRange => v(
                "Charger Not Found",
                "Make sure the charger is plugged in and nearby, and fully close the Anker app \
                 on your phone: the charger accepts only one Bluetooth connection at a time."
                    .into(),
                "bluetooth-disabled-symbolic",
                false,
                true,
                false,
            ),
            ConnState::Failed(m) => v(
                "Could Not Connect",
                m.clone(),
                "dialog-warning-symbolic",
                false,
                true,
                false,
            ),
            ConnState::Disconnected(m) => v(
                "Disconnected",
                m.clone(),
                "bluetooth-disabled-symbolic",
                false,
                true,
                false,
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// Status → view model

#[derive(Clone, Debug, PartialEq)]
pub struct PortView {
    pub name: &'static str,
    /// Group title, e.g. "Port C1" or "Port C1 · This Computer · 96% match".
    pub title: String,
    /// For the "This Computer" port: what the match rests on and when it
    /// was measured.
    pub basis: Option<String>,
    pub state: String,
    pub voltage: String,
    pub current: String,
    pub power: String,
    /// Units spelled out, for screen readers.
    pub voltage_spoken: String,
    pub current_spoken: String,
    pub power_spoken: String,
    pub active: bool,
}

/// The port a test found to be this computer's, with the evidence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThisComputer {
    pub port: usize,
    /// The test's confidence, in percent (at least the label threshold;
    /// 100 when confirmed).
    pub percent: u8,
    /// Load steps the port rose with (0 when confirmed).
    pub steps_risen: u8,
    /// When the test ran, in seconds since 1970.
    pub checked_at: u64,
    /// The switch test confirmed it: this computer went onto battery when
    /// the port was switched off.
    pub confirmed: bool,
}

const DASH: &str = "—";

fn port_view(
    i: usize,
    p: Option<&PortReading>,
    this: Option<ThisComputer>,
    now_unix: u64,
) -> PortView {
    let name = PORT_NAMES[i];
    let mine = this.filter(|t| t.port == i);
    let title = match &mine {
        Some(t) => format!("Port {name} · {}", crate::this_computer::port_label(t)),
        None => format!("Port {name}"),
    };
    let basis = mine.map(|t| crate::this_computer::port_basis(&t, now_unix));
    let v = |title: String| PortView {
        name,
        title,
        basis: basis.clone(),
        state: String::new(),
        voltage: DASH.into(),
        current: DASH.into(),
        power: DASH.into(),
        voltage_spoken: String::new(),
        current_spoken: String::new(),
        power_spoken: String::new(),
        active: false,
    };
    match p {
        None => v(title).unknown(),
        Some(p) if !p.active() => PortView {
            state: "Idle".into(),
            power: "0 W".into(),
            voltage_spoken: "none".into(),
            current_spoken: "none".into(),
            power_spoken: "0 watts".into(),
            ..v(title)
        },
        Some(p) => PortView {
            state: "Charging".into(),
            voltage: format!("{:.2} V", p.volts()),
            current: format!("{:.2} A", p.amps()),
            power: format!("{:.2} W", p.watts()),
            voltage_spoken: format!("{:.2} volts", p.volts()),
            current_spoken: format!("{:.2} amps", p.amps()),
            power_spoken: format!("{:.2} watts", p.watts()),
            active: true,
            ..v(title)
        },
    }
}

impl PortView {
    fn unknown(self) -> PortView {
        PortView {
            state: "Unknown".into(),
            voltage_spoken: "unknown".into(),
            current_spoken: "unknown".into(),
            power_spoken: "unknown".into(),
            ..self
        }
    }
}

/// A combo row's items and selection for a setting with fixed choices. A
/// value the app does not know (such as a custom charging mode) gets an extra
/// last item so the row still shows what the charger reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChoiceView {
    pub items: Vec<String>,
    /// `None` when the charger did not report the setting.
    pub selected: Option<usize>,
    /// The raw value reported.
    pub raw: Option<u8>,
}

impl ChoiceView {
    pub fn new<T: Choice>(raw: Option<u8>, other: &str) -> ChoiceView {
        let mut items: Vec<String> = T::ALL.iter().map(|c| c.label().to_string()).collect();
        let selected = raw.map(|v| match T::from_wire(v) {
            Some(c) => T::ALL.iter().position(|x| *x == c).expect("listed"),
            None => {
                items.push(format!("{other} ({v})"));
                items.len() - 1
            }
        });
        ChoiceView {
            items,
            selected,
            raw,
        }
    }

    /// The wire value of item `index`, `None` for the extra "other" item.
    pub fn wire_of<T: Choice>(index: usize) -> Option<u8> {
        T::ALL.get(index).map(|c| c.wire())
    }
}

/// The settings section of the charger page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsView {
    pub charging_mode: ChoiceView,
    pub screen_off: ChoiceView,
    pub orientation: ChoiceView,
    pub auto_rotate: Option<bool>,
    /// Output switch per port (`None`: not reported).
    pub port_on: [Option<bool>; PORT_COUNT],
}

pub fn settings_view(s: &Status) -> SettingsView {
    SettingsView {
        charging_mode: ChoiceView::new::<ChargingMode>(s.charging_mode, "Custom"),
        screen_off: ChoiceView::new::<ScreenOffTime>(s.screen_off, "Other"),
        orientation: ChoiceView::new::<Orientation>(s.orientation, "Other"),
        auto_rotate: s.auto_rotate,
        port_on: s.controls.map(|c| c.map(|c| c.on)),
    }
}

/// Switching a port off needs a confirmation when the load test matched it
/// to this computer.
pub fn port_off_needs_confirmation(port: usize, on: bool, this: Option<ThisComputer>) -> bool {
    !on && this.is_some_and(|t| t.port == port)
}

/// Text for a write the charger refused.
pub fn refused_message(setting: &str) -> String {
    let what = match setting {
        "brightness" => "the brightness",
        "port" => "the port change",
        "charging-mode" => "the charging mode",
        "screen-timeout" => "the screen-off time",
        "orientation" => "the screen orientation",
        "auto-rotate" => "the rotation setting",
        _ => "the change",
    };
    format!("The charger did not accept {what}")
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChargerView {
    pub ports: Vec<PortView>,
    pub total: String,
    pub total_spoken: String,
    pub firmware: String,
    pub brightness: Option<u8>,
    pub settings: SettingsView,
}

/// `now_unix` (seconds since 1970) dates the "This Computer" match.
pub fn charger_view(s: &Status, this: Option<ThisComputer>, now_unix: u64) -> ChargerView {
    let (total, total_spoken) = match s.total_centiwatts() {
        Some(cw) => {
            let w = f64::from(cw) / 100.0;
            (format!("{w:.2} W"), format!("{w:.2} watts"))
        }
        None => (DASH.into(), "unknown".into()),
    };
    ChargerView {
        ports: (0..PORT_NAMES.len())
            .map(|i| port_view(i, s.ports[i].as_ref(), this, now_unix))
            .collect(),
        total,
        total_spoken,
        firmware: s
            .firmware
            .map(|f| f.to_string())
            .unwrap_or_else(|| DASH.into()),
        brightness: s.brightness,
        settings: settings_view(s),
    }
}

// ---------------------------------------------------------------------------
// Write, then confirm

/// Keeps a control and the charger's reported value from fighting: while a
/// value the user chose is on its way, reports of the old value are not
/// shown; once the charger reports the new value (or a grace period passes),
/// the reported value wins again. Used for every setting.
#[derive(Debug)]
pub struct SettingSync<T> {
    reported: Option<T>,
    pending: Option<(T, Instant)>,
}

impl<T> Default for SettingSync<T> {
    fn default() -> Self {
        SettingSync {
            reported: None,
            pending: None,
        }
    }
}

/// How long a sent value is protected from stale reports.
pub const BRIGHTNESS_GRACE: Duration = Duration::from_secs(5);
/// The same for the other settings (a port or mode change can take longer).
pub const SETTING_GRACE: Duration = Duration::from_secs(6);

impl<T: Copy + PartialEq> SettingSync<T> {
    /// The user picked `v` (debounced) and it is being sent.
    pub fn sent(&mut self, v: T, now: Instant) {
        self.pending = Some((v, now));
    }

    /// The charger reported `v`. Returns the value the control should show,
    /// or `None` to leave the control alone.
    pub fn reported(&mut self, v: T, now: Instant) -> Option<T> {
        self.reported_within(v, now, BRIGHTNESS_GRACE)
    }

    /// [`SettingSync::reported`] with an explicit grace period.
    pub fn reported_within(&mut self, v: T, now: Instant, grace: Duration) -> Option<T> {
        self.reported = Some(v);
        match self.pending {
            Some((p, _)) if p == v => {
                self.pending = None;
                Some(v)
            }
            Some((_, at)) if now.duration_since(at) < grace => None,
            _ => {
                self.pending = None;
                Some(v)
            }
        }
    }

    pub fn last_reported(&self) -> Option<T> {
        self.reported
    }

    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub fn reset(&mut self) {
        *self = SettingSync::default();
    }
}

/// The syncs of every setting control on the charger page.
#[derive(Debug, Default)]
pub struct Syncs {
    pub brightness: SettingSync<u8>,
    pub charging_mode: SettingSync<u8>,
    pub screen_off: SettingSync<u8>,
    pub orientation: SettingSync<u8>,
    pub auto_rotate: SettingSync<bool>,
    pub ports: [SettingSync<bool>; PORT_COUNT],
}

impl Syncs {
    pub fn reset(&mut self) {
        *self = Syncs::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prime_proto::a2687::FirmwareVersion;

    fn dev(model: &str, mac: Option<&str>) -> AccountDevice {
        AccountDevice {
            sn: format!("SN{model}"),
            model: Some(model.into()),
            name: Some(format!("My {model}")),
            firmware: Some("v1.6.1.0".into()),
            mac: mac.and_then(normalize_mac),
        }
    }

    #[test]
    fn macs() {
        assert_eq!(
            normalize_mac("a1b2c3d4e5f6").as_deref(),
            Some("A1:B2:C3:D4:E5:F6")
        );
        assert_eq!(
            reversed_mac("A1:B2:C3:D4:E5:F6").as_deref(),
            Some("F6:E5:D4:C3:B2:A1")
        );
        assert_eq!(normalize_mac("nope"), None);
    }

    #[test]
    fn list_merging() {
        let account = vec![
            dev("A2687", Some("A1B2C3D4E5F6")),
            dev("A1340", Some("111111111111")),
            dev("A2687", None),
        ];
        let paired = vec![
            PairedCharger {
                mac: "22:22:22:22:22:22".into(),
                name: Some("AQLDJW1".into()),
                model: None,
            },
            // also in the account: shown once, as an account charger
            PairedCharger {
                mac: "A1:B2:C3:D4:E5:F6".into(),
                name: None,
                model: Some("A2687".into()),
            },
        ];
        let nearby = vec![
            NearbyCharger {
                mac: "A1:B2:C3:D4:E5:F6".into(),
                name: Some("AQLDJW0".into()),
                model: Some("A2687".into()),
            },
            NearbyCharger {
                mac: "33:33:33:33:33:33".into(),
                name: Some("AQLDJW3".into()),
                model: Some("A2687".into()),
            },
        ];
        let e = merge_entries(&account, &paired, Some(&nearby));
        assert_eq!(e.len(), 5);
        assert_eq!(e[0].source, Source::Account);
        assert_eq!(e[0].in_range, Some(true));
        assert!(e[0].can_open());
        assert!(e[0].subtitle().contains("In Bluetooth range"));
        assert!(e[0].subtitle().contains("Firmware v1.6.1.0"));
        assert_eq!(e[1].support, SupportLevel::DetectOnly);
        assert!(!e[1].can_open(), "the A1340 is untested");
        assert!(e[1].subtitle().contains("Not supported yet"));
        assert!(!e[2].can_open(), "no MAC");
        assert_eq!(e[3].source, Source::GuestPaired);
        assert_eq!(e[3].in_range, Some(false));
        assert_eq!(e[3].identity(), IdentityKind::Guest);
        assert_eq!(e[3].model.as_deref(), Some("A2687"), "legacy entry");
        assert!(e[3].can_open());
        assert_eq!(e[4].source, Source::Nearby);
        assert_eq!(e[4].name, "Anker Prime Charger (160W)");
        assert_eq!(e[4].serial.as_deref(), Some("AQLDJW3"));
        assert!(e[4].subtitle().contains("not paired"));
        assert!(e[4].can_open());
        // without a scan, range is unknown
        let e = merge_entries(&account, &[], None);
        assert_eq!(e[0].in_range, None);
        assert!(!e[0].subtitle().contains("range"));
    }

    #[test]
    fn reversed_cloud_mac_matches_scan() {
        let account = vec![dev("A2687", Some("A1B2C3D4E5F6"))];
        let nearby = vec![NearbyCharger {
            mac: "F6:E5:D4:C3:B2:A1".into(),
            name: None,
            model: None,
        }];
        let e = merge_entries(&account, &[], Some(&nearby));
        assert_eq!(e.len(), 1, "the reversed address is the same charger");
        assert_eq!(e[0].mac.as_deref(), Some("F6:E5:D4:C3:B2:A1"));
        assert_eq!(e[0].in_range, Some(true));
        assert!(e[0].can_open(), "the account names the model");
    }

    /// Other models are listed with their name and model, and never opened.
    #[test]
    fn other_models_are_listed_not_opened() {
        let near = |mac: &str, name: Option<&str>, model: Option<&str>| NearbyCharger {
            mac: mac.into(),
            name: name.map(String::from),
            model: model.map(String::from),
        };
        let nearby = vec![
            near("44:44:44:44:44:44", None, Some("A1340")),
            near("55:55:55:55:55:55", Some("Charging"), None),
            near("66:66:66:66:66:66", None, None),
        ];
        let account = vec![
            dev("A2345", Some("777777777777")),
            dev("A91B2", Some("888888888888")),
            dev("A120J", Some("999999999999")),
            dev("A1722", Some("AAAAAAAAAAAA")),
        ];
        let e = merge_entries(&account, &[], Some(&nearby));
        assert_eq!(e.len(), 7);
        for x in &e {
            assert_eq!(x.support, SupportLevel::DetectOnly, "{x:?}");
            assert!(!x.can_open(), "{x:?}");
            assert!(x.subtitle().contains("Not supported yet"), "{x:?}");
        }
        // account names win; a model without one gets its marketing name
        let unnamed = AccountDevice {
            name: None,
            ..dev("A2345", None)
        };
        let e2 = merge_entries(&[unnamed], &[], None);
        assert_eq!(e2[0].name, "Anker Prime Charger (250W)");
        assert_eq!(e2[0].model.as_deref(), Some("A2345"));
        // an unknown account model is shown by its code
        let odd = AccountDevice {
            name: None,
            ..dev("A1722", None)
        };
        assert_eq!(merge_entries(&[odd], &[], None)[0].name, "A1722");
        // nearby: the A1340 by its advert; others by the name they advertise
        assert_eq!(e[4].name, "Anker Prime Power Bank (27,650mAh, 250W)");
        assert_eq!(e[4].model.as_deref(), Some("A1340"));
        assert_eq!(e[5].name, "Charging");
        assert_eq!(e[5].serial, None);
        assert!(e[5].subtitle().starts_with("Model not recognized"));
        assert_eq!(e[6].name, "Anker device");
        // a paired entry that names another model is not opened either
        let paired = [PairedCharger {
            mac: "12:12:12:12:12:12".into(),
            name: None,
            model: Some("A2345".into()),
        }];
        let p = merge_entries(&[], &paired, None);
        assert!(!p[0].can_open());
        assert_eq!(support_of(None), SupportLevel::DetectOnly);
        assert_eq!(support_of(Some("a2687")), SupportLevel::Supported);
    }

    #[test]
    fn start_pages() {
        assert_eq!(start_page(false, false), StartPage::Welcome);
        assert_eq!(start_page(true, false), StartPage::Chargers);
        assert_eq!(start_page(false, true), StartPage::Chargers);
        assert_eq!(start_page(true, true), StartPage::Chargers);
    }

    #[test]
    fn connection_flow() {
        let s = ConnState::Idle.next(ConnInput::Connect);
        assert_eq!(s, ConnState::Connecting { step: None });
        let s = s.next(ConnInput::Progress("key exchange".into()));
        assert!(s
            .view(IdentityKind::Account)
            .description
            .contains("key exchange"));
        assert!(s.view(IdentityKind::Account).busy);
        let s = s.next(ConnInput::Connected);
        assert!(s.is_live());
        // progress does not knock a live session back
        assert!(s.next(ConnInput::Progress("x".into())).is_live());
        let lost = s.next(ConnInput::Ended(EndReason::Lost("no data".into())));
        assert_eq!(lost, ConnState::Disconnected("no data".into()));
        assert!(lost.view(IdentityKind::Account).can_reconnect);
        let s = lost.next(ConnInput::Connect);
        assert_eq!(s.next(ConnInput::Ended(EndReason::Closed)), ConnState::Idle);
    }

    #[test]
    fn refusal_depends_on_identity() {
        let r = ConnState::Connecting { step: None }.next(ConnInput::Ended(EndReason::Refused));
        assert_eq!(r, ConnState::Refused);
        let a = r.view(IdentityKind::Account);
        assert!(a.description.contains("Anker app"));
        assert!(!a.can_pair);
        let g = r.view(IdentityKind::Guest);
        assert!(g.can_pair);
        assert!(g.description.contains("pair"));
        let p = r.next(ConnInput::Pair);
        assert_eq!(p, ConnState::Pairing);
        assert_eq!(p.next(ConnInput::Progress("x".into())), ConnState::Pairing);
        assert!(ConnState::Connecting { step: None }
            .next(ConnInput::Ended(EndReason::OutOfRange))
            .view(IdentityKind::Guest)
            .description
            .contains("Anker app"));
    }

    fn status() -> Status {
        Status {
            firmware: Some(FirmwareVersion(1610)),
            brightness: Some(80),
            ports: [
                Some(PortReading {
                    mode: 1,
                    millivolts: 20112,
                    milliamps: 3917,
                    centiwatts: 7863,
                }),
                Some(PortReading::default()),
                None,
            ],
            ..Status::default()
        }
    }

    #[test]
    fn settings_mapping() {
        use prime_proto::a2687::PortControl;
        let empty = settings_view(&Status::default());
        assert_eq!(empty.charging_mode.selected, None);
        assert_eq!(empty.charging_mode.items, ["Intelligent", "Standard"]);
        assert_eq!(empty.port_on, [None, None, None]);
        assert_eq!(empty.auto_rotate, None);

        let mut s = status();
        s.charging_mode = Some(1);
        s.screen_off = Some(4);
        s.orientation = Some(2);
        s.auto_rotate = Some(false);
        s.controls = [
            Some(PortControl {
                on: true,
                ..PortControl::default()
            }),
            Some(PortControl::default()),
            None,
        ];
        let v = charger_view(&s, None, 0).settings;
        assert_eq!(v.charging_mode.selected, Some(1));
        assert_eq!(v.screen_off.selected, Some(4));
        assert_eq!(v.screen_off.items[4], "12 hours");
        assert_eq!(v.screen_off.items.len(), 5);
        assert_eq!(v.orientation.selected, Some(2));
        assert_eq!(v.orientation.items[2], "Upside Down");
        assert_eq!(v.auto_rotate, Some(false));
        assert_eq!(v.port_on, [Some(true), Some(false), None]);

        // a custom mode is shown as an extra item, which writes nothing
        s.charging_mode = Some(4);
        let v = settings_view(&s);
        assert_eq!(v.charging_mode.items.len(), 3);
        assert_eq!(v.charging_mode.items[2], "Custom (4)");
        assert_eq!(v.charging_mode.selected, Some(2));
        assert_eq!(ChoiceView::wire_of::<ChargingMode>(1), Some(1));
        assert_eq!(ChoiceView::wire_of::<ChargingMode>(2), None);
        assert_eq!(ChoiceView::wire_of::<ScreenOffTime>(2), Some(2));
        assert_eq!(ChoiceView::wire_of::<Orientation>(3), Some(3));
    }

    #[test]
    fn this_computer_port_needs_confirmation() {
        let this = Some(ThisComputer {
            port: 1,
            percent: 90,
            steps_risen: 3,
            checked_at: 0,
            confirmed: false,
        });
        assert!(port_off_needs_confirmation(1, false, this));
        assert!(!port_off_needs_confirmation(1, true, this), "on is safe");
        assert!(!port_off_needs_confirmation(0, false, this));
        assert!(!port_off_needs_confirmation(1, false, None));
        assert!(refused_message("port").contains("port change"));
        assert!(refused_message("brightness").ends_with("the brightness"));
    }

    #[test]
    fn setting_sync_generic() {
        let t0 = Instant::now();
        let mut s = SettingSync::<bool>::default();
        assert_eq!(s.reported_within(true, t0, SETTING_GRACE), Some(true));
        s.sent(false, t0);
        assert_eq!(
            s.reported_within(true, t0 + Duration::from_secs(5), SETTING_GRACE),
            None
        );
        assert_eq!(
            s.reported_within(true, t0 + Duration::from_secs(7), SETTING_GRACE),
            Some(true),
            "the charger ignored the write"
        );
        let mut all = Syncs::default();
        all.ports[2].sent(true, t0);
        assert!(all.ports[2].is_pending());
        all.reset();
        assert!(!all.ports[2].is_pending());
    }

    #[test]
    fn status_mapping() {
        let v = charger_view(&status(), None, 0);
        assert_eq!(v.firmware, "v1.6.1.0");
        assert_eq!(v.total, "78.63 W");
        assert_eq!(v.total_spoken, "78.63 watts");
        assert_eq!(v.brightness, Some(80));
        let c1 = &v.ports[0];
        assert_eq!(c1.title, "Port C1");
        assert_eq!(c1.state, "Charging");
        assert_eq!(c1.voltage, "20.11 V");
        assert_eq!(c1.current, "3.92 A");
        assert_eq!(c1.power, "78.63 W");
        assert_eq!(c1.voltage_spoken, "20.11 volts");
        assert!(c1.active);
        assert_eq!(v.ports[1].state, "Idle");
        assert_eq!(v.ports[1].power, "0 W");
        assert_eq!(v.ports[2].state, "Unknown");
        assert_eq!(c1.basis, None);
        let empty = charger_view(&Status::default(), None, 0);
        assert_eq!(empty.total, "—");
        assert_eq!(empty.firmware, "—");
    }

    #[test]
    fn this_computer_titles() {
        let v = charger_view(
            &status(),
            Some(ThisComputer {
                port: 0,
                percent: 96,
                steps_risen: 3,
                checked_at: 1000,
                confirmed: false,
            }),
            1150,
        );
        assert_eq!(v.ports[0].title, "Port C1 · This Computer · 96% match");
        assert_eq!(
            v.ports[0].basis.as_deref(),
            Some("Rose with all 3 load steps; checked 2 min ago.")
        );
        assert_eq!(v.ports[1].title, "Port C2");
        assert_eq!(v.ports[1].basis, None);
    }

    #[test]
    fn brightness_sync() {
        let t0 = Instant::now();
        let mut b = SettingSync::<u8>::default();
        assert_eq!(b.reported(80, t0), Some(80));
        b.sent(40, t0);
        assert!(b.is_pending());
        // a stale push with the old value does not yank the control back
        assert_eq!(b.reported(80, t0 + Duration::from_secs(1)), None);
        // the charger confirms
        assert_eq!(b.reported(40, t0 + Duration::from_secs(2)), Some(40));
        assert!(!b.is_pending());
        // the charger ignores a write: after the grace period its value wins
        b.sent(10, t0);
        assert_eq!(b.reported(40, t0 + Duration::from_secs(1)), None);
        assert_eq!(
            b.reported(40, t0 + BRIGHTNESS_GRACE + Duration::from_secs(1)),
            Some(40)
        );
        assert_eq!(b.last_reported(), Some(40));
        b.reset();
        assert_eq!(b.last_reported(), None);
    }
}
