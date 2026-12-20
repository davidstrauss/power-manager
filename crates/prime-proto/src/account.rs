//! Account IDs for the `00 27` identity step.
//!
//! The charger accepts only the ID it is bound to (§12). That is the owner's
//! Anker account ID (40 lowercase hex characters, the login's `user_id`), or,
//! for "guest mode", an ID of the same shape that we generate ourselves and
//! bind to a freshly reset charger (§14).

use rand::RngCore;

/// Length of an Anker account ID.
pub const ACCOUNT_ID_LEN: usize = 40;

/// True for 40 lowercase hex characters.
pub fn is_account_id(s: &str) -> bool {
    s.len() == ACCOUNT_ID_LEN && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A new random ID with the shape of an Anker account ID.
pub fn generate_guest_id(rng: &mut impl RngCore) -> String {
    let mut b = [0u8; ACCOUNT_ID_LEN / 2];
    rng.fill_bytes(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Where a guest ID is kept. Implemented by the app (Secret Service) and the
/// command-line tool (a state file).
pub trait GuestIdStore {
    type Error;
    fn load(&mut self) -> Result<Option<String>, Self::Error>;
    fn save(&mut self, id: &str) -> Result<(), Self::Error>;
}

/// Whether [`guest_id`] returned a stored ID or made a new one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuestIdSource {
    Stored,
    Created,
}

/// The stored guest ID, or a new one that is saved first. A stored value that
/// is not a valid ID is replaced.
pub fn guest_id<S: GuestIdStore>(
    store: &mut S,
    rng: &mut impl RngCore,
) -> Result<(String, GuestIdSource), S::Error> {
    if let Some(id) = store.load()? {
        if is_account_id(&id) {
            return Ok((id, GuestIdSource::Stored));
        }
    }
    let id = generate_guest_id(rng);
    store.save(&id)?;
    Ok((id, GuestIdSource::Created))
}

/// `abcd…wxyz` for logs.
pub fn mask(id: &str) -> String {
    if id.len() <= 8 {
        return "*".repeat(id.len());
    }
    format!("{}…{}", &id[..4], &id[id.len() - 4..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::rngs::OsRng;

    #[derive(Default)]
    struct Mem {
        value: Option<String>,
        saves: usize,
    }

    impl GuestIdStore for Mem {
        type Error = ();
        fn load(&mut self) -> Result<Option<String>, ()> {
            Ok(self.value.clone())
        }
        fn save(&mut self, id: &str) -> Result<(), ()> {
            self.value = Some(id.into());
            self.saves += 1;
            Ok(())
        }
    }

    #[test]
    fn shape() {
        let id = generate_guest_id(&mut OsRng);
        assert!(is_account_id(&id), "{id}");
        assert_ne!(id, generate_guest_id(&mut OsRng));
        assert!(!is_account_id("ABCDEF0123456789abcdef0123456789abcdef01"));
        assert!(!is_account_id("abc"));
        assert!(is_account_id("8a2f6c0e5d1b4f37a9c2e8b1d0f3a6c45e7b9d21"));
    }

    #[test]
    fn created_once_then_reused() {
        let mut s = Mem::default();
        let (a, src) = guest_id(&mut s, &mut OsRng).unwrap();
        assert_eq!(src, GuestIdSource::Created);
        let (b, src) = guest_id(&mut s, &mut OsRng).unwrap();
        assert_eq!(src, GuestIdSource::Stored);
        assert_eq!(a, b);
        assert_eq!(s.saves, 1);
    }

    #[test]
    fn invalid_stored_value_is_replaced() {
        let mut s = Mem {
            value: Some("not an id".into()),
            saves: 0,
        };
        let (id, src) = guest_id(&mut s, &mut OsRng).unwrap();
        assert_eq!(src, GuestIdSource::Created);
        assert!(is_account_id(&id));
        assert_eq!(s.value.as_deref(), Some(id.as_str()));
    }

    #[test]
    fn masking() {
        assert_eq!(
            mask("8a2f6c0e5d1b4f37a9c2e8b1d0f3a6c45e7b9d21"),
            "8a2f…9d21"
        );
        assert_eq!(mask("abc"), "***");
    }
}
