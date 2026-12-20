//! What the app keeps between runs.
//!
//! * Secret Service (via `oo7`, which uses the secret portal inside Flatpak):
//!   the Anker session (token + account ID, never the password) and the guest ID.
//! * `$XDG_CONFIG_HOME/power-manager/state.json`: non-secret state, i.e.
//!   guest mode on/off, chargers paired in guest mode, preferences, the
//!   "this computer" port cache, and the contact card's details.

use crate::airplane::UserLists;
use crate::config::{APP_ID, CONFIG_DIR_NAME};
use crate::contact_card::ContactCard;
use crate::model::{IdentityKind, PairedCharger};
use crate::travel::{SavedProfile, TravelConfig, TravelLimits};
use anker_cloud::{ClientInfo, Credentials, Region};
use prime_proto::account::{self, GuestIdSource, GuestIdStore};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// A signed-in Anker session. Stored as JSON in the Secret Service.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountSession {
    pub region: Region,
    pub country: String,
    pub email: String,
    /// Anker account ID: the ID chargers bound to this account accept.
    pub user_id: String,
    pub auth_token: String,
    /// Unix seconds.
    pub token_expires_at: Option<i64>,
    pub nick_name: Option<String>,
    /// Our terminal id (`Openudid`), random per sign-in.
    pub openudid: String,
}

impl AccountSession {
    pub fn credentials(&self) -> Credentials {
        Credentials {
            user_id: self.user_id.clone(),
            auth_token: self.auth_token.clone(),
        }
    }

    pub fn client_info(&self) -> ClientInfo {
        ClientInfo::new(self.region, &self.country, &self.openudid)
    }

    /// What the UI may show.
    pub fn summary(&self) -> AccountSummary {
        AccountSummary {
            email: self.email.clone(),
            nick_name: self.nick_name.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountSummary {
    pub email: String,
    pub nick_name: Option<String>,
}

// ---------------------------------------------------------------------------
// Secret Service

const KIND_SESSION: &str = "anker-session";
const KIND_GUEST: &str = "guest-id";

fn attrs(kind: &'static str) -> [(&'static str, &'static str); 2] {
    [("application", APP_ID), ("kind", kind)]
}

async fn keyring() -> Result<oo7::Keyring, String> {
    oo7::Keyring::new()
        .await
        .map_err(|e| format!("cannot open the keyring: {e}"))
}

async fn load_secret(kind: &'static str) -> Result<Option<Vec<u8>>, String> {
    let k = keyring().await?;
    let _ = k.unlock().await;
    let items = k
        .search_items(&attrs(kind))
        .await
        .map_err(|e| format!("cannot search the keyring: {e}"))?;
    match items.first() {
        None => Ok(None),
        Some(item) => {
            let _ = item.unlock().await;
            let s = item
                .secret()
                .await
                .map_err(|e| format!("cannot read from the keyring: {e}"))?;
            Ok(Some(s.to_vec()))
        }
    }
}

async fn save_secret(kind: &'static str, label: &str, value: &[u8]) -> Result<(), String> {
    let k = keyring().await?;
    let _ = k.unlock().await;
    k.create_item(label, &attrs(kind), value.to_vec(), true)
        .await
        .map_err(|e| format!("cannot save to the keyring: {e}"))
}

pub async fn load_account() -> Result<Option<AccountSession>, String> {
    match load_secret(KIND_SESSION).await? {
        None => Ok(None),
        // An unreadable entry (an older format) counts as signed out.
        Some(b) => Ok(serde_json::from_slice(&b).ok()),
    }
}

pub async fn save_account(s: &AccountSession) -> Result<(), String> {
    let json = serde_json::to_vec(s).expect("session serializes");
    save_secret(KIND_SESSION, "Power Manager: Anker session", &json).await
}

pub async fn delete_account() -> Result<(), String> {
    let k = keyring().await?;
    k.delete(&attrs(KIND_SESSION))
        .await
        .map_err(|e| format!("cannot delete from the keyring: {e}"))
}

/// A [`GuestIdStore`] over a value already read from the keyring; remembers
/// whether a new ID has to be written back.
#[derive(Debug, Default)]
pub struct LoadedGuestId {
    pub value: Option<String>,
    pub needs_save: bool,
}

impl GuestIdStore for LoadedGuestId {
    type Error = Infallible;

    fn load(&mut self) -> Result<Option<String>, Infallible> {
        Ok(self.value.clone())
    }

    fn save(&mut self, id: &str) -> Result<(), Infallible> {
        self.value = Some(id.into());
        self.needs_save = true;
        Ok(())
    }
}

/// The guest ID from what the keyring held, creating one if needed.
pub fn resolve_guest_id(stored: Option<String>) -> (String, bool) {
    let mut s = LoadedGuestId {
        value: stored,
        needs_save: false,
    };
    let (id, src) = match account::guest_id(&mut s, &mut rand::rngs::OsRng) {
        Ok(x) => x,
        Err(never) => match never {},
    };
    (id, src == GuestIdSource::Created)
}

pub async fn load_guest_id() -> Result<Option<String>, String> {
    Ok(load_secret(KIND_GUEST)
        .await?
        .map(|b| String::from_utf8_lossy(&b).trim().to_string()))
}

/// The guest ID, created and saved on first use.
pub async fn guest_id() -> Result<String, String> {
    let (id, save) = resolve_guest_id(load_guest_id().await?);
    if save {
        save_secret(KIND_GUEST, "Power Manager: guest ID", id.as_bytes()).await?;
    }
    Ok(id)
}

// ---------------------------------------------------------------------------
// Non-secret state

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// Work out which port powers this computer.
    pub detect_this_computer: bool,
    /// Show the power history chart on the charger page.
    pub show_history: bool,
    /// Keep running with the window closed, to act on airplane Wi-Fi (needs
    /// the Background portal's permission).
    pub run_in_background: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            detect_this_computer: true,
            show_history: true,
            run_in_background: false,
        }
    }
}

/// The charger travel mode looks after while the window is closed: the one
/// opened last.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TravelCharger {
    pub mac: String,
    pub identity: IdentityKind,
    /// The serial (or advertised name), as the charger list has it.
    pub name: Option<String>,
    pub model: Option<String>,
}

/// A remembered "this computer" port for one charger: a test's result.
/// Entries from older versions (`{"port", "confirmed"}`) load with no
/// confidence, so they are not trusted and the port is tested again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CachedPort {
    pub port: usize,
    /// The test's confidence, in percent (100 from the switch test).
    pub percent: u8,
    pub steps_risen: u8,
    /// When the test ran, in seconds since 1970.
    pub checked_at: u64,
    /// The switch test confirmed it. (Not `confirmed`: older versions used
    /// that name for a guess.)
    pub switch_confirmed: bool,
}

/// Travel mode's switch and amounts. It stays on across restarts, so a
/// charger keeps its limits for the whole flight.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TravelPrefs {
    pub enabled: bool,
    pub limits: TravelLimits,
    /// The airplane Wi-Fi that turned travel mode on, if it was automatic;
    /// leaving that network turns it off again.
    pub auto_ssid: Option<String>,
    /// The charger to connect to when travel mode changes with the window
    /// closed.
    pub charger: Option<TravelCharger>,
}

impl TravelPrefs {
    pub fn config(&self) -> TravelConfig {
        TravelConfig {
            enabled: self.enabled,
            limits: self.limits.normalized(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppState {
    pub guest_enabled: bool,
    pub paired: Vec<PairedCharger>,
    pub prefs: Prefs,
    /// By charger serial (or address when the serial is unknown).
    pub this_computer: BTreeMap<String, CachedPort>,
    pub travel: TravelPrefs,
    /// The user's own airplane networks and the built-in names they
    /// switched off.
    pub airplane: UserLists,
    /// Networks marked as airplane networks by state files from before the
    /// airplane network editor; [`load_state`] moves them into `airplane`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub airplane_marked: Vec<String>,
    /// When travel mode was last offered for each airplane network (by
    /// normalized name, in days since 1970).
    pub airplane_offers: BTreeMap<String, u32>,
    /// The Screen Picture group's contact card.
    pub contact_card: ContactCard,
}

impl AppState {
    /// Bring an older state file's fields up to date.
    fn migrate(&mut self) {
        for m in std::mem::take(&mut self.airplane_marked) {
            self.airplane.mark(&m, true);
        }
    }

    pub fn add_paired(&mut self, mac: &str, name: Option<String>, model: Option<String>) {
        if let Some(p) = self.paired.iter_mut().find(|p| p.mac == mac) {
            if name.is_some() {
                p.name = name;
            }
            if model.is_some() {
                p.model = model;
            }
        } else {
            self.paired.push(PairedCharger {
                mac: mac.to_string(),
                name,
                model,
            });
        }
    }

    pub fn is_paired(&self, mac: &str) -> bool {
        self.paired.iter().any(|p| p.mac == mac)
    }
}

/// `$XDG_CONFIG_HOME/power-manager` (inside Flatpak that is
/// `~/.var/app/<id>/config/power-manager`).
pub fn config_dir() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|x| !x.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|h| !h.is_empty())
                .map(|h| PathBuf::from(h).join(".config"))
        })
        .unwrap_or_else(|| PathBuf::from("."));
    base.join(CONFIG_DIR_NAME)
}

/// `$XDG_DATA_HOME/power-manager` (inside Flatpak that is
/// `~/.var/app/<id>/data/power-manager`): downloaded firmware.
pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .filter(|x| !x.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|h| !h.is_empty())
                .map(|h| PathBuf::from(h).join(".local/share"))
        })
        .unwrap_or_else(|| PathBuf::from("."));
    base.join(CONFIG_DIR_NAME)
}

pub fn load_state(dir: &Path) -> AppState {
    let mut s: AppState = fs::read(dir.join("state.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    s.migrate();
    s
}

pub fn save_state(dir: &Path, s: &AppState) -> Result<(), String> {
    let data = serde_json::to_vec_pretty(s).expect("state serializes");
    write_atomic(dir, "state.json", &data)
}

/// Write `dir/name` through a temporary file, so a crash never leaves half a file.
fn write_atomic(dir: &Path, name: &str, data: &[u8]) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let path = dir.join(name);
    let tmp = dir.join(format!(".{name}.tmp"));
    let mut f =
        fs::File::create(&tmp).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    f.write_all(data)
        .and_then(|_| f.sync_all())
        .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, &path).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// The charging setups travel mode saved, by charger (serial, or address
/// when the serial is unknown). Kept apart from `state.json` because the
/// charger session writes it, before its first travel-mode write.
const SAVED_PROFILES: &str = "travel-saved.json";

pub fn load_saved_profiles(dir: &Path) -> BTreeMap<String, SavedProfile> {
    fs::read(dir.join(SAVED_PROFILES))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Save (`Some`) or forget (`None`) one charger's saved setup.
pub fn save_saved_profile(
    dir: &Path,
    key: &str,
    profile: Option<&SavedProfile>,
) -> Result<(), String> {
    let mut all = load_saved_profiles(dir);
    match profile {
        Some(p) => {
            all.insert(key.to_string(), p.clone());
        }
        None => {
            if all.remove(key).is_none() {
                return Ok(());
            }
        }
    }
    let data = serde_json::to_vec_pretty(&all).expect("profiles serialize");
    write_atomic(dir, SAVED_PROFILES, &data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::airplane::UserEntry;

    #[test]
    fn guest_id_created_once() {
        let (a, save) = resolve_guest_id(None);
        assert!(save);
        assert!(account::is_account_id(&a));
        let (b, save) = resolve_guest_id(Some(a.clone()));
        assert!(!save);
        assert_eq!(a, b);
        let (c, save) = resolve_guest_id(Some("garbage".into()));
        assert!(save);
        assert!(account::is_account_id(&c));
    }

    #[test]
    fn state_round_trip() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("pm");
        assert_eq!(load_state(&dir), AppState::default());
        assert!(load_state(&dir).prefs.detect_this_computer, "on by default");
        let mut s = AppState {
            guest_enabled: true,
            ..Default::default()
        };
        s.add_paired("22:22:22:22:22:22", Some("AQLDJW1".into()), None);
        s.add_paired("22:22:22:22:22:22", None, Some("A2687".into()));
        assert_eq!(s.paired.len(), 1);
        assert_eq!(s.paired[0].name.as_deref(), Some("AQLDJW1"));
        assert_eq!(s.paired[0].model.as_deref(), Some("A2687"));
        s.this_computer.insert(
            "AQLDJW1".into(),
            CachedPort {
                port: 1,
                percent: 93,
                steps_risen: 3,
                checked_at: 1_700_000_000,
                switch_confirmed: false,
            },
        );
        s.prefs.detect_this_computer = false;
        save_state(&dir, &s).unwrap();
        assert_eq!(load_state(&dir), s);
        assert!(s.is_paired("22:22:22:22:22:22"));
        // a port remembered by an older version loads without a confidence
        fs::write(
            dir.join("state.json"),
            br#"{"this_computer": {"AQLDJW1": {"port": 2, "confirmed": true}}}"#,
        )
        .unwrap();
        let old = load_state(&dir).this_computer["AQLDJW1"];
        assert_eq!((old.port, old.percent), (2, 0));
        // unknown or missing fields fall back to defaults
        fs::write(
            dir.join("state.json"),
            br#"{"guest_enabled": true, "x": 1}"#,
        )
        .unwrap();
        let s = load_state(&dir);
        assert!(s.guest_enabled && s.prefs.detect_this_computer);
        assert!(s.prefs.show_history, "on by default");
        // a state file from before the history preference keeps its prefs
        fs::write(
            dir.join("state.json"),
            br#"{"prefs": {"detect_this_computer": false}}"#,
        )
        .unwrap();
        let s = load_state(&dir);
        assert!(!s.prefs.detect_this_computer && s.prefs.show_history);
        assert_eq!(s.travel, TravelPrefs::default(), "off, 45 of 65 W");
        assert_eq!(s.travel.config().limits, TravelLimits::default());
        // a paired charger saved before models were told apart has no model
        fs::write(
            dir.join("state.json"),
            br#"{"paired": [{"mac": "22:22:22:22:22:22", "name": "AQLDJW1"}]}"#,
        )
        .unwrap();
        let s = load_state(&dir);
        assert_eq!(s.paired[0].model, None);
        assert_eq!(s.paired[0].name.as_deref(), Some("AQLDJW1"));
    }

    #[test]
    fn travel_settings_and_saved_profiles_survive_a_restart() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("pm");
        let mut s = AppState::default();
        s.travel.enabled = true;
        s.travel.limits = TravelLimits {
            laptop_w: 60,
            budget_w: 75,
        };
        save_state(&dir, &s).unwrap();
        assert_eq!(load_state(&dir).travel, s.travel);
        // Out-of-range amounts from a hand-edited file are clamped on use.
        fs::write(
            dir.join("state.json"),
            br#"{"travel": {"enabled": true, "limits": {"laptop_w": 90, "budget_w": 200}}}"#,
        )
        .unwrap();
        let c = load_state(&dir).travel.config();
        assert!(c.enabled);
        assert_eq!(
            c.limits,
            TravelLimits {
                laptop_w: 90,
                budget_w: 160
            }
        );

        assert!(load_saved_profiles(&dir).is_empty());
        let p = SavedProfile {
            mode: 0,
            ab: vec![4, 0, 0, 15, 45, 0, 2, 0x3B, 0],
        };
        save_saved_profile(&dir, "AQLDJW1", Some(&p)).unwrap();
        save_saved_profile(&dir, "OTHER", Some(&p)).unwrap();
        assert_eq!(load_saved_profiles(&dir).get("AQLDJW1"), Some(&p));
        save_saved_profile(&dir, "AQLDJW1", None).unwrap();
        save_saved_profile(&dir, "AQLDJW1", None).unwrap();
        let all = load_saved_profiles(&dir);
        assert_eq!(all.len(), 1);
        assert!(all.contains_key("OTHER"));
    }

    #[test]
    fn airplane_networks_survive_a_restart() {
        let mut s = AppState::default();
        s.airplane.mark("Condor WiFi", true);
        s.airplane
            .save(
                None,
                UserEntry {
                    name: "Sky".into(),
                    auto: false,
                },
            )
            .unwrap();
        s.airplane.set_builtin_enabled("Panasonic", false);
        s.travel.auto_ssid = Some("FlyNet".into());
        s.airplane_offers.insert("bawifi".into(), 20000);
        let d = tempfile::tempdir().unwrap();
        save_state(d.path(), &s).unwrap();
        assert_eq!(load_state(d.path()), s);
        let json = fs::read_to_string(d.path().join("state.json")).unwrap();
        assert!(
            !json.contains("airplane_marked"),
            "the old field is not written"
        );
    }

    #[test]
    fn background_settings_survive_a_restart() {
        let d = tempfile::tempdir().unwrap();
        // Older files have neither: off, and no charger yet.
        fs::write(
            d.path().join("state.json"),
            br#"{"prefs": {"show_history": false}, "travel": {"enabled": true}}"#,
        )
        .unwrap();
        let mut s = load_state(d.path());
        assert!(!s.prefs.run_in_background);
        assert_eq!(s.travel.charger, None);
        s.prefs.run_in_background = true;
        s.travel.charger = Some(TravelCharger {
            mac: "22:22:22:22:22:22".into(),
            identity: IdentityKind::Guest,
            name: Some("AQLDJW1".into()),
            model: Some("A2687".into()),
        });
        save_state(d.path(), &s).unwrap();
        assert_eq!(load_state(d.path()), s);
    }

    #[test]
    fn contact_card_survives_a_restart() {
        let d = tempfile::tempdir().unwrap();
        // Older files have no card: a fresh one, with every field open to
        // suggestions.
        fs::write(d.path().join("state.json"), br#"{"guest_enabled": true}"#).unwrap();
        let mut s = load_state(d.path());
        assert_eq!(s.contact_card, ContactCard::default());
        assert_eq!(s.contact_card.heading, "If Found, Please Contact");
        assert_eq!(s.contact_card.name, None);
        s.contact_card = ContactCard {
            selected: true,
            heading: String::new(),
            name: Some("Alex Example".into()),
            // Emptied by the user: stays empty, not suggested again.
            email: Some(String::new()),
            phone: "+1 415-555-0132".into(),
            show_name: true,
            show_email: false,
            show_phone: false,
        };
        save_state(d.path(), &s).unwrap();
        assert_eq!(load_state(d.path()), s);
        // A card saved with fewer fields keeps the defaults of the rest.
        fs::write(
            d.path().join("state.json"),
            br#"{"contact_card": {"name": "Alex", "show_phone": false}}"#,
        )
        .unwrap();
        let c = load_state(d.path()).contact_card;
        assert_eq!(c.name.as_deref(), Some("Alex"));
        assert!(!c.show_phone && c.show_email && !c.selected);
        assert_eq!(c.heading, "If Found, Please Contact");
    }

    #[test]
    fn older_airplane_marks_become_user_entries() {
        let d = tempfile::tempdir().unwrap();
        // A state file from before the airplane network editor.
        fs::write(
            d.path().join("state.json"),
            br#"{"airplane_marked": ["Condor WiFi", "condor-wifi", "Panasonic"],
                 "airplane_offers": {"bawifi": 20000}}"#,
        )
        .unwrap();
        let s = load_state(d.path());
        assert!(s.airplane_marked.is_empty());
        assert_eq!(
            s.airplane.entries,
            [
                UserEntry {
                    name: "Condor WiFi".into(),
                    auto: true
                },
                UserEntry {
                    name: "Panasonic".into(),
                    auto: true
                }
            ]
        );
        assert!(s.airplane.disabled.is_empty());
        assert_eq!(s.airplane_offers.get("bawifi"), Some(&20000));
        // Saved again, it reads back the same.
        save_state(d.path(), &s).unwrap();
        assert_eq!(load_state(d.path()), s);
        // An entry without `auto` is automatic, as marks were.
        fs::write(
            d.path().join("state.json"),
            br#"{"airplane": {"entries": [{"name": "Jet"}]}}"#,
        )
        .unwrap();
        assert!(load_state(d.path()).airplane.entries[0].auto);
    }

    #[test]
    fn session_json_round_trip() {
        let s = AccountSession {
            region: Region::Eu,
            country: "DE".into(),
            email: "a@b.c".into(),
            user_id: "8a2f6c0e5d1b4f37a9c2e8b1d0f3a6c45e7b9d21".into(),
            auth_token: "tok".into(),
            token_expires_at: Some(1),
            nick_name: None,
            openudid: "x".into(),
        };
        let j = serde_json::to_vec(&s).unwrap();
        assert_eq!(serde_json::from_slice::<AccountSession>(&j).unwrap(), s);
        assert_eq!(s.summary().email, "a@b.c");
        assert_eq!(s.credentials().user_id, s.user_id);
    }
}
