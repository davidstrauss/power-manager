//! The HTTP client. Every call here is a read (login creates a token and
//! `request_terminal_id` a guest ID; nothing else changes server state).

use std::time::Duration;

use serde_json::Value;

use crate::crypto::LoginCrypto;
use crate::error::{Error, Result};
use crate::model::{self, Device, LoginInfo, OtaUpdate};
use crate::redact;
use crate::request::{self, Auth, ClientInfo, Credentials, OtaCheckParams, RequestSpec};

/// Receives diagnostic lines (requests and responses, secrets masked).
pub type TraceFn = Box<dyn Fn(&str) + Send + Sync>;

pub struct AnkerClient {
    http: reqwest::Client,
    info: ClientInfo,
    auth: Option<Auth>,
    trace: Option<TraceFn>,
}

/// Status, final URL, and parsed envelope of one API call.
#[derive(Debug, Clone)]
pub struct ApiResponse {
    pub status: u16,
    pub url: String,
    pub body: Value,
}

impl AnkerClient {
    pub fn new(info: ClientInfo) -> Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("anker-fw/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(20))
            .https_only(false) // loopback http is allowed for tests; download.rs enforces https
            .build()
            .map_err(|source| Error::Transport {
                url: "(client setup)".into(),
                source,
            })?;
        Ok(AnkerClient {
            http,
            info,
            auth: None,
            trace: None,
        })
    }

    pub fn with_credentials(mut self, creds: Credentials) -> Self {
        self.auth = Some(Auth::User(creds));
        self
    }

    /// Act as the app does in guest mode, with a terminal ID from
    /// [`AnkerClient::request_terminal_id`].
    pub fn with_guest(mut self, terminal_id: impl Into<String>) -> Self {
        self.auth = Some(Auth::Guest {
            terminal_id: terminal_id.into(),
        });
        self
    }

    pub fn set_trace(&mut self, f: TraceFn) {
        self.trace = Some(f);
    }

    pub fn info(&self) -> &ClientInfo {
        &self.info
    }

    /// The underlying HTTP client (for downloads).
    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    fn trace(&self, s: &str) {
        if let Some(t) = &self.trace {
            t(s);
        }
    }

    fn auth(&self) -> Result<&Auth> {
        self.auth
            .as_ref()
            .ok_or_else(|| Error::NotLoggedIn("not logged in".into()))
    }

    fn now_s() -> i64 {
        chrono::Utc::now().timestamp()
    }

    /// Send a request and check the Anker envelope.
    pub async fn execute(&self, spec: &RequestSpec) -> Result<ApiResponse> {
        self.trace(&format!(">>> {}", spec.describe().trim_end()));
        let method = reqwest::Method::from_bytes(spec.method.as_bytes())
            .map_err(|e| Error::Invalid(e.to_string()))?;
        let mut rb = self
            .http
            .request(method, &spec.url)
            .timeout(Duration::from_secs(45));
        for (k, v) in &spec.headers {
            rb = rb.header(k, v);
        }
        if let Some(b) = &spec.body {
            rb = rb.body(serde_json::to_vec(b).expect("JSON value serializes"));
        }
        let resp = rb.send().await.map_err(|source| Error::Transport {
            url: spec.url.clone(),
            source,
        })?;
        let status = resp.status().as_u16();
        let headers = resp
            .headers()
            .iter()
            .filter(|(k, _)| {
                matches!(
                    k.as_str(),
                    "content-type" | "date" | "x-request-id" | "x-trace-id" | "server"
                )
            })
            .map(|(k, v)| format!("{k}: {}", v.to_str().unwrap_or("?")))
            .collect::<Vec<_>>()
            .join(", ");
        let text = resp.text().await.map_err(|source| Error::Transport {
            url: spec.url.clone(),
            source,
        })?;
        let shown = match serde_json::from_str::<Value>(&text) {
            Ok(v) => redact::json(&v).to_string(),
            Err(_) => text.clone(),
        };
        self.trace(&format!(
            "<<< HTTP {status} [{headers}]\n    {}",
            model::truncate(&shown, 8000)
        ));
        if !(200..300).contains(&status) {
            let api = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| model::api_error(&v))
                .map(Box::new);
            return Err(Error::Http {
                method: spec.method.into(),
                url: spec.url.clone(),
                status,
                api,
                body: model::truncate(&shown, 2000),
            });
        }
        let body = model::parse_envelope(&spec.url, &text)?;
        Ok(ApiResponse {
            status,
            url: spec.url.clone(),
            body,
        })
    }

    /// `POST /passport/login`. On success the client keeps the credentials.
    pub async fn login(&mut self, email: &str, password: &str) -> Result<(LoginInfo, ApiResponse)> {
        let crypto = LoginCrypto::generate();
        let now_ms = chrono::Utc::now().timestamp_millis();
        let spec = request::login(&self.info, email, password, &crypto, now_ms);
        let resp = self.execute(&spec).await?;
        let info = model::parse_login(&resp.url, &resp.body)?;
        self.auth = Some(Auth::User(Credentials {
            user_id: info.user_id.clone(),
            auth_token: info.auth_token.clone(),
        }));
        Ok((info, resp))
    }

    /// `POST /passport/terminal_id`: a fresh guest terminal ID, no account
    /// needed. Keep it and pass it to [`AnkerClient::with_guest`].
    pub async fn request_terminal_id(&self) -> Result<(String, ApiResponse)> {
        let spec = request::terminal_id(&self.info, Self::now_s());
        let resp = self.execute(&spec).await?;
        let id = model::parse_terminal_id(&resp.url, &resp.body)?;
        Ok((id, resp))
    }

    /// Devices bound to the account.
    pub async fn devices(&self) -> Result<(Vec<Device>, ApiResponse)> {
        let spec = request::bind_devices(&self.info, self.auth()?, Self::now_s());
        let resp = self.execute(&spec).await?;
        Ok((model::parse_devices(&resp.body), resp))
    }

    /// Single-device OTA check, the call the app's BLE OTA pages make.
    pub async fn ota_check(
        &self,
        sn: &str,
        version: &str,
        params: &OtaCheckParams,
    ) -> Result<(Vec<OtaUpdate>, ApiResponse)> {
        let spec =
            request::ota_check(&self.info, self.auth()?, Self::now_s(), sn, version, params)?;
        let resp = self.execute(&spec).await?;
        Ok((model::parse_ota(&resp.body), resp))
    }

    /// Batch OTA check for `(sn, version)` pairs (version may be empty).
    pub async fn ota_batch(
        &self,
        devices: &[(String, String)],
    ) -> Result<(Vec<OtaUpdate>, ApiResponse)> {
        let spec = request::ota_batch(&self.info, self.auth()?, Self::now_s(), devices)?;
        let resp = self.execute(&spec).await?;
        Ok((model::parse_ota(&resp.body), resp))
    }
}
