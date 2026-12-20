//! The saved login (`session.json`, mode 0600).

use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anker_cloud::{ClientInfo, Credentials, Region};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Session {
    pub region: Region,
    pub country: String,
    pub email: String,
    /// Account ID.
    pub user_id: String,
    pub auth_token: String,
    /// Unix seconds.
    pub token_expires_at: Option<i64>,
    pub nick_name: Option<String>,
    /// Our terminal id (`Openudid`), random per login.
    pub openudid: String,
    pub model_type: String,
    /// Unix seconds.
    pub created_at: i64,
}

impl Session {
    pub fn credentials(&self) -> Credentials {
        Credentials {
            user_id: self.user_id.clone(),
            auth_token: self.auth_token.clone(),
        }
    }

    pub fn client_info(&self) -> ClientInfo {
        let mut info = ClientInfo::new(self.region, &self.country, &self.openudid);
        info.model_type = self.model_type.clone();
        info
    }

    /// `Some(expiry)` if the token has expired (or expires within a minute).
    pub fn expired(&self, now: i64) -> Option<i64> {
        self.token_expires_at.filter(|t| *t - 60 <= now)
    }
}

/// `--state-dir`, else `$XDG_STATE_HOME/anker-fw`, else `~/.local/state/anker-fw`.
pub fn state_dir(explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        return Ok(p.to_path_buf());
    }
    if let Some(x) = std::env::var_os("XDG_STATE_HOME").filter(|x| !x.is_empty()) {
        return Ok(PathBuf::from(x).join("anker-fw"));
    }
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .ok_or("neither XDG_STATE_HOME nor HOME is set; pass --state-dir")?;
    Ok(PathBuf::from(home).join(".local/state/anker-fw"))
}

pub fn session_path(dir: &Path) -> PathBuf {
    dir.join("session.json")
}

pub fn load(dir: &Path) -> Result<Option<Session>, String> {
    let p = session_path(dir);
    match fs::read(&p) {
        Ok(b) => serde_json::from_slice(&b).map(Some).map_err(|e| {
            format!(
                "{} is unreadable ({e}); run `anker-fw logout` then `login`",
                p.display()
            )
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read {}: {e}", p.display())),
    }
}

/// Write atomically with mode 0600 in a 0700 directory.
pub fn save(dir: &Path, s: &Session) -> Result<PathBuf, String> {
    let data = serde_json::to_vec_pretty(s).expect("session serializes");
    write_private(dir, "session.json", &data)
}

/// Write `dir/name` atomically with mode 0600, creating `dir` with mode 0700.
pub fn write_private(dir: &Path, name: &str, data: &[u8]) -> Result<PathBuf, String> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let p = dir.join(name);
    let tmp = dir.join(format!(".{name}.tmp"));
    let _ = fs::remove_file(&tmp);
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    f.write_all(data)
        .and_then(|_| f.sync_all())
        .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("cannot chmod {}: {e}", tmp.display()))?;
    fs::rename(&tmp, &p).map_err(|e| format!("cannot write {}: {e}", p.display()))?;
    Ok(p)
}

/// Returns whether a session file existed.
pub fn remove(dir: &Path) -> Result<bool, String> {
    let p = session_path(dir);
    match fs::remove_file(&p) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("cannot remove {}: {e}", p.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Session {
        Session {
            region: Region::Com,
            country: "US".into(),
            email: "a@b.c".into(),
            user_id: "uid".into(),
            auth_token: "tok".into(),
            token_expires_at: Some(1000),
            nick_name: None,
            openudid: "x".into(),
            model_type: "DESKTOP".into(),
            created_at: 1,
        }
    }

    #[test]
    fn roundtrip_and_mode() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("anker-fw");
        assert_eq!(load(&dir).unwrap(), None);
        let p = save(&dir, &sample()).unwrap();
        let mode = fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let dmode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dmode, 0o700);
        assert_eq!(load(&dir).unwrap(), Some(sample()));
        // overwrite works
        save(&dir, &sample()).unwrap();
        assert!(remove(&dir).unwrap());
        assert!(!remove(&dir).unwrap());
    }

    #[test]
    fn expiry() {
        let s = sample();
        assert_eq!(s.expired(0), None);
        assert_eq!(s.expired(950), Some(1000));
        assert_eq!(s.expired(2000), Some(1000));
    }

    #[test]
    fn explicit_state_dir() {
        assert_eq!(
            state_dir(Some(Path::new("/x/y"))).unwrap(),
            PathBuf::from("/x/y")
        );
    }
}
