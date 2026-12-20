//! The guest terminal ID (`guest.json`, mode 0600): what the Anker app gets
//! from `/passport/terminal_id` when nobody is signed in, and then sends as
//! `X-Terminal-ID` on every request. Kept so repeated `--guest` runs reuse
//! one ID instead of asking for a new one each time.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::session;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Guest {
    pub terminal_id: String,
    /// Unix seconds.
    pub created_at: i64,
}

pub fn guest_path(dir: &Path) -> PathBuf {
    dir.join("guest.json")
}

pub fn load(dir: &Path) -> Result<Option<Guest>, String> {
    let p = guest_path(dir);
    match fs::read(&p) {
        Ok(b) => serde_json::from_slice::<Guest>(&b)
            .map(|g| Some(g).filter(|g| !g.terminal_id.is_empty()))
            .map_err(|e| format!("{} is unreadable ({e}); delete it", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read {}: {e}", p.display())),
    }
}

pub fn save(dir: &Path, g: &Guest) -> Result<PathBuf, String> {
    let data = serde_json::to_vec_pretty(g).expect("guest state serializes");
    session::write_private(dir, "guest.json", &data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn roundtrip_and_mode() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("anker-fw");
        assert_eq!(load(&dir).unwrap(), None);
        let g = Guest {
            terminal_id: "00000000-1111-4222-8333-444444444444".into(),
            created_at: 7,
        };
        let p = save(&dir, &g).unwrap();
        assert_eq!(p, guest_path(&dir));
        let mode = fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(load(&dir).unwrap(), Some(g));
        // An empty ID counts as none.
        fs::write(&p, br#"{"terminal_id":"","created_at":1}"#).unwrap();
        assert_eq!(load(&dir).unwrap(), None);
        fs::write(&p, b"nope").unwrap();
        assert!(load(&dir).is_err());
    }
}
