//! Persistent default user ID under `$XDG_STATE_HOME/prime-probe` (or
//! `~/.local/state/prime-probe`).

use rand::Rng;
use std::path::PathBuf;

pub fn state_dir() -> Option<PathBuf> {
    if let Some(x) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(x).join("prime-probe"));
    }
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|h| PathBuf::from(h).join(".local/state/prime-probe"))
}

/// 40 lowercase hex characters: the shape of an Anker account ID.
pub fn random_user_id() -> String {
    let mut rng = rand::thread_rng();
    (0..40)
        .map(|_| format!("{:x}", rng.gen_range(0..16u8)))
        .collect()
}

pub enum UserIdSource {
    Saved(PathBuf),
    Generated(PathBuf),
    /// Generated but could not be saved.
    Ephemeral(String),
}

/// Load the saved ID or create and save one.
pub fn default_user_id() -> (String, UserIdSource) {
    let Some(dir) = state_dir() else {
        return (
            random_user_id(),
            UserIdSource::Ephemeral("no XDG_STATE_HOME or HOME".into()),
        );
    };
    let file = dir.join("user-id");
    if let Ok(s) = std::fs::read_to_string(&file) {
        let s = s.trim().to_string();
        if !s.is_empty() {
            return (s, UserIdSource::Saved(file));
        }
    }
    let id = random_user_id();
    match std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&file, format!("{id}\n"))) {
        Ok(()) => (id, UserIdSource::Generated(file)),
        Err(e) => (
            id,
            UserIdSource::Ephemeral(format!("could not save to {}: {e}", file.display())),
        ),
    }
}

/// `abcd…wxyz (40 chars)` for the summary block.
pub fn mask(id: &str) -> String {
    let n = id.chars().count();
    if n <= 10 {
        return format!("{} chars", n);
    }
    let head: String = id.chars().take(4).collect();
    let tail: String = id.chars().skip(n - 4).collect();
    format!("{head}...{tail} ({n} chars)")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_id_shape() {
        let a = random_user_id();
        assert_eq!(a.len(), 40);
        assert!(a
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_ne!(a, random_user_id());
    }

    #[test]
    fn masking() {
        assert_eq!(
            mask("0123456789abcdef0123456789abcdef01234567"),
            "0123...4567 (40 chars)"
        );
        assert_eq!(mask("short"), "5 chars");
    }
}
