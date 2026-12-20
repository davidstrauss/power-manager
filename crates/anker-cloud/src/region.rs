//! Server region selection.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Which ankerpower-api deployment to talk to.
///
/// Anker runs two hosts. Accounts live on one of
/// them; logging in against the wrong one may succeed but show no devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Region {
    /// `https://ankerpower-api.anker.com` (Americas, Asia-Pacific, ...).
    Com,
    /// `https://ankerpower-api-eu.anker.com` (Europe).
    Eu,
}

/// Countries anker-solix-api assigns to the `com` server. Everything else
/// defaults to `eu` there; we keep the same rule.
const COM_COUNTRIES: &[&str] = &[
    "DZ", "LB", "SY", "EG", "LY", "TN", "MA", "JO", "PS", "AR", "AU", "BR", "HK", "IN", "MX", "NG",
    "NZ", "RU", "ZA", "KR", "TW", "US", "CA",
];

impl Region {
    pub fn base_url(self) -> &'static str {
        match self {
            Region::Com => "https://ankerpower-api.anker.com",
            Region::Eu => "https://ankerpower-api-eu.anker.com",
        }
    }

    /// Guess the region from an ISO 3166 alpha-2 country code.
    pub fn for_country(country: &str) -> Region {
        if COM_COUNTRIES.contains(&country.to_ascii_uppercase().as_str()) {
            Region::Com
        } else {
            Region::Eu
        }
    }

    /// A plausible default country for the region, used when the user gives none.
    pub fn default_country(self) -> &'static str {
        match self {
            Region::Com => "US",
            Region::Eu => "DE",
        }
    }

    pub fn other(self) -> Region {
        match self {
            Region::Com => Region::Eu,
            Region::Eu => Region::Com,
        }
    }
}

impl fmt::Display for Region {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Region::Com => "com",
            Region::Eu => "eu",
        })
    }
}

impl FromStr for Region {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "com" | "us" | "global" => Ok(Region::Com),
            "eu" => Ok(Region::Eu),
            other => Err(format!("unknown region {other:?} (use com or eu)")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts() {
        assert_eq!(Region::Com.base_url(), "https://ankerpower-api.anker.com");
        assert_eq!(Region::Eu.base_url(), "https://ankerpower-api-eu.anker.com");
    }

    #[test]
    fn country_mapping() {
        assert_eq!(Region::for_country("us"), Region::Com);
        assert_eq!(Region::for_country("DE"), Region::Eu);
        assert_eq!(Region::for_country("FR"), Region::Eu);
        assert_eq!("eu".parse::<Region>().unwrap(), Region::Eu);
        assert!("mars".parse::<Region>().is_err());
    }
}
