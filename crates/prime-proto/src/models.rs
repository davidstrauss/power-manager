//! The Anker Prime models this project knows of (protocol doc §2), how each
//! one talks (§3–§6), how to recognize it from its advert (§3), and how far
//! this project supports it.
//!
//! **The rule:** a model that has not been tested on hardware never receives
//! a write. Only [`SupportLevel::Supported`] models may be sent setting
//! writes; [`SupportLevel::ReadOnlyUntested`] would allow the handshake and
//! the status read alone; [`SupportLevel::DetectOnly`] models are listed but
//! never connected to. Today only the A2687 is `Supported`, and no model has
//! a handshake documented with enough confidence for `ReadOnlyUntested`: the
//! A2345-family handshake of §4.1 is Unverified, and the doc marks every
//! other model's protocol unknown or Unverified.

use std::fmt;

/// How far this project supports a model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SupportLevel {
    /// Listed with its name; never connected to.
    DetectOnly,
    /// The handshake and the status read only, labeled "Untested model:
    /// read only"; never a write.
    ReadOnlyUntested,
    /// Tested on hardware: status and the setting writes the app knows.
    Supported,
}

impl SupportLevel {
    /// Whether any setting write may be sent. Only a tested model's.
    pub fn allows_writes(self) -> bool {
        self == SupportLevel::Supported
    }

    /// Whether the app may open a Bluetooth session at all.
    pub fn allows_connect(self) -> bool {
        self != SupportLevel::DetectOnly
    }

    /// A short label for lists.
    pub fn label(self) -> &'static str {
        match self {
            SupportLevel::Supported => "Supported",
            SupportLevel::ReadOnlyUntested => "Untested model: read only",
            SupportLevel::DetectOnly => "Not supported yet",
        }
    }
}

impl fmt::Display for SupportLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// The GATT service a model uses (§3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    /// Service `8C850001-0302-41C5-B46E-CF057C562025`, write `…0002`,
    /// notify `…0003`; advertises 16-bit service `0xFF09`.
    Gatt8c85,
    /// Service `22150001-4002-81C5-B46E-CF057C562025`, write `…0002`,
    /// notify `…0003`; advertises 16-bit service `0x2215` (A1340).
    Gatt2215,
    /// Not documented.
    Unknown,
}

/// The session setup a model uses (§4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handshake {
    /// The A2687 path: every frame under the fixed GCM key, ECDH, then the
    /// GCM session; `00 01 → 00 03 → 00 29 → 00 05 → 00 21 → 00 22 → 00 27`
    /// (§11, §12). Verified on the A2687.
    SecureEcdh,
    /// The A2345-family bodies of §4.1, with the scheme (AES V1, ECDH or
    /// Secure ECDH) chosen from the negotiation flags (§4.2). Unverified.
    A2345Family,
    /// Not documented.
    Unknown,
}

/// The command set a model uses (§6, §13, §16).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandSet {
    /// `02 xx` requests, `0A xx` replies, `03 00` pushes, with the A2687
    /// status TLVs (§12, §13, §16; [`crate::a2687`]).
    A2687,
    /// `02 xx` requests, `0A xx` replies, `03 xx` pushes with the A2345
    /// status TLVs (§6.1; [`crate::a2345`]). Unverified.
    Zx02,
    /// `05 xx` requests, `0D xx` acks, `05 xx` pushes (§6.2). Unverified.
    Zx05,
    /// Only Anker's setting names are known (§6.3).
    SettingNames,
    /// Not documented.
    Unknown,
}

/// The 16-bit service the 8c85 family advertises (§3).
pub const ADV_FF09: u16 = 0xFF09;
/// The 16-bit service the A1340 advertises (§3).
pub const ADV_2215: u16 = 0x2215;

/// One known model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Model {
    /// Anker's model code ("PN"), e.g. `A2687`.
    pub code: &'static str,
    /// The marketing name.
    pub name: &'static str,
    /// The output ports' names, in the order the status reports them where
    /// that is known. Empty when unknown.
    pub ports: &'static [&'static str],
    pub transport: Transport,
    pub handshake: Handshake,
    pub commands: CommandSet,
    /// The 16-bit service UUID the model advertises, if documented.
    pub adv_service: Option<u16>,
    /// Advertised-name prefixes that identify this model. The A2687
    /// advertises its serial number (§12); other models' advert names are
    /// unknown.
    pub name_prefixes: &'static [&'static str],
    pub support: SupportLevel,
    /// Why the model has its support level, for docs and tools.
    pub note: &'static str,
}

impl Model {
    /// Look a model up by its code (as Anker's device list reports it),
    /// ignoring case and surrounding spaces.
    pub fn by_code(code: &str) -> Option<&'static Model> {
        let code = code.trim();
        MODELS.iter().find(|m| m.code.eq_ignore_ascii_case(code))
    }

    /// Whether an advertised name carries one of this model's prefixes.
    pub fn matches_name(&self, name: &str) -> bool {
        let name = name.trim();
        self.name_prefixes.iter().any(|p| {
            name.len() >= p.len() && name.as_bytes()[..p.len()].eq_ignore_ascii_case(p.as_bytes())
        })
    }
}

/// The A2687 port names, as [`crate::a2687::PORT_NAMES`].
const A2687_PORTS: &[&str] = &crate::a2687::PORT_NAMES;

/// Every model of protocol doc §2.
pub static MODELS: &[Model] = &[
    Model {
        code: "A2687",
        name: "Anker Prime Charger (160W)",
        ports: A2687_PORTS,
        transport: Transport::Gatt8c85,
        handshake: Handshake::SecureEcdh,
        commands: CommandSet::A2687,
        adv_service: Some(ADV_FF09),
        // AQLD: our charger (§12); ASHD: public A2687 captures (§11).
        name_prefixes: &["AQLD", "ASHD"],
        support: SupportLevel::Supported,
        note: "Tested on hardware (firmware v1.6.1.0).",
    },
    Model {
        code: "A2345",
        name: "Anker Prime Charger (250W)",
        // Four USB-C and two USB-A (Anker's product page); status index 0–3 =
        // C1-C4, 4 = USB-A (§6.1). The second USB-A as record 6 is inferred.
        ports: &["C1", "C2", "C3", "C4", "A1", "A2"],
        transport: Transport::Gatt8c85,
        handshake: Handshake::A2345Family,
        commands: CommandSet::Zx02,
        adv_service: Some(ADV_FF09),
        name_prefixes: &[],
        support: SupportLevel::DetectOnly,
        note: "Command set and status decoded (§6.1), but the handshake (§4.1) and the advert \
               are Unverified: no capture of this model is public.",
    },
    Model {
        code: "A91B2",
        name: "Anker Prime Charging Station (240W)",
        // Four USB-C, two USB-A, and two switched AC outlets (Anker's product
        // page); the status has six USB port records (§6.1).
        ports: &["C1", "C2", "C3", "C4", "A1", "A2", "AC1", "AC2"],
        transport: Transport::Gatt8c85,
        handshake: Handshake::A2345Family,
        commands: CommandSet::Zx02,
        adv_service: Some(ADV_FF09),
        name_prefixes: &[],
        support: SupportLevel::DetectOnly,
        note: "Shares the A2345 command set (§6.1), all Unverified; the handshake and advert \
               are uncaptured.",
    },
    Model {
        code: "A1340",
        name: "Anker Prime Power Bank (27,650mAh, 250W)",
        // Two USB-C and one USB-A (Anker's product page); the status has four
        // port records (§6.2) whose order is unknown.
        ports: &["C1", "C2", "A"],
        transport: Transport::Gatt2215,
        handshake: Handshake::Unknown,
        commands: CommandSet::Zx05,
        adv_service: Some(ADV_2215),
        name_prefixes: &[],
        support: SupportLevel::DetectOnly,
        note: "Own GATT service and `05 xx` command set (§6.2), all Unverified; field scaling \
               unknown.",
    },
    Model {
        code: "A120J",
        name: "Anker Prime Charger (160W, variant)",
        ports: &[],
        transport: Transport::Gatt8c85,
        handshake: Handshake::Unknown,
        commands: CommandSet::Unknown,
        adv_service: Some(ADV_FF09),
        name_prefixes: &[],
        support: SupportLevel::DetectOnly,
        note: "Probably as the A2687 (§2), but untested.",
    },
    Model {
        code: "A25X7",
        name: "Anker Prime Wireless Charger (3-in-1)",
        ports: &[],
        transport: Transport::Gatt8c85,
        handshake: Handshake::Unknown,
        commands: CommandSet::SettingNames,
        adv_service: Some(ADV_FF09),
        name_prefixes: &[],
        support: SupportLevel::DetectOnly,
        note: "Uses ZX frames at least for firmware updates (§7.1); commands unknown.",
    },
    Model {
        code: "A1903",
        name: "Anker Prime Charging Base (150W)",
        ports: &[],
        transport: Transport::Unknown,
        handshake: Handshake::Unknown,
        commands: CommandSet::SettingNames,
        adv_service: None,
        name_prefixes: &[],
        support: SupportLevel::DetectOnly,
        note: "Wire format unknown (§6.3).",
    },
    Model {
        code: "A110A",
        name: "Anker Prime Power Bank (26K)",
        ports: &[],
        transport: Transport::Unknown,
        handshake: Handshake::Unknown,
        commands: CommandSet::SettingNames,
        adv_service: None,
        name_prefixes: &[],
        support: SupportLevel::DetectOnly,
        note: "Wire format unknown (§6.3).",
    },
    Model {
        code: "A110B",
        name: "Anker Prime Power Bank (20K)",
        ports: &[],
        transport: Transport::Unknown,
        handshake: Handshake::Unknown,
        commands: CommandSet::SettingNames,
        adv_service: None,
        name_prefixes: &[],
        support: SupportLevel::DetectOnly,
        note: "Wire format unknown (§6.3).",
    },
    Model {
        code: "A110G",
        name: "Anker Prime Power Bank (20K)",
        ports: &[],
        transport: Transport::Unknown,
        handshake: Handshake::Unknown,
        commands: CommandSet::SettingNames,
        adv_service: None,
        name_prefixes: &[],
        support: SupportLevel::DetectOnly,
        note: "Wire format unknown (§6.3).",
    },
    Model {
        code: "A1341",
        name: "Anker Prime Power Bank (variant)",
        ports: &[],
        transport: Transport::Unknown,
        handshake: Handshake::Unknown,
        commands: CommandSet::SettingNames,
        adv_service: None,
        name_prefixes: &[],
        support: SupportLevel::DetectOnly,
        note: "Wire format unknown (§6.3).",
    },
    Model {
        code: "A2692",
        name: "Anker Prime Charger",
        ports: &[],
        transport: Transport::Unknown,
        handshake: Handshake::Unknown,
        commands: CommandSet::SettingNames,
        adv_service: None,
        name_prefixes: &[],
        support: SupportLevel::DetectOnly,
        note: "Wire format unknown (§6.3).",
    },
    Model {
        code: "A2693",
        name: "Anker Prime Charger",
        ports: &[],
        transport: Transport::Unknown,
        handshake: Handshake::Unknown,
        commands: CommandSet::SettingNames,
        adv_service: None,
        name_prefixes: &[],
        support: SupportLevel::DetectOnly,
        note: "Wire format unknown (§6.3).",
    },
    Model {
        code: "A2697",
        name: "Anker Charger (140W)",
        ports: &[],
        transport: Transport::Unknown,
        handshake: Handshake::Unknown,
        commands: CommandSet::SettingNames,
        adv_service: None,
        name_prefixes: &[],
        support: SupportLevel::DetectOnly,
        note: "Wire format unknown (§6.3).",
    },
];

/// The A2687, the one supported model.
pub fn a2687() -> &'static Model {
    Model::by_code("A2687").expect("A2687 is in the registry")
}

/// What an advert says about the device that sent it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Advert {
    /// The advert identifies this model.
    Model(&'static Model),
    /// It advertises an Anker service (`0xFF09` or `0x2215`), but nothing in
    /// it names the model. `0xFF09` is shared by the whole 8c85 family and by
    /// other Anker products (power stations), so such a device is never
    /// treated as an A2687.
    UnknownAnker,
}

impl Advert {
    pub fn model(self) -> Option<&'static Model> {
        match self {
            Advert::Model(m) => Some(m),
            Advert::UnknownAnker => None,
        }
    }
}

/// Identify a device from the 16-bit service UUIDs it advertises and its
/// advertised name. Returns `None` for a device that advertises no Anker
/// service.
///
/// - A name prefix that belongs to one model identifies it (with `0xFF09`).
/// - `0x2215` alone identifies the A1340, the only model known to use it.
/// - Anything else with `0xFF09` is [`Advert::UnknownAnker`]: the A2345,
///   A91B2, A120J, and A25X7 advertise the same service, and their names are
///   unknown. A2687 firmware that advertises a generic name (public sources
///   report "Charging") also lands here; such a charger is identified from
///   the Anker account's device list instead.
pub fn identify_advert(services: &[u16], name: Option<&str>) -> Option<Advert> {
    let ff09 = services.contains(&ADV_FF09);
    let s2215 = services.contains(&ADV_2215);
    if !ff09 && !s2215 {
        return None;
    }
    if let Some(name) = name {
        let by_name = MODELS
            .iter()
            .find(|m| m.matches_name(name) && m.adv_service.is_some_and(|s| services.contains(&s)));
        if let Some(m) = by_name {
            return Some(Advert::Model(m));
        }
    }
    if s2215 && !ff09 {
        let only: Vec<&Model> = MODELS
            .iter()
            .filter(|m| m.adv_service == Some(ADV_2215))
            .collect();
        if let [m] = only.as_slice() {
            return Some(Advert::Model(m));
        }
    }
    Some(Advert::UnknownAnker)
}

/// Where a model identification came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clue {
    /// The model code ("PN"), e.g. from the Anker account's device list.
    Pn,
    /// The serial number from the handshake's basic info (`00 29` `A4`),
    /// by its prefix (AQLD, ASHD for the A2687).
    Serial,
    /// The name the device advertises, by its prefix.
    AdvertName,
}

impl fmt::Display for Clue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Clue::Pn => "model code",
            Clue::Serial => "serial number",
            Clue::AdvertName => "advertised name",
        })
    }
}

/// What a connected device's session says about its model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Identity {
    /// Every clue that names a model names this one; `from` lists them.
    Model {
        model: &'static Model,
        from: Vec<Clue>,
    },
    /// A model code that is not in the registry: a model, but not one this
    /// project knows.
    Unlisted(String),
    /// The clues name different models.
    Conflict(Vec<(Clue, &'static Model)>),
    /// Nothing names a model: an unknown serial prefix, a generic advert
    /// name ("Charging") and no model code.
    Unknown,
}

impl Identity {
    /// The model, if exactly one was identified.
    pub fn model(&self) -> Option<&'static Model> {
        match self {
            Identity::Model { model, .. } => Some(model),
            _ => None,
        }
    }

    /// Whether some clue positively names a model other than `code`.
    pub fn names_other_than(&self, code: &str) -> bool {
        match self {
            Identity::Model { model, .. } => model.code != code,
            Identity::Unlisted(_) => true,
            Identity::Conflict(c) => c.iter().any(|(_, m)| m.code != code),
            Identity::Unknown => false,
        }
    }
}

/// Identify a connected device from what the session knows: the model code
/// if one is known, the serial number from basic info and the advertised
/// name. A serial or name matches a model by its prefix
/// ([`Model::name_prefixes`]; the A2687 advertises its serial). A clue that
/// matches no model says nothing; a model code that is not in the registry
/// is [`Identity::Unlisted`].
pub fn identify_device(
    pn: Option<&str>,
    serial: Option<&str>,
    advert_name: Option<&str>,
) -> Identity {
    let mut found: Vec<(Clue, &'static Model)> = Vec::new();
    if let Some(pn) = pn.map(str::trim).filter(|p| !p.is_empty()) {
        match Model::by_code(pn) {
            Some(m) => found.push((Clue::Pn, m)),
            None => return Identity::Unlisted(pn.to_ascii_uppercase()),
        }
    }
    for (clue, text) in [(Clue::Serial, serial), (Clue::AdvertName, advert_name)] {
        if let Some(text) = text {
            if let Some(m) = MODELS.iter().find(|m| m.matches_name(text)) {
                found.push((clue, m));
            }
        }
    }
    match found.first() {
        None => Identity::Unknown,
        Some((_, first)) if found.iter().all(|(_, m)| m.code == first.code) => Identity::Model {
            model: first,
            from: found.iter().map(|(c, _)| *c).collect(),
        },
        Some(_) => Identity::Conflict(found),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn devices() {
        // The user's charger.
        let id = identify_device(None, Some("AQLDJW61G20701274"), Some("Charging"));
        assert_eq!(id.model().map(|m| m.code), Some("A2687"));
        assert_eq!(id.model().map(|m| m.support), Some(SupportLevel::Supported));
        assert_eq!(
            id,
            Identity::Model {
                model: a2687(),
                from: vec![Clue::Serial]
            }
        );
        // Public A2687 captures; the advert name alone.
        let id = identify_device(None, None, Some("ASHDJVV1F52301602"));
        assert_eq!(id.model().map(|m| m.code), Some("A2687"));
        let id = identify_device(Some("a2687"), Some("AQLD1"), Some("AQLD1"));
        assert_eq!(
            id,
            Identity::Model {
                model: a2687(),
                from: vec![Clue::Pn, Clue::Serial, Clue::AdvertName]
            }
        );
        // Nothing names a model.
        for (serial, name) in [
            (None, None),
            (Some("ZZZZ123"), Some("Charging")),
            (Some(""), Some("")),
        ] {
            assert_eq!(identify_device(None, serial, name), Identity::Unknown);
            assert!(!identify_device(None, serial, name).names_other_than("A2687"));
        }
        // A model code wins over nothing and conflicts with an A2687 serial.
        let id = identify_device(Some("A2345"), Some("ZZZZ"), None);
        assert_eq!(id.model().map(|m| m.code), Some("A2345"));
        assert!(id.names_other_than("A2687"));
        let id = identify_device(Some("A2345"), Some("AQLDJW61G20701274"), None);
        assert!(matches!(id, Identity::Conflict(ref c) if c.len() == 2));
        assert!(id.names_other_than("A2687"));
        assert_eq!(id.model(), None);
        // A code the registry does not know.
        let id = identify_device(Some(" a9999 "), Some("AQLD1"), None);
        assert_eq!(id, Identity::Unlisted("A9999".into()));
        assert!(id.names_other_than("A2687"));
    }

    #[test]
    fn codes_are_unique_and_found() {
        let codes: BTreeSet<_> = MODELS.iter().map(|m| m.code).collect();
        assert_eq!(codes.len(), MODELS.len());
        for m in MODELS {
            assert_eq!(Model::by_code(m.code), Some(m));
            assert_eq!(Model::by_code(&m.code.to_lowercase()), Some(m));
            assert_eq!(Model::by_code(&format!(" {} ", m.code)), Some(m));
        }
        assert_eq!(Model::by_code("A9999"), None);
        assert_eq!(Model::by_code(""), None);
    }

    #[test]
    fn only_the_a2687_is_supported() {
        let supported: Vec<_> = MODELS
            .iter()
            .filter(|m| m.support == SupportLevel::Supported)
            .map(|m| m.code)
            .collect();
        assert_eq!(supported, ["A2687"]);
        for m in MODELS.iter().filter(|m| m.code != "A2687") {
            assert!(!m.support.allows_writes(), "{}", m.code);
        }
        assert_eq!(a2687().ports, ["C1", "C2", "C3"]);
    }

    /// No model with an unverified handshake may be connected to.
    #[test]
    fn unverified_handshakes_are_detect_only() {
        for m in MODELS {
            if m.handshake != Handshake::SecureEcdh {
                assert_eq!(m.support, SupportLevel::DetectOnly, "{}", m.code);
                assert!(!m.support.allows_connect(), "{}", m.code);
            }
        }
    }

    #[test]
    fn levels() {
        assert!(SupportLevel::Supported.allows_writes());
        assert!(SupportLevel::Supported.allows_connect());
        assert!(!SupportLevel::ReadOnlyUntested.allows_writes());
        assert!(SupportLevel::ReadOnlyUntested.allows_connect());
        assert!(!SupportLevel::DetectOnly.allows_writes());
        assert!(!SupportLevel::DetectOnly.allows_connect());
        assert_eq!(
            SupportLevel::ReadOnlyUntested.to_string(),
            "Untested model: read only"
        );
    }

    #[test]
    fn transports_match_adverts() {
        for m in MODELS {
            match m.transport {
                Transport::Gatt8c85 => assert_eq!(m.adv_service, Some(ADV_FF09), "{}", m.code),
                Transport::Gatt2215 => assert_eq!(m.adv_service, Some(ADV_2215), "{}", m.code),
                Transport::Unknown => assert_eq!(m.adv_service, None, "{}", m.code),
            }
        }
    }

    #[test]
    fn port_lists() {
        let ports = |c| Model::by_code(c).unwrap().ports.len();
        assert_eq!(ports("A2687"), 3);
        assert_eq!(ports("A2345"), 6);
        assert_eq!(ports("A91B2"), 8);
        assert_eq!(ports("A1340"), 3);
    }

    #[test]
    fn adverts() {
        let a = identify_advert(&[ADV_FF09], Some("AQLDJW61G20701274"));
        assert_eq!(a.and_then(Advert::model).map(|m| m.code), Some("A2687"));
        let a = identify_advert(&[ADV_FF09], Some("ashdjvv1f52301602"));
        assert_eq!(a.and_then(Advert::model).map(|m| m.code), Some("A2687"));
        // A generic or unknown name: never taken for an A2687.
        for name in [Some("Charging"), Some("ZZZZ123"), Some(""), None] {
            assert_eq!(
                identify_advert(&[ADV_FF09], name),
                Some(Advert::UnknownAnker),
                "{name:?}"
            );
        }
        // An A2687 serial on the A1340's service is not an A2687.
        assert_eq!(
            identify_advert(&[ADV_2215], Some("AQLDJW1"))
                .and_then(Advert::model)
                .map(|m| m.code),
            Some("A1340")
        );
        assert_eq!(
            identify_advert(&[0x180F, ADV_2215], None)
                .and_then(Advert::model)
                .map(|m| m.code),
            Some("A1340")
        );
        // Both services: ambiguous.
        assert_eq!(
            identify_advert(&[ADV_FF09, ADV_2215], Some("X")),
            Some(Advert::UnknownAnker)
        );
        assert_eq!(identify_advert(&[0x180F], Some("AQLDJW1")), None);
        assert_eq!(identify_advert(&[], None), None);
    }
}
