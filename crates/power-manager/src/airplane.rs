//! Airplane Wi-Fi for travel mode (roadmap item 2): the built-in list of
//! in-flight network names, matching, and what to do about the networks
//! NetworkManager reports. Pure logic; [`crate::wifi`] reads the networks.
//!
//! * Connected to an `auto = true` network (or one the user added as
//!   automatic, in the airplane network editor or with the mark switch):
//!   travel mode turns on, and turns off again on leaving that network.
//! * An airplane network only in range, or connected to an `auto = false`
//!   one: travel mode is offered, once per network per day.

use serde::{Deserialize, Serialize};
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
    /// The user's own entry, automatic (also what the "Airplane Network"
    /// switch adds).
    Marked,
    /// The user's own entry, offer-only.
    UserOffer,
}

impl Kind {
    pub fn automatic(self) -> bool {
        matches!(self, Kind::Auto | Kind::Marked)
    }
}

/// A network the user added in the airplane network editor, or marked
/// with the "Airplane Network" switch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserEntry {
    /// As the user typed it; matching normalizes it.
    pub name: String,
    /// Connecting turns travel mode on; otherwise it is only offered.
    #[serde(default = "yes")]
    pub auto: bool,
}

fn yes() -> bool {
    true
}

/// The user's side of the list: their own entries and the built-in names
/// they switched off (normalized). Kept in `state.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserLists {
    pub entries: Vec<UserEntry>,
    pub disabled: Vec<String>,
}

/// Why an entry cannot be saved, for the editor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NameProblem {
    /// No letters or digits, so it would match nothing.
    Empty,
    /// Another of the user's entries has the same name once normalized.
    Duplicate(String),
}

impl NameProblem {
    pub fn message(&self) -> String {
        match self {
            NameProblem::Empty => "Type the network's name.".into(),
            NameProblem::Duplicate(other) => {
                format!("“{other}” is already in your list. Matching ignores case, spaces and punctuation.")
            }
        }
    }
}

impl UserLists {
    /// The user entry matching `name`, if any.
    pub fn find(&self, name: &str) -> Option<&UserEntry> {
        let n = normalize(name);
        self.entries.iter().find(|e| normalize(&e.name) == n)
    }

    /// Whether a name can be saved as a user entry, replacing the entry
    /// named `editing` (when editing rather than adding).
    pub fn check_name(&self, name: &str, editing: Option<&str>) -> Result<(), NameProblem> {
        let n = normalize(name);
        if n.is_empty() {
            return Err(NameProblem::Empty);
        }
        let editing = editing.map(normalize);
        match self
            .entries
            .iter()
            .find(|e| normalize(&e.name) == n && Some(normalize(&e.name)) != editing)
        {
            Some(other) => Err(NameProblem::Duplicate(other.name.clone())),
            None => Ok(()),
        }
    }

    /// Add `entry`, or replace the entry named `editing` with it, keeping
    /// its place in the list.
    pub fn save(&mut self, editing: Option<&str>, entry: UserEntry) -> Result<(), NameProblem> {
        self.check_name(&entry.name, editing)?;
        let entry = UserEntry {
            name: entry.name.trim().to_string(),
            auto: entry.auto,
        };
        let at = editing.and_then(|old| {
            let o = normalize(old);
            self.entries.iter().position(|e| normalize(&e.name) == o)
        });
        match at {
            Some(i) => self.entries[i] = entry,
            None => self.entries.push(entry),
        }
        Ok(())
    }

    pub fn remove(&mut self, name: &str) {
        let n = normalize(name);
        self.entries.retain(|e| normalize(&e.name) != n);
    }

    /// The "Airplane Network" switch: on adds an automatic entry (or makes
    /// an existing one automatic), off removes the user's entry.
    pub fn mark(&mut self, ssid: &str, on: bool) {
        if !on {
            self.remove(ssid);
            return;
        }
        let n = normalize(ssid);
        if n.is_empty() {
            return;
        }
        match self.entries.iter_mut().find(|e| normalize(&e.name) == n) {
            Some(e) => e.auto = true,
            None => self.entries.push(UserEntry {
                name: ssid.to_string(),
                auto: true,
            }),
        }
    }

    pub fn builtin_enabled(&self, name: &str) -> bool {
        let n = normalize(name);
        !self.disabled.contains(&n)
    }

    /// Switch a built-in name on or off.
    pub fn set_builtin_enabled(&mut self, name: &str, on: bool) {
        let n = normalize(name);
        self.disabled.retain(|d| *d != n);
        if !on && !n.is_empty() {
            self.disabled.push(n);
            self.disabled.sort();
        }
    }
}

/// One line about what a network does, for the editor's rows. It names
/// both situations, connected and only in range, because they differ.
pub fn behaviour(auto: bool) -> &'static str {
    if auto {
        "Connected: turns travel mode on · In range: offers it"
    } else {
        "Connected or in range: offers travel mode"
    }
}

/// The "Airplane Networks" row's subtitle: "21 built-in names on, 2 of
/// your own".
pub fn summary(builtin: &[Entry], user: &UserLists) -> String {
    let on = builtin
        .iter()
        .filter(|e| user.builtin_enabled(&e.name))
        .count();
    let built_in = if on == builtin.len() {
        format!("All {on} built-in names on")
    } else {
        format!("{on} of {} built-in names on", builtin.len())
    };
    match user.entries.len() {
        0 => format!("{built_in}, none of your own"),
        n => format!("{built_in}, {n} of your own"),
    }
}

/// The built-in list plus the user's entries, without the built-in names
/// the user switched off.
#[derive(Clone, Debug)]
pub struct Matcher {
    entries: BTreeMap<String, Kind>,
}

impl Matcher {
    pub fn new(builtin: &[Entry], user: &UserLists) -> Matcher {
        let mut entries = BTreeMap::new();
        for e in builtin {
            let n = normalize(&e.name);
            if user.disabled.contains(&n) {
                continue;
            }
            let kind = if e.auto { Kind::Auto } else { Kind::OfferOnly };
            entries.insert(n, kind);
        }
        // The user's own entry wins over a built-in one of the same name.
        for u in &user.entries {
            let n = normalize(&u.name);
            if !n.is_empty() {
                entries.insert(
                    n,
                    if u.auto {
                        Kind::Marked
                    } else {
                        Kind::UserOffer
                    },
                );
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
                "“{ssid}” is a known in-flight network: connecting to it turns travel mode on. \
                 Airplane Networks can switch it off."
            ),
        ),
        Some(Kind::UserOffer) => (
            false,
            true,
            format!(
                "You added “{ssid}” as offer-only, so travel mode is only offered. Switch on \
                 to turn travel mode on whenever this computer connects to it."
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
        Matcher::new(&builtin(), &UserLists::default())
    }

    fn user(entries: &[(&str, bool)], disabled: &[&str]) -> UserLists {
        UserLists {
            entries: entries
                .iter()
                .map(|(n, a)| UserEntry {
                    name: n.to_string(),
                    auto: *a,
                })
                .collect(),
            disabled: disabled.iter().map(|d| normalize(d)).collect(),
        }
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
            &user(
                &[("Condor WiFi", true), ("Panasonic", true), ("", true)],
                &[],
            ),
        );
        assert_eq!(m.find("condor-wifi"), Some(Kind::Marked));
        assert_eq!(m.find("PANASONIC"), Some(Kind::Marked));
        assert!(Kind::Marked.automatic() && !Kind::OfferOnly.automatic());
        assert!(!Kind::UserOffer.automatic());
        assert_eq!(m.find("FlyNet"), Some(Kind::Auto));
    }

    #[test]
    fn user_entries_and_disabled_built_ins_merge_with_the_list() {
        let m = Matcher::new(
            &builtin(),
            &user(
                &[
                    ("Lufthansa FlyNet", false),
                    ("My Jet", false),
                    ("Air X", true),
                ],
                &["United Wi-Fi", "gogo"],
            ),
        );
        // Switched off: no longer matches, whatever the spelling.
        assert_eq!(m.find("United_Wi-Fi"), None);
        assert_eq!(m.find("GOGO"), None);
        // Others stay.
        assert_eq!(m.find("DeltaWiFi"), Some(Kind::Auto));
        assert_eq!(m.find("Viasat"), Some(Kind::OfferOnly));
        // The user's own entries, case- and punctuation-insensitive.
        assert_eq!(m.find("my-jet"), Some(Kind::UserOffer));
        assert_eq!(m.find("AIR_X"), Some(Kind::Marked));
        // A user entry wins over a built-in name.
        assert_eq!(m.find("FlyNet"), Some(Kind::Auto));
        assert_eq!(m.find("lufthansaflynet"), Some(Kind::UserOffer));
        // A disabled built-in the user also added is theirs.
        let m = Matcher::new(&builtin(), &user(&[("gogo", true)], &["Gogo"]));
        assert_eq!(m.find("Gogo"), Some(Kind::Marked));
        assert_eq!(
            advise(&m, &scan(Some("Home"), &["United_Wi-Fi"])),
            Advice::Offer("United_Wi-Fi".into())
        );
        let m = Matcher::new(&builtin(), &user(&[], &["United Wi-Fi"]));
        assert_eq!(
            advise(&m, &scan(Some("United_Wi-Fi"), &["United_Wi-Fi"])),
            Advice::Nothing
        );
    }

    #[test]
    fn editing_user_entries() {
        let mut u = UserLists::default();
        assert_eq!(
            u.save(
                None,
                UserEntry {
                    name: "  Air X ".into(),
                    auto: true
                }
            ),
            Ok(())
        );
        assert_eq!(u.entries[0].name, "Air X", "trimmed");
        u.save(
            None,
            UserEntry {
                name: "Sky Net".into(),
                auto: false,
            },
        )
        .unwrap();
        // The same name in another spelling is a duplicate ...
        assert_eq!(
            u.check_name("air-x", None),
            Err(NameProblem::Duplicate("Air X".into()))
        );
        assert!(NameProblem::Duplicate("Air X".into())
            .message()
            .contains("Air X"));
        // ... unless it is the entry being edited.
        assert_eq!(u.check_name("AIR X", Some("Air X")), Ok(()));
        assert!(u.check_name("Sky Net", Some("Air X")).is_err());
        assert_eq!(u.check_name(" - ", None), Err(NameProblem::Empty));
        // Editing keeps the entry's place.
        u.save(
            Some("Air X"),
            UserEntry {
                name: "Air Y".into(),
                auto: false,
            },
        )
        .unwrap();
        assert_eq!(u.entries[0].name, "Air Y");
        assert!(!u.entries[0].auto);
        assert_eq!(u.entries.len(), 2);
        assert!(u.find("skynet").is_some());
        u.remove("SKY-NET");
        assert_eq!(u.entries.len(), 1);
        assert_eq!(
            behaviour(true),
            "Connected: turns travel mode on · In range: offers it"
        );
        assert_eq!(
            behaviour(false),
            "Connected or in range: offers travel mode"
        );
    }

    #[test]
    fn the_mark_switch_adds_and_removes_a_user_entry() {
        let mut u = UserLists::default();
        u.mark("Condor WiFi", true);
        u.mark("condor-wifi", true);
        assert_eq!(u.entries.len(), 1, "one entry per network");
        assert_eq!(u.entries[0].name, "Condor WiFi");
        u.mark("CONDOR WIFI", false);
        assert!(u.entries.is_empty());
        u.mark("!!", true);
        assert!(u.entries.is_empty());
        // Marking an offer-only entry makes it automatic.
        u.save(
            None,
            UserEntry {
                name: "Sky".into(),
                auto: false,
            },
        )
        .unwrap();
        u.mark("sky", true);
        assert!(u.entries[0].auto);
    }

    #[test]
    fn switching_built_ins_off_and_on() {
        let mut u = UserLists::default();
        assert!(u.builtin_enabled("Panasonic"));
        u.set_builtin_enabled("Panasonic", false);
        u.set_builtin_enabled("PANASONIC", false);
        u.set_builtin_enabled("Gogo", false);
        assert_eq!(u.disabled, ["gogo", "panasonic"]);
        assert!(!u.builtin_enabled("panasonic"));
        u.set_builtin_enabled("panasonic", true);
        assert_eq!(u.disabled, ["gogo"]);
        assert_eq!(
            summary(&builtin(), &u),
            "20 of 21 built-in names on, none of your own"
        );
        u.mark("Sky", true);
        u.set_builtin_enabled("gogo", true);
        assert_eq!(
            summary(&builtin(), &u),
            "All 21 built-in names on, 1 of your own"
        );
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
        let r = mark_row("Sky", Some(Kind::UserOffer));
        assert!(!r.active && r.sensitive);
        assert!(r.subtitle.contains("offer-only"));
    }
}
