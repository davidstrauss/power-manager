//! The model check: after the handshake and before any request that is not
//! a status read, [`crate::connect`] identifies the device's model
//! ([`prime_proto::models::identify_device`]) and asks [`decide`] whether the
//! subcommand may go on.
//!
//! * Read-only connections (`status` and the dry runs) go on with any
//!   model; the model and its support level are printed.
//! * Every other subcommand needs a model the registry marks `Supported`,
//!   today only the A2687.
//! * A device nothing identifies is refused unless `--assume-a2687` is
//!   given; the flag never overrides a device identified as another model.

use crate::safety::Kind;
use prime_proto::models::{a2687, Identity, Model};

/// Whether a connection may go on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Read-only, or a `Supported` model.
    Allow,
    /// An unidentified device taken for an A2687 because of
    /// `--assume-a2687`: go on with a warning.
    Assumed,
    /// Send nothing more; the message says why.
    Refuse(String),
}

/// The warning printed for [`Decision::Assumed`].
pub const ASSUMED_WARNING: &str = "warning: the model could not be identified; --assume-a2687 \
treats it as an A2687. Writing to any other model may do anything, including damage it.";

/// "A2345 (Anker Prime Charger, 250W)": the code and the name, without
/// nested parentheses.
pub fn describe(m: &Model) -> String {
    let name = match m.name.split_once(" (") {
        Some((head, tail)) => format!("{head}, {}", tail.trim_end_matches(')')),
        None => m.name.to_string(),
    };
    format!("{} ({name})", m.code)
}

/// One line for the user: what the session says the device is.
pub fn summary(id: &Identity) -> String {
    match id {
        Identity::Model { model, from } => {
            let clues: Vec<String> = from.iter().map(|c| c.to_string()).collect();
            format!(
                "model: {}, {} (from its {})",
                describe(model),
                model.support,
                clues.join(" and ")
            )
        }
        Identity::Unlisted(pn) => format!("model: {pn}, not in prime-ctl's model list"),
        Identity::Conflict(c) => {
            let parts: Vec<String> = c
                .iter()
                .map(|(clue, m)| format!("its {clue} says {}", m.code))
                .collect();
            format!("model: unclear ({})", parts.join(", "))
        }
        Identity::Unknown => "model: unidentified (neither the serial number nor the \
                              advertised name matches a known model)"
            .into(),
    }
}

/// Decide whether a connection of kind `kind` may go on with a device
/// identified as `id`. Pure: the tests cover every kind and every case.
pub fn decide(id: &Identity, kind: Kind, assume_a2687: bool) -> Decision {
    if kind.is_read_only() {
        return Decision::Allow;
    }
    let only = a2687();
    let refuse = |why: String| {
        let mut msg = format!(
            "{why}: prime-ctl writes only to the {}. `{}` was refused; nothing was sent after \
             the handshake.",
            only.code,
            kind.name()
        );
        if assume_a2687 && id.names_other_than(only.code) {
            msg.push_str(" --assume-a2687 does not override a device identified as another model.");
        }
        msg
    };
    match id {
        Identity::Model { model, .. } if model.support.allows_writes() => Decision::Allow,
        Identity::Model { model, .. } => {
            Decision::Refuse(refuse(format!("{} is not supported yet", describe(model))))
        }
        Identity::Unlisted(pn) => Decision::Refuse(refuse(format!(
            "the device reports model code {pn}, which prime-ctl does not know"
        ))),
        Identity::Conflict(c) => {
            let parts: Vec<String> = c
                .iter()
                .map(|(clue, m)| format!("its {clue} says {}", m.code))
                .collect();
            Decision::Refuse(refuse(format!(
                "the device's model is unclear ({})",
                parts.join(", ")
            )))
        }
        Identity::Unknown if assume_a2687 => Decision::Assumed,
        Identity::Unknown => Decision::Refuse(format!(
            "{}\nIf this is an A2687 that reports an unknown serial prefix, re-run with \
             --assume-a2687.",
            refuse(format!(
                "the model could not be identified (an A2687's serial number starts with {})",
                only.name_prefixes.join(" or ")
            ))
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prime_proto::models::{identify_device, Clue, SupportLevel, MODELS};

    fn identified(code: &str) -> Identity {
        Identity::Model {
            model: Model::by_code(code).unwrap(),
            from: vec![Clue::Pn],
        }
    }

    fn refused(d: &Decision) -> &str {
        match d {
            Decision::Refuse(m) => m,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    /// The user's charger passes every subcommand.
    #[test]
    fn the_users_charger_is_supported() {
        let id = identify_device(None, Some("AQLDJW61G20701274"), Some("Charging"));
        assert_eq!(id.model().map(|m| m.code), Some("A2687"));
        assert_eq!(id.model().map(|m| m.support), Some(SupportLevel::Supported));
        for k in Kind::ALL {
            for flag in [false, true] {
                assert_eq!(decide(&id, k, flag), Decision::Allow, "{k:?} {flag}");
            }
        }
        assert_eq!(
            summary(&id),
            "model: A2687 (Anker Prime Charger, 160W), Supported (from its serial number)"
        );
    }

    /// Every model at every level, with every subcommand, with and without
    /// the flag: read-only always goes on, writes only on `Supported`.
    #[test]
    fn every_model_and_every_subcommand() {
        for m in MODELS {
            let id = identified(m.code);
            for k in Kind::ALL {
                for flag in [false, true] {
                    let d = decide(&id, k, flag);
                    if k.is_read_only() || m.support == SupportLevel::Supported {
                        assert_eq!(d, Decision::Allow, "{} {k:?} {flag}", m.code);
                        continue;
                    }
                    let msg = refused(&d);
                    assert!(
                        msg.starts_with(&format!("{} is not supported yet: ", describe(m))),
                        "{msg}"
                    );
                    assert!(msg.contains("prime-ctl writes only to the A2687"));
                    assert!(msg.contains(&format!("`{}` was refused", k.name())));
                    assert_eq!(
                        msg.contains("--assume-a2687 does not override"),
                        flag,
                        "{msg}"
                    );
                }
            }
        }
    }

    /// Every support level, whatever the registry holds today.
    #[test]
    fn every_level() {
        for level in [
            SupportLevel::Supported,
            SupportLevel::ReadOnlyUntested,
            SupportLevel::DetectOnly,
        ] {
            let model: &'static Model = Box::leak(Box::new(Model {
                code: "A0000",
                support: level,
                ..*a2687()
            }));
            let id = Identity::Model {
                model,
                from: vec![Clue::Serial],
            };
            for k in Kind::ALL {
                let allowed = matches!(decide(&id, k, false), Decision::Allow);
                assert_eq!(
                    allowed,
                    k.is_read_only() || level == SupportLevel::Supported,
                    "{level:?} {k:?}"
                );
            }
        }
    }

    #[test]
    fn the_message_users_see() {
        let d = decide(&identified("A2345"), Kind::Brightness, false);
        assert_eq!(
            refused(&d),
            "A2345 (Anker Prime Charger, 250W) is not supported yet: prime-ctl writes only to \
             the A2687. `brightness` was refused; nothing was sent after the handshake."
        );
    }

    #[test]
    fn unidentified_needs_the_flag() {
        let id = Identity::Unknown;
        for k in Kind::ALL {
            if k.is_read_only() {
                assert_eq!(decide(&id, k, false), Decision::Allow);
                assert_eq!(decide(&id, k, true), Decision::Allow);
            } else {
                let d = decide(&id, k, false);
                let msg = refused(&d);
                assert!(msg.contains("could not be identified"), "{msg}");
                assert!(msg.contains("AQLD or ASHD"), "{msg}");
                assert!(msg.contains("re-run with --assume-a2687"), "{msg}");
                assert_eq!(decide(&id, k, true), Decision::Assumed, "{k:?}");
            }
        }
    }

    /// The flag never overrides a positive identification of another model,
    /// an unknown model code, or clues that disagree.
    #[test]
    fn the_flag_never_overrides_another_model() {
        let conflict = identify_device(Some("A2345"), Some("AQLDJW61G20701274"), None);
        assert!(matches!(conflict, Identity::Conflict(_)));
        let unlisted = identify_device(Some("A9999"), Some("AQLDJW61G20701274"), None);
        for id in [identified("A2345"), identified("A1340"), conflict, unlisted] {
            for k in Kind::ALL.into_iter().filter(|k| !k.is_read_only()) {
                let d = decide(&id, k, true);
                assert!(
                    refused(&d).contains("--assume-a2687 does not override"),
                    "{id:?} {k:?}"
                );
            }
        }
    }

    #[test]
    fn summaries() {
        assert!(summary(&identified("A2345")).contains("Not supported yet"));
        assert!(summary(&Identity::Unknown).contains("unidentified"));
        assert!(summary(&Identity::Unlisted("A9999".into())).contains("A9999"));
    }
}
