//! Airplane Wi-Fi for travel mode (roadmap item 2): the built-in list of
//! in-flight network names, matching, and what to do about the networks
//! NetworkManager reports. Pure logic; [`crate::wifi`] reads the networks.
//!
//! * Connected to an `auto = true` network (or one the user marked):
//!   travel mode turns on, and turns off again on leaving that network.
//! * An airplane network only in range, or connected to an `auto = false`
//!   one: travel mode is offered, once per network per day.

use serde::Deserialize;
use std::collections::BTreeMap;

/// One entry of `data/airplane-ssids.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Entry {
    pub name: String,
    pub airline: String,
    /// Connecting turns travel mode on; otherwise it is only offered.
    pub auto: bool,
}

#[derive(Deserialize)]
struct ListFile {
    ssid: Vec<Entry>,
}

const BUILTIN: &str = include_str!("../data/airplane-ssids.toml");

/// The built-in list.
pub fn builtin() -> Vec<Entry> {
    toml::from_str::<ListFile>(BUILTIN)
        .expect("the built-in SSID list parses")
        .ssid
}

/// A network name for matching: lower case, letters and digits only, so
/// "United_Wi-Fi", "United Wi-Fi" and "unitedwifi" are the same.
pub fn normalize(ssid: &str) -> String {
    ssid.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// How a network matched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Built in with `auto = true`.
    Auto,
    /// Built in with `auto = false`: only ever offered.
    OfferOnly,
    /// Marked by the user ("Mark this network as an airplane"): automatic.
    Marked,
}

impl Kind {
    pub fn automatic(self) -> bool {
        matches!(self, Kind::Auto | Kind::Marked)
    }
}

/// The built-in list plus the networks the user marked.
#[derive(Clone, Debug)]
pub struct Matcher {
    entries: BTreeMap<String, Kind>,
}

impl Matcher {
    pub fn new(builtin: &[Entry], marked: &[String]) -> Matcher {
        let mut entries = BTreeMap::new();
        for e in builtin {
            let kind = if e.auto { Kind::Auto } else { Kind::OfferOnly };
            entries.insert(normalize(&e.name), kind);
        }
        for m in marked {
            let n = normalize(m);
            // A user's mark makes a generic name automatic too.
            if !n.is_empty() && entries.get(&n) != Some(&Kind::Auto) {
                entries.insert(n, Kind::Marked);
            }
        }
        Matcher { entries }
    }

    pub fn find(&self, ssid: &str) -> Option<Kind> {
        let n = normalize(ssid);
        if n.is_empty() {
            return None;
        }
        self.entries.get(&n).copied()
    }
}

/// What NetworkManager reports.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WifiScan {
    /// The network this computer is connected to.
    pub connected: Option<String>,
    /// Networks in range (the connected one may be among them).
    pub visible: Vec<String>,
}

/// What to do about the networks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Advice {
    Nothing,
    /// Connected to an automatic airplane network.
    Enable(String),
    /// An airplane network is in range, or connected but not automatic.
    Offer(String),
}

pub fn advise(m: &Matcher, scan: &WifiScan) -> Advice {
    if let Some(c) = &scan.connected {
        match m.find(c) {
            Some(k) if k.automatic() => return Advice::Enable(c.clone()),
            Some(_) => return Advice::Offer(c.clone()),
            None => {}
        }
    }
    match scan.visible.iter().find(|v| m.find(v).is_some()) {
        Some(v) => Advice::Offer(v.clone()),
        None => Advice::Nothing,
    }
}

/// What the backend should do after a scan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WifiAction {
    /// Turn travel mode on because of this network.
    EnableAuto(String),
    /// The network that turned it on is gone: turn it off again.
    DisableAuto(String),
    /// Offer travel mode for this network (record it with [`offered`]).
    Offer(String),
}

/// Scans in a row without the network before travel mode turns off again,
/// so a brief Wi-Fi drop on board does not end it.
pub const AWAY_SCANS: u32 = 2;

/// Follows the Wi-Fi across scans.
#[derive(Debug, Default)]
pub struct Watch {
    /// A network whose automatic travel mode the user turned off; it is not
    /// turned on again until this computer leaves that network.
    dismissed: Option<String>,
    away: u32,
}

impl Watch {
    /// The user turned off travel mode that `ssid` had turned on.
    pub fn dismiss(&mut self, ssid: &str) {
        self.dismissed = Some(normalize(ssid));
    }

    /// `auto_ssid`: the network that turned travel mode on, if it did.
    /// `offers`: when each network was last offered (see [`offered`]).
    pub fn on_scan(
        &mut self,
        m: &Matcher,
        scan: &WifiScan,
        travel_on: bool,
        auto_ssid: Option<&str>,
        offers: &BTreeMap<String, u32>,
        today: u32,
    ) -> Vec<WifiAction> {
        let connected = scan.connected.as_deref().map(normalize);
        if self.dismissed.is_some() && self.dismissed != connected {
            self.dismissed = None;
        }
        let mut out = Vec::new();
        let mut travel_on = travel_on;
        if let Some(a) = auto_ssid {
            if connected.as_deref() == Some(normalize(a).as_str()) {
                self.away = 0;
            } else {
                self.away += 1;
                if self.away >= AWAY_SCANS {
                    self.away = 0;
                    out.push(WifiAction::DisableAuto(a.to_string()));
                    travel_on = false;
                }
            }
        }
        match advise(m, scan) {
            Advice::Enable(s)
                if !travel_on && self.dismissed.as_deref() != Some(&normalize(&s)) =>
            {
                out.push(WifiAction::EnableAuto(s));
            }
            Advice::Offer(s) if !travel_on && offers.get(&normalize(&s)) != Some(&today) => {
                out.push(WifiAction::Offer(s));
            }
            _ => {}
        }
        out
    }
}

/// The "Airplane Network" switch for the Wi-Fi this computer is on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkRow {
    pub active: bool,
    /// Built-in automatic entries cannot be unmarked.
    pub sensitive: bool,
    pub subtitle: String,
}

pub fn mark_row(ssid: &str, kind: Option<Kind>) -> MarkRow {
    let (active, sensitive, subtitle) = match kind {
        Some(Kind::Auto) => (
            true,
            false,
            format!(
                "“{ssid}” is a known in-flight network: connecting to it turns travel mode on."
            ),
        ),
        Some(Kind::Marked) => (
            true,
            true,
            format!("You marked “{ssid}”: connecting to it turns travel mode on."),
        ),
        Some(Kind::OfferOnly) => (
            false,
            true,
            format!(
                "“{ssid}” is a common in-flight name, so travel mode is only offered. Switch \
                 on to turn travel mode on whenever this computer connects to it."
            ),
        ),
        None => (
            false,
            true,
            format!(
                "“{ssid}” is the Wi-Fi this computer is on. If it is an airplane's, switch on \
                 to turn travel mode on whenever this computer connects to it."
            ),
        ),
    };
    MarkRow {
        active,
        sensitive,
        subtitle,
    }
}

/// Record that `ssid` was offered `today`, dropping older records.
pub fn offered(offers: &mut BTreeMap<String, u32>, ssid: &str, today: u32) {
    offers.retain(|_, d| *d >= today);
    offers.insert(normalize(ssid), today);
}

/// Days since 1970 (UTC), for "once per day".
pub fn day(unix_secs: u64) -> u32 {
    (unix_secs / 86_400) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(connected: Option<&str>, visible: &[&str]) -> WifiScan {
        WifiScan {
            connected: connected.map(String::from),
            visible: visible.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn matcher() -> Matcher {
        Matcher::new(&builtin(), &[])
    }

    #[test]
    fn builtin_list_parses() {
        let l = builtin();
        assert_eq!(l.len(), 21);
        assert!(l.iter().filter(|e| e.auto).count() >= 15);
        let p = l.iter().find(|e| e.name == "Panasonic").unwrap();
        assert!(!p.auto, "generic names only ever offer");
        assert!(l.iter().all(|e| !e.airline.is_empty()));
        // No two entries collide once normalized.
        let mut names: Vec<String> = l.iter().map(|e| normalize(&e.name)).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), l.len());
    }

    #[test]
    fn matching_ignores_case_spaces_and_punctuation() {
        let m = matcher();
        for s in ["United_Wi-Fi", "United Wi-Fi", "UNITEDWIFI", "united.wifi"] {
            assert_eq!(m.find(s), Some(Kind::Auto), "{s}");
        }
        assert_eq!(m.find("deltawifi.com"), Some(Kind::Auto));
        assert_eq!(m.find("Free WiFi at Alaskawifi.com"), Some(Kind::Auto));
        assert_eq!(m.find("gogo"), Some(Kind::OfferOnly));
        assert_eq!(m.find("GogoInflight"), Some(Kind::Auto));
        assert_eq!(m.find("Gogo Inflight 2"), None, "whole names only");
        assert_eq!(m.find("HomeNet"), None);
        assert_eq!(m.find("--"), None);
        assert_eq!(normalize("BA WiFi"), "bawifi");
    }

    #[test]
    fn marked_networks_are_automatic() {
        let m = Matcher::new(
            &builtin(),
            &["Condor WiFi".into(), "Panasonic".into(), "".into()],
        );
        assert_eq!(m.find("condor-wifi"), Some(Kind::Marked));
        assert_eq!(m.find("PANASONIC"), Some(Kind::Marked));
        assert!(Kind::Marked.automatic() && !Kind::OfferOnly.automatic());
        assert_eq!(m.find("FlyNet"), Some(Kind::Auto));
    }

    #[test]
    fn advice() {
        let m = matcher();
        assert_eq!(
            advise(&m, &scan(Some("DeltaWiFi"), &[])),
            Advice::Enable("DeltaWiFi".into())
        );
        assert_eq!(
            advise(&m, &scan(Some("Viasat"), &["DeltaWiFi"])),
            Advice::Offer("Viasat".into()),
            "connected to a generic name: offer, even with another in range"
        );
        assert_eq!(
            advise(&m, &scan(Some("Home"), &["Home", "United_Wi-Fi"])),
            Advice::Offer("United_Wi-Fi".into()),
            "only in range: offer"
        );
        assert_eq!(
            advise(&m, &scan(None, &["Panasonic"])),
            Advice::Offer("Panasonic".into())
        );
        assert_eq!(advise(&m, &scan(Some("Home"), &["Cafe"])), Advice::Nothing);
        assert_eq!(advise(&m, &WifiScan::default()), Advice::Nothing);
    }

    #[test]
    fn connecting_turns_travel_mode_on_and_leaving_turns_it_off() {
        let m = matcher();
        let mut w = Watch::default();
        let none = BTreeMap::new();
        let on_board = scan(Some("United_Wi-Fi"), &["United_Wi-Fi"]);
        assert_eq!(
            w.on_scan(&m, &on_board, false, None, &none, 1),
            vec![WifiAction::EnableAuto("United_Wi-Fi".into())]
        );
        // Already on: nothing more.
        assert!(w
            .on_scan(&m, &on_board, true, Some("United_Wi-Fi"), &none, 1)
            .is_empty());
        // One scan without it (a drop on board) is not enough ...
        let landed = scan(Some("Home"), &[]);
        assert!(w
            .on_scan(&m, &landed, true, Some("United_Wi-Fi"), &none, 1)
            .is_empty());
        // ... back again resets the count ...
        assert!(w
            .on_scan(&m, &on_board, true, Some("United_Wi-Fi"), &none, 1)
            .is_empty());
        assert!(w
            .on_scan(&m, &landed, true, Some("United_Wi-Fi"), &none, 1)
            .is_empty());
        // ... two in a row turn it off.
        assert_eq!(
            w.on_scan(&m, &landed, true, Some("United_Wi-Fi"), &none, 1),
            vec![WifiAction::DisableAuto("United_Wi-Fi".into())]
        );
    }

    #[test]
    fn a_manual_travel_mode_is_left_alone() {
        let m = matcher();
        let mut w = Watch::default();
        let none = BTreeMap::new();
        for _ in 0..3 {
            assert!(w
                .on_scan(&m, &scan(Some("Home"), &[]), true, None, &none, 1)
                .is_empty());
        }
    }

    #[test]
    fn undo_holds_until_the_network_is_left() {
        let m = matcher();
        let mut w = Watch::default();
        let none = BTreeMap::new();
        let on_board = scan(Some("FlyNet"), &[]);
        w.dismiss("FlyNet");
        assert!(w.on_scan(&m, &on_board, false, None, &none, 1).is_empty());
        assert!(w.on_scan(&m, &on_board, false, None, &none, 1).is_empty());
        // Left and came back (the next flight): automatic again.
        assert!(w
            .on_scan(&m, &scan(None, &[]), false, None, &none, 1)
            .is_empty());
        assert_eq!(
            w.on_scan(&m, &on_board, false, None, &none, 2),
            vec![WifiAction::EnableAuto("FlyNet".into())]
        );
    }

    #[test]
    fn offers_once_per_network_per_day() {
        let m = matcher();
        let mut w = Watch::default();
        let mut offers = BTreeMap::new();
        let nearby = scan(Some("Home"), &["BA WiFi"]);
        assert_eq!(
            w.on_scan(&m, &nearby, false, None, &offers, 10),
            vec![WifiAction::Offer("BA WiFi".into())]
        );
        offered(&mut offers, "BA WiFi", 10);
        assert!(w.on_scan(&m, &nearby, false, None, &offers, 10).is_empty());
        // Another network the same day is offered.
        let other = scan(None, &["SIA-Connect"]);
        assert_eq!(
            w.on_scan(&m, &other, false, None, &offers, 10),
            vec![WifiAction::Offer("SIA-Connect".into())]
        );
        // The next day, again; old records are dropped.
        assert_eq!(w.on_scan(&m, &nearby, false, None, &offers, 11).len(), 1);
        offered(&mut offers, "BA WiFi", 11);
        assert_eq!(offers.len(), 1);
        // Not while travel mode is on.
        assert!(w.on_scan(&m, &other, true, None, &offers, 11).is_empty());
        assert_eq!(day(86_400 * 3 + 5), 3);
    }

    #[test]
    fn mark_rows() {
        let r = mark_row("DeltaWiFi", Some(Kind::Auto));
        assert!(r.active && !r.sensitive);
        assert!(r.subtitle.contains("known in-flight network"));
        let r = mark_row("Home", None);
        assert!(!r.active && r.sensitive);
        assert!(r.subtitle.starts_with("“Home” is the Wi-Fi"));
        assert!(mark_row("Gogo", Some(Kind::OfferOnly))
            .subtitle
            .contains("only offered"));
        assert!(mark_row("Condor", Some(Kind::Marked)).active);
    }
}
