//! What an upload's status read-back means (protocol doc §17).

use crate::firmware::compare_versions;
use prime_proto::screensaver::Current;
use std::cmp::Ordering;

/// The module firmware on which the public upload was tested (LYJW131,
/// silviot). silviot saw an upload on v0.0.3.7 finish without the picture
/// appearing.
pub const TESTED_MODULE: &str = "v0.0.5.2";

/// Whether a module version is older than the one the public upload was
/// tested on. `None` when it cannot be read.
pub fn module_older_than_tested(module: &str) -> Option<bool> {
    compare_versions(module, TESTED_MODULE).map(|o| o == Ordering::Less)
}

/// What status `E1` says after every chunk of picture `id` was
/// acknowledged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// `E1` moved from another picture to `id`: uploaded and on screen.
    Changed { from: u16, to: u16 },
    /// `E1` shows `id` (it may have shown it before).
    Shows,
    /// The status has no `E1`, so the picture cannot be confirmed.
    NoE1,
    /// `E1` still shows another picture.
    Other(Current),
}

impl Verdict {
    pub fn ok(&self) -> bool {
        matches!(self, Verdict::Changed { .. } | Verdict::Shows)
    }
}

pub fn verdict(id: u16, before: &Option<Current>, after: &Option<Current>) -> Verdict {
    match (before, after) {
        (_, None) => Verdict::NoE1,
        (Some(b), Some(a)) if a.id == id && b.id != id => Verdict::Changed {
            from: b.id,
            to: a.id,
        },
        (_, Some(a)) if a.id == id => Verdict::Shows,
        (_, Some(a)) => Verdict::Other(a.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cur(id: u16) -> Option<Current> {
        let mut raw = vec![0x80, 0x03];
        raw.extend_from_slice(&id.to_le_bytes());
        raw.extend_from_slice(&[0; 6]);
        Current::parse(&raw)
    }

    #[test]
    fn verdicts() {
        assert_eq!(
            verdict(1001, &cur(24551), &cur(1001)),
            Verdict::Changed {
                from: 24551,
                to: 1001
            }
        );
        assert_eq!(verdict(1001, &cur(1001), &cur(1001)), Verdict::Shows);
        assert_eq!(verdict(1001, &None, &cur(1001)), Verdict::Shows);
        assert!(matches!(verdict(1001, &cur(5), &cur(5)), Verdict::Other(c) if c.id == 5));
        assert_eq!(verdict(1001, &cur(5), &None), Verdict::NoE1);
        assert!(!Verdict::NoE1.ok());
    }

    #[test]
    fn module_versions() {
        assert_eq!(module_older_than_tested("v0.0.3.7"), Some(true));
        assert_eq!(module_older_than_tested("v0.0.5.2"), Some(false));
        assert_eq!(module_older_than_tested("?"), None);
    }
}
