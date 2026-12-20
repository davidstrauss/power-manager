//! Non-UI logic: the charger list, the connection state machine, status →
//! view-model mapping and brightness syncing. Everything here is unit-tested.

use prime_proto::a2687::{PortReading, Status, PORT_NAMES};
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

/// Models this version can talk to.
pub fn is_supported_model(model: Option<&str>) -> bool {
    matches!(model, Some("A2687") | Some("A120J"))
}

/// Normalise a Bluetooth address to `AA:BB:CC:DD:EE:FF`.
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

/// A charger seen advertising service 0xFF09.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NearbyCharger {
    pub mac: String,
    /// The advertised name (the serial number on the A2687).
    pub name: Option<String>,
}

/// A charger paired in guest mode, as remembered on disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedCharger {
    pub mac: String,
    pub name: Option<String>,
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
    pub supported: bool,
}

impl ChargerEntry {
    pub fn identity(&self) -> IdentityKind {
        match self.source {
            Source::Account => IdentityKind::Account,
            Source::GuestPaired | Source::Nearby => IdentityKind::Guest,
        }
    }

    pub fn can_open(&self) -> bool {
        self.supported && self.mac.is_some()
    }

    /// The row's subtitle: every fact as text (read out by screen readers).
    pub fn subtitle(&self) -> String {
        let mut parts = Vec::new();
        if let Some(m) = &self.model {
            parts.push(m.clone());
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
        let state = if !self.supported {
            Some("Not supported yet")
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
                .or_else(|| d.model.clone())
                .unwrap_or_else(|| d.sn.clone()),
            model: d.model.clone(),
            serial: Some(d.sn.clone()),
            firmware: d.firmware.clone(),
            mac,
            in_range,
            supported: is_supported_model(d.model.as_deref()),
        });
    }
    for p in paired {
        if !used.insert(p.mac.clone()) {
            continue;
        }
        out.push(ChargerEntry {
            source: Source::GuestPaired,
            name: p
                .name
                .clone()
                .unwrap_or_else(|| "Anker Prime charger".into()),
            model: None,
            serial: p.name.clone(),
            firmware: None,
            mac: Some(p.mac.clone()),
            in_range: nearby.map(|_| seen.contains(p.mac.as_str())),
            supported: true,
        });
    }
    for n in nearby.unwrap_or(&[]) {
        if !used.insert(n.mac.clone()) {
            continue;
        }
        out.push(ChargerEntry {
            source: Source::Nearby,
            name: n
                .name
                .clone()
                .unwrap_or_else(|| "Anker Prime charger".into()),
            model: None,
            serial: n.name.clone(),
            firmware: None,
            mac: Some(n.mac.clone()),
            in_range: Some(true),
            supported: true,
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
                    "Not Paired With This Computer",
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
    /// Group title, e.g. "Port C1" or "Port C1 (This Computer)".
    pub title: String,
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

/// Which port powers this computer, and how sure we are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThisComputer {
    pub port: usize,
    pub confirmed: bool,
}

const DASH: &str = "—";

fn port_view(i: usize, p: Option<&PortReading>, this: Option<ThisComputer>) -> PortView {
    let name = PORT_NAMES[i];
    let title = match this {
        Some(t) if t.port == i && t.confirmed => format!("Port {name} (This Computer)"),
        Some(t) if t.port == i => format!("Port {name} (Probably This Computer)"),
        _ => format!("Port {name}"),
    };
    match p {
        None => PortView {
            name,
            title,
            state: "Unknown".into(),
            voltage: DASH.into(),
            current: DASH.into(),
            power: DASH.into(),
            voltage_spoken: "unknown".into(),
            current_spoken: "unknown".into(),
            power_spoken: "unknown".into(),
            active: false,
        },
        Some(p) if !p.active() => PortView {
            name,
            title,
            state: "Idle".into(),
            voltage: DASH.into(),
            current: DASH.into(),
            power: "0 W".into(),
            voltage_spoken: "none".into(),
            current_spoken: "none".into(),
            power_spoken: "0 watts".into(),
            active: false,
        },
        Some(p) => PortView {
            name,
            title,
            state: "Charging".into(),
            voltage: format!("{:.2} V", p.volts()),
            current: format!("{:.2} A", p.amps()),
            power: format!("{:.2} W", p.watts()),
            voltage_spoken: format!("{:.2} volts", p.volts()),
            current_spoken: format!("{:.2} amps", p.amps()),
            power_spoken: format!("{:.2} watts", p.watts()),
            active: true,
        },
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChargerView {
    pub ports: Vec<PortView>,
    pub total: String,
    pub total_spoken: String,
    pub firmware: String,
    pub brightness: Option<u8>,
}

pub fn charger_view(s: &Status, this: Option<ThisComputer>) -> ChargerView {
    let (total, total_spoken) = match s.total_centiwatts() {
        Some(cw) => {
            let w = f64::from(cw) / 100.0;
            (format!("{w:.2} W"), format!("{w:.2} watts"))
        }
        None => (DASH.into(), "unknown".into()),
    };
    ChargerView {
        ports: (0..PORT_NAMES.len())
            .map(|i| port_view(i, s.ports[i].as_ref(), this))
            .collect(),
        total,
        total_spoken,
        firmware: s
            .firmware
            .map(|f| f.to_string())
            .unwrap_or_else(|| DASH.into()),
        brightness: s.brightness,
    }
}

// ---------------------------------------------------------------------------
// Brightness

/// Keeps the brightness control and the charger's reported value from
/// fighting: while a value the user chose is on its way, reports of the old
/// value are not shown; once the charger reports the new value (or a grace
/// period passes), the reported value wins again.
#[derive(Debug, Default)]
pub struct BrightnessSync {
    reported: Option<u8>,
    pending: Option<(u8, Instant)>,
}

/// How long a sent value is protected from stale reports.
pub const BRIGHTNESS_GRACE: Duration = Duration::from_secs(5);

impl BrightnessSync {
    /// The user picked `v` (debounced) and it is being sent.
    pub fn sent(&mut self, v: u8, now: Instant) {
        self.pending = Some((v, now));
    }

    /// The charger reported `v`. Returns the value the control should show,
    /// or `None` to leave the control alone.
    pub fn reported(&mut self, v: u8, now: Instant) -> Option<u8> {
        self.reported = Some(v);
        match self.pending {
            Some((p, _)) if p == v => {
                self.pending = None;
                Some(v)
            }
            Some((_, at)) if now.duration_since(at) < BRIGHTNESS_GRACE => None,
            _ => {
                self.pending = None;
                Some(v)
            }
        }
    }

    pub fn last_reported(&self) -> Option<u8> {
        self.reported
    }

    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub fn reset(&mut self) {
        *self = BrightnessSync::default();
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
            },
            // also in the account: shown once, as an account charger
            PairedCharger {
                mac: "A1:B2:C3:D4:E5:F6".into(),
                name: None,
            },
        ];
        let nearby = vec![
            NearbyCharger {
                mac: "A1:B2:C3:D4:E5:F6".into(),
                name: Some("AQLDJW0".into()),
            },
            NearbyCharger {
                mac: "33:33:33:33:33:33".into(),
                name: Some("AQLDJW3".into()),
            },
        ];
        let e = merge_entries(&account, &paired, Some(&nearby));
        assert_eq!(e.len(), 5);
        assert_eq!(e[0].source, Source::Account);
        assert_eq!(e[0].in_range, Some(true));
        assert!(e[0].can_open());
        assert!(e[0].subtitle().contains("In Bluetooth range"));
        assert!(e[0].subtitle().contains("Firmware v1.6.1.0"));
        assert!(!e[1].supported);
        assert!(e[1].subtitle().contains("Not supported yet"));
        assert!(!e[2].can_open(), "no MAC");
        assert_eq!(e[3].source, Source::GuestPaired);
        assert_eq!(e[3].in_range, Some(false));
        assert_eq!(e[3].identity(), IdentityKind::Guest);
        assert_eq!(e[4].source, Source::Nearby);
        assert!(e[4].subtitle().contains("not paired"));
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
        }];
        let e = merge_entries(&account, &[], Some(&nearby));
        assert_eq!(e.len(), 1, "the reversed address is the same charger");
        assert_eq!(e[0].mac.as_deref(), Some("F6:E5:D4:C3:B2:A1"));
        assert_eq!(e[0].in_range, Some(true));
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
            device_time: None,
        }
    }

    #[test]
    fn status_mapping() {
        let v = charger_view(&status(), None);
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
        let empty = charger_view(&Status::default(), None);
        assert_eq!(empty.total, "—");
        assert_eq!(empty.firmware, "—");
    }

    #[test]
    fn this_computer_titles() {
        let v = charger_view(
            &status(),
            Some(ThisComputer {
                port: 0,
                confirmed: false,
            }),
        );
        assert_eq!(v.ports[0].title, "Port C1 (Probably This Computer)");
        assert_eq!(v.ports[1].title, "Port C2");
        let v = charger_view(
            &status(),
            Some(ThisComputer {
                port: 0,
                confirmed: true,
            }),
        );
        assert_eq!(v.ports[0].title, "Port C1 (This Computer)");
    }

    #[test]
    fn brightness_sync() {
        let t0 = Instant::now();
        let mut b = BrightnessSync::default();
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
