//! Errors, with a human hint for each failure mode.

use std::fmt;

/// Anything that can go wrong talking to Anker's cloud or the firmware CDN.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Non-2xx HTTP status. `api` is Anker's `{code,msg}` if the body had one.
    #[error("HTTP {status} from {method} {url}{}", api.as_ref().map(|a| format!(" ({a})")).unwrap_or_default())]
    Http {
        method: String,
        url: String,
        status: u16,
        api: Option<Box<ApiError>>,
        /// Response body (truncated), for diagnostics.
        body: String,
    },
    /// HTTP 200 but Anker's envelope has `code != 0`.
    #[error("Anker API error on {url}: {api}")]
    Api { url: String, api: Box<ApiError> },
    /// The request never got a response (DNS, TLS, timeout, ...).
    #[error("request to {url} failed: {source}")]
    Transport {
        url: String,
        #[source]
        source: reqwest::Error,
    },
    /// The response was not the JSON we expected.
    #[error("unexpected response from {url}: {detail}")]
    Decode {
        url: String,
        detail: String,
        body: String,
    },
    /// No session, or the session has expired.
    #[error("{0}")]
    NotLoggedIn(String),
    /// A downloaded file failed size or MD5 verification.
    #[error("integrity check failed for {url}: {detail}")]
    Integrity { url: String, detail: String },
    /// Refused to act (bad URL, bad input).
    #[error("{0}")]
    Invalid(String),
    #[error("I/O error on {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
}

/// Anker's error envelope: `{"code": 26108, "msg": "...", "trace_id": "..."}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    pub code: i64,
    pub msg: String,
    pub trace_id: Option<String>,
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "code {}: {}", self.code, self.msg)?;
        if let Some(t) = &self.trace_id {
            write!(f, " [trace_id {t}]")?;
        }
        Ok(())
    }
}

impl ApiError {
    /// What to try for a known Anker error code (codes as catalogued by
    /// anker-solix-api's `errors.py`; meanings partly inferred there).
    pub fn hint(&self) -> Option<&'static str> {
        Some(match self.code {
            401 | 403 | 26084 => "the token was rejected or kicked out; run `anker-fw login` again",
            429 => "rate limited; wait a minute and retry",
            997 | 998 | 502 | 504 => "network or gateway problem; retry later",
            999 => "Anker server error; retry later, or try the other region",
            10000 | 10003 | 10007 => {
                "Anker rejected the request parameters; rerun with -v and report the output"
            }
            10004 => "item not found (wrong serial number, or the device is on the other region)",
            21105 => "server busy; retry later",
            26050..=26055 => {
                "Anker wants an e-mail verification code for this login; log in once in the official app on this network, then retry"
            }
            26070 => "the server rejected our ECDH public key; report this with -v output",
            26108 | 26156 => {
                "wrong e-mail or password (or the account is on the other region: try --region eu / --region com)"
            }
            100053 => "too many attempts; wait before retrying",
            160003 => "no permission: only the device owner's account can do this",
            _ => return None,
        })
    }
}

impl Error {
    /// Anker's code/message, if the failure carried one.
    pub fn api(&self) -> Option<&ApiError> {
        match self {
            Error::Http { api, .. } => api.as_deref(),
            Error::Api { api, .. } => Some(api),
            _ => None,
        }
    }

    /// What the user should try next.
    pub fn hint(&self) -> String {
        if let Some(h) = self.api().and_then(ApiError::hint) {
            return h.to_string();
        }
        match self {
            Error::Http { status: 401, .. } | Error::Http { status: 403, .. } => {
                "unauthorized: the session token is missing, expired or for the other region; run `anker-fw login` (check --region)".into()
            }
            Error::Http { status: 404, .. } => {
                "endpoint or object not found; check the serial number and region, rerun with -v".into()
            }
            Error::Http { status: 429, .. } => "rate limited; wait a minute and retry".into(),
            Error::Http { status, .. } if *status >= 500 => {
                "Anker server error; retry later or try the other region".into()
            }
            Error::Http { .. } | Error::Api { .. } => {
                "rerun with -v and send the output (tokens are redacted)".into()
            }
            Error::Transport { .. } => {
                "check network/DNS/proxy and the system clock (TLS needs a correct date)".into()
            }
            Error::Decode { .. } => {
                "Anker answered in an unexpected shape; rerun with -v and send the output".into()
            }
            Error::NotLoggedIn(_) => "run `anker-fw login` first".into(),
            Error::Integrity { .. } => {
                "the download is corrupt or the metadata is stale; rerun `download` (nothing was kept)".into()
            }
            Error::Invalid(_) => "check the arguments".into(),
            Error::Io { .. } => "check the path exists and is writable".into(),
        }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints() {
        let e = Error::Api {
            url: "u".into(),
            api: Box::new(ApiError {
                code: 26108,
                msg: "bad".into(),
                trace_id: Some("t".into()),
            }),
        };
        assert!(e.hint().contains("wrong e-mail or password"));
        assert_eq!(
            e.to_string(),
            "Anker API error on u: code 26108: bad [trace_id t]"
        );
        let e = Error::Http {
            method: "POST".into(),
            url: "u".into(),
            status: 401,
            api: None,
            body: String::new(),
        };
        assert!(e.hint().contains("login"));
    }
}
