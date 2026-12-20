//! Pure request construction (no I/O), so it can be unit-tested.

use serde_json::{Value, json};

use crate::crypto::{LoginCrypto, gtoken};
use crate::error::{Error, Result};
use crate::redact;
use crate::region::Region;

/// App version this client reports to the server.
pub const APP_VERSION: &str = "3.26.1";
/// `App-Name` header value.
pub const APP_NAME: &str = "anker_power";

pub const PATH_LOGIN: &str = "/passport/login";
pub const PATH_BIND_DEVICES: &str = "/power_service/v1/app/get_relate_and_bind_devices";
pub const PATH_OTA_BATCH: &str = "/app/ota/batch/check_update";
/// The app's default `{current_version}` when it does not know one.
pub const DEFAULT_OTA_VERSION: &str = "1.0.0.0";

/// Who we claim to be in headers. Mirrors the app's header set.
#[derive(Debug, Clone)]
pub struct ClientInfo {
    pub region: Region,
    /// ISO 3166 alpha-2, upper case (`Country` header, login `ab`).
    pub country: String,
    /// `GMT+01:00` style (`Timezone` header).
    pub timezone: String,
    /// UTC offset in milliseconds (login `time_zone`).
    pub tz_offset_ms: i64,
    pub language: String,
    pub app_version: String,
    /// `Model-Type`: the app sends `PHONE`; anker-solix-api sends `DESKTOP`.
    pub model_type: String,
    /// `Openudid` header on login (the app's terminal id): random per install.
    pub openudid: String,
}

impl ClientInfo {
    /// Defaults for the local machine's time zone.
    pub fn new(region: Region, country: &str, openudid: &str) -> Self {
        let offset_s = chrono::Local::now().offset().local_minus_utc() as i64;
        ClientInfo {
            region,
            country: country.to_ascii_uppercase(),
            timezone: gmt_string(offset_s),
            tz_offset_ms: offset_s * 1000,
            language: "en".into(),
            app_version: APP_VERSION.into(),
            model_type: "DESKTOP".into(),
            openudid: openudid.into(),
        }
    }
}

/// `GMT+05:30` from an offset in seconds.
pub fn gmt_string(offset_s: i64) -> String {
    let sign = if offset_s < 0 { '-' } else { '+' };
    let a = offset_s.abs();
    format!("GMT{sign}{:02}:{:02}", a / 3600, (a % 3600) / 60)
}

/// What an authenticated request needs.
#[derive(Debug, Clone)]
pub struct Credentials {
    pub user_id: String,
    pub auth_token: String,
}

/// A fully specified HTTP request.
#[derive(Debug, Clone)]
pub struct RequestSpec {
    pub method: &'static str,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Value>,
    /// Body with secrets masked, for `-v` output.
    pub body_for_log: Option<Value>,
}

impl RequestSpec {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Multi-line description with secrets masked.
    pub fn describe(&self) -> String {
        let mut s = format!("{} {}\n", self.method, self.url);
        for (k, v) in &self.headers {
            s.push_str(&format!("  {k}: {}\n", redact::header(k, v)));
        }
        if let Some(b) = &self.body_for_log {
            s.push_str(&format!(
                "  body: {}\n",
                serde_json::to_string(b).unwrap_or_default()
            ));
        }
        s
    }
}

/// Headers every request carries, plus auth if given.
pub fn common_headers(info: &ClientInfo, creds: Option<&Credentials>) -> Vec<(String, String)> {
    let mut h: Vec<(String, String)> = vec![
        ("Content-Type".into(), "application/json".into()),
        ("App-Name".into(), APP_NAME.into()),
        ("Model-Type".into(), info.model_type.clone()),
        ("Os-Type".into(), "android".into()),
        ("Os-Version".into(), "14".into()),
        ("Phone-Model".into(), "anker-fw".into()),
        ("App-Version".into(), info.app_version.clone()),
        ("Country".into(), info.country.clone()),
        ("Language".into(), info.language.clone()),
        ("Timezone".into(), info.timezone.clone()),
        ("X-App-Key".into(), String::new()),
    ];
    if let Some(c) = creds {
        h.push(("X-Auth-Token".into(), c.auth_token.clone()));
        h.push(("gtoken".into(), gtoken(&c.user_id)));
    }
    h
}

fn url(info: &ClientInfo, path: &str) -> String {
    format!("{}{}", info.region.base_url(), path)
}

/// `POST /passport/login`. Body = the app's `{email, password,
/// client_secret_info{public_key}}` plus the fields anker-solix-api sends
/// (`ab`, `enc`, `time_zone`, `transaction`), which the server accepts.
pub fn login(
    info: &ClientInfo,
    email: &str,
    password: &str,
    crypto: &LoginCrypto,
    now_ms: i64,
) -> RequestSpec {
    let body = json!({
        "ab": info.country,
        "client_secret_info": { "public_key": crypto.public_key_hex() },
        "enc": 0,
        "email": email,
        "password": crypto.encrypt_password(password),
        "time_zone": info.tz_offset_ms,
        "transaction": now_ms.to_string(),
    });
    let mut headers = common_headers(info, None);
    headers.push(("Openudid".into(), info.openudid.clone()));
    // The log copy masks the password ciphertext and the e-mail.
    let log = redact::json(&body);
    RequestSpec {
        method: "POST",
        url: url(info, PATH_LOGIN),
        headers,
        body: Some(body),
        body_for_log: Some(log),
    }
}

/// `POST /power_service/v1/app/get_relate_and_bind_devices` (body `{}`):
/// devices bound to the account, with `device_sn`, `product_code`,
/// `device_sw_version`, `bt_ble_mac`.
pub fn bind_devices(info: &ClientInfo, creds: &Credentials) -> RequestSpec {
    let body = json!({});
    RequestSpec {
        method: "POST",
        url: url(info, PATH_BIND_DEVICES),
        headers: common_headers(info, Some(creds)),
        body_for_log: Some(body.clone()),
        body: Some(body),
    }
}

/// Optional body fields of the single-device OTA check.
#[derive(Debug, Clone, Default)]
pub struct OtaCheckParams {
    /// BLE MAC as the app stores it (bind list `bt_ble_mac`). Sent as "" if unknown.
    pub device_mac: Option<String>,
    /// `device_type`: value not traced; sent only when given.
    pub device_type: Option<String>,
    /// `sub_package`: type not traced; sent only when given.
    pub sub_package: Option<Value>,
    /// `sub_ota_way` (app default 0).
    pub sub_ota_way: i64,
    /// `force_version` 0/1.
    pub force_version: bool,
}

fn check_segment(what: &str, s: &str) -> Result<()> {
    let ok = !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if ok {
        Ok(())
    } else {
        Err(Error::Invalid(format!(
            "{what} {s:?} must be 1-64 characters of A-Z, a-z, 0-9, '.', '-', '_'"
        )))
    }
}

/// `POST /app/ota/{sn}/ALL/update/{version}`.
pub fn ota_check(
    info: &ClientInfo,
    creds: &Credentials,
    sn: &str,
    version: &str,
    p: &OtaCheckParams,
) -> Result<RequestSpec> {
    check_segment("serial number", sn)?;
    check_segment("version", version)?;
    let mut body = json!({
        "device_mac": p.device_mac.clone().unwrap_or_default(),
        "sub_ota_way": p.sub_ota_way,
        "force_version": if p.force_version { 1 } else { 0 },
    });
    if let Some(t) = &p.device_type {
        body["device_type"] = Value::String(t.clone());
    }
    if let Some(sp) = &p.sub_package {
        body["sub_package"] = sp.clone();
    }
    Ok(RequestSpec {
        method: "POST",
        url: url(info, &format!("/app/ota/{sn}/ALL/update/{version}")),
        headers: common_headers(info, Some(creds)),
        body_for_log: Some(body.clone()),
        body: Some(body),
    })
}

/// `POST /app/ota/batch/check_update` with `{"device_list":[{"device_sn","version"}]}`
/// (body shape from anker-solix-api).
pub fn ota_batch(
    info: &ClientInfo,
    creds: &Credentials,
    devices: &[(String, String)],
) -> Result<RequestSpec> {
    let mut list = Vec::new();
    for (sn, ver) in devices {
        check_segment("serial number", sn)?;
        list.push(json!({"device_sn": sn, "version": ver}));
    }
    let body = json!({ "device_list": list });
    Ok(RequestSpec {
        method: "POST",
        url: url(info, PATH_OTA_BATCH),
        headers: common_headers(info, Some(creds)),
        body_for_log: Some(body.clone()),
        body: Some(body),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> ClientInfo {
        ClientInfo {
            region: Region::Eu,
            country: "DE".into(),
            timezone: "GMT+01:00".into(),
            tz_offset_ms: 3_600_000,
            language: "en".into(),
            app_version: APP_VERSION.into(),
            model_type: "DESKTOP".into(),
            openudid: "0123456789abcdef0123456789abcdef".into(),
        }
    }

    fn creds() -> Credentials {
        Credentials {
            user_id: "0123456789abcdef0123456789abcdef01234567".into(),
            auth_token: "TOKEN-0123456789abcdef".into(),
        }
    }

    #[test]
    fn gmt() {
        assert_eq!(gmt_string(3600), "GMT+01:00");
        assert_eq!(gmt_string(-5 * 3600), "GMT-05:00");
        assert_eq!(gmt_string(19800), "GMT+05:30");
        assert_eq!(gmt_string(0), "GMT+00:00");
    }

    #[test]
    fn login_request() {
        let mut k = [0u8; 32];
        k.copy_from_slice(
            &hex::decode("60807429cbbd0f0b85c19b811ffe0776bedb78811276edc1ae7bf760e7392e40")
                .unwrap(),
        );
        let c = LoginCrypto::from_secret_bytes(&k).unwrap();
        let r = login(
            &info(),
            "user@example.com",
            "correct horse battery staple",
            &c,
            1_700_000_000_123,
        );
        assert_eq!(r.method, "POST");
        assert_eq!(r.url, "https://ankerpower-api-eu.anker.com/passport/login");
        let b = r.body.as_ref().unwrap();
        assert_eq!(b["ab"], "DE");
        assert_eq!(b["enc"], 0);
        assert_eq!(b["email"], "user@example.com");
        assert_eq!(
            b["password"],
            "EiuTgMYDF66m1XHP44DRU4XXcu9OqQjYmO1tDxJ1PLE="
        );
        assert_eq!(b["time_zone"], 3_600_000);
        assert_eq!(b["transaction"], "1700000000123");
        assert_eq!(b["client_secret_info"]["public_key"], c.public_key_hex());
        assert_eq!(
            r.header("Openudid"),
            Some("0123456789abcdef0123456789abcdef")
        );
        assert_eq!(r.header("App-Name"), Some("anker_power"));
        assert!(r.header("X-Auth-Token").is_none());
        // The log copy never contains the password ciphertext or the e-mail.
        let d = r.describe();
        assert!(!d.contains("EiuTgMYDF66m1XHP44DRU4XXcu9OqQjYmO1tDxJ1PLE="));
        assert!(!d.contains("user@example.com"));
    }

    #[test]
    fn authed_headers() {
        let r = bind_devices(&info(), &creds());
        assert_eq!(
            r.url,
            "https://ankerpower-api-eu.anker.com/power_service/v1/app/get_relate_and_bind_devices"
        );
        assert_eq!(r.header("x-auth-token"), Some("TOKEN-0123456789abcdef"));
        assert_eq!(r.header("gtoken"), Some("7a3b1efa99183d93e609f37947304db9"));
        assert_eq!(r.header("Country"), Some("DE"));
        assert_eq!(r.header("Timezone"), Some("GMT+01:00"));
        assert_eq!(r.header("Os-Type"), Some("android"));
        assert!(!r.describe().contains("TOKEN-0123456789abcdef"));
    }

    #[test]
    fn ota_check_request() {
        let mut i = info();
        i.region = Region::Com;
        let p = OtaCheckParams {
            device_mac: Some("AABBCCDDEEFF".into()),
            device_type: Some("A2687".into()),
            sub_package: Some(json!(1)),
            sub_ota_way: 0,
            force_version: false,
        };
        let r = ota_check(&i, &creds(), "AQ0123456789ABCD", "1.0.0.0", &p).unwrap();
        assert_eq!(
            r.url,
            "https://ankerpower-api.anker.com/app/ota/AQ0123456789ABCD/ALL/update/1.0.0.0"
        );
        assert_eq!(
            r.body.unwrap(),
            json!({"device_mac": "AABBCCDDEEFF", "sub_ota_way": 0, "force_version": 0,
                   "device_type": "A2687", "sub_package": 1})
        );
        let r = ota_check(&i, &creds(), "SN1", "v1.2.3", &OtaCheckParams::default()).unwrap();
        assert_eq!(
            r.body.unwrap(),
            json!({"device_mac": "", "sub_ota_way": 0, "force_version": 0})
        );
        assert!(ota_check(&i, &creds(), "../x", "1", &OtaCheckParams::default()).is_err());
        assert!(ota_check(&i, &creds(), "SN", "1/2", &OtaCheckParams::default()).is_err());
    }

    #[test]
    fn ota_batch_request() {
        let r = ota_batch(&info(), &creds(), &[("SN1".into(), String::new())]).unwrap();
        assert_eq!(
            r.url,
            "https://ankerpower-api-eu.anker.com/app/ota/batch/check_update"
        );
        assert_eq!(
            r.body.unwrap(),
            json!({"device_list": [{"device_sn": "SN1", "version": ""}]})
        );
    }
}
