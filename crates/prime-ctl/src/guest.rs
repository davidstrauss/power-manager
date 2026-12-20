//! The saved guest ID: `$XDG_STATE_HOME/prime-ctl/guest-id` (mode 0600).

use prime_proto::account::GuestIdStore;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

pub struct FileStore {
    path: PathBuf,
}

impl FileStore {
    pub fn new(dir: &Path) -> Self {
        FileStore {
            path: dir.join("guest-id"),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// `$XDG_STATE_HOME/prime-ctl`, else `~/.local/state/prime-ctl`.
pub fn state_dir() -> Result<PathBuf, String> {
    if let Some(x) = std::env::var_os("XDG_STATE_HOME").filter(|x| !x.is_empty()) {
        return Ok(PathBuf::from(x).join("prime-ctl"));
    }
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .ok_or("neither XDG_STATE_HOME nor HOME is set")?;
    Ok(PathBuf::from(home).join(".local/state/prime-ctl"))
}

impl GuestIdStore for FileStore {
    type Error = String;

    fn load(&mut self) -> Result<Option<String>, String> {
        match fs::read_to_string(&self.path) {
            Ok(s) => Ok(Some(s.trim().to_string())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("cannot read {}: {e}", self.path.display())),
        }
    }

    fn save(&mut self, id: &str) -> Result<(), String> {
        if let Some(dir) = self.path.parent() {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        }
        let tmp = self.path.with_extension("tmp");
        let _ = fs::remove_file(&tmp);
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
        writeln!(f, "{id}").map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
        fs::rename(&tmp, &self.path)
            .map_err(|e| format!("cannot write {}: {e}", self.path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prime_proto::account::{guest_id, is_account_id, GuestIdSource};
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn file_store_round_trip() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("prime-ctl");
        let mut s = FileStore::new(&dir);
        assert_eq!(s.load().unwrap(), None);
        let (a, src) = guest_id(&mut s, &mut rand::rngs::OsRng).unwrap();
        assert_eq!(src, GuestIdSource::Created);
        assert!(is_account_id(&a));
        let mode = fs::metadata(s.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let mut again = FileStore::new(&dir);
        let (b, src) = guest_id(&mut again, &mut rand::rngs::OsRng).unwrap();
        assert_eq!((b, src), (a, GuestIdSource::Stored));
    }
}
