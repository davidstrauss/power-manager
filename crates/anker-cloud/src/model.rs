//! Response parsing. Deliberately lenient: Anker mixes numbers and numeric
//! strings, and field sets differ between endpoints, so we read
//! `serde_json::Value` with tolerant getters and keep the raw JSON around.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{ApiError, Error, Result};

// ---------------------------------------------------------------------------
// tolerant getters

fn first<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().filter_map(|k| v.get(*k)).find(|x| !x.is_null())
}

/// String (or number rendered as string); empty strings count as absent.
pub(crate) fn get_str(v: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| {
        let s = match v.get(*k)? {
            Value::String(s) => s.trim().to_string(),
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            _ => return None,
        };
        (!s.is_empty()).then_some(s)
    })
}

pub(crate) fn get_u64(v: &Value, keys: &[&str]) -> Option<u64> {
    match first(v, keys)? {
        Value::Number(n) => n.as_u64().or_else(|| n.as_f64().map(|f| f as u64)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

pub(crate) fn get_i64(v: &Value, keys: &[&str]) -> Option<i64> {
    match first(v, keys)? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

pub(crate) fn get_bool(v: &Value, keys: &[&str]) -> Option<bool> {
    match first(v, keys)? {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => Some(n.as_i64().unwrap_or(0) != 0),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Some(true),
            "false" | "0" | "no" | "" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// envelope

/// Check Anker's `{code, msg, data}` envelope; return the whole parsed body.
pub fn parse_envelope(url: &str, body: &str) -> Result<Value> {
    let v: Value = serde_json::from_str(body).map_err(|e| Error::Decode {
        url: url.into(),
        detail: format!("not JSON: {e}"),
        body: truncate(body, 2000),
    })?;
    if let Some(api) = api_error(&v) {
        return Err(Error::Api {
            url: url.into(),
            api: Box::new(api),
        });
    }
    if v.get("signature").is_some() && v.get("data").is_some_and(Value::is_string) {
        return Err(Error::Decode {
            url: url.into(),
            detail: "the response data is encrypted (x-encryption-info scheme), which this tool does not implement".into(),
            body: truncate(body, 2000),
        });
    }
    Ok(v)
}

/// `Some` if the body is an Anker envelope with a non-zero code.
pub fn api_error(v: &Value) -> Option<ApiError> {
    let code = get_i64(v, &["code"])?;
    if code == 0 {
        return None;
    }
    Some(ApiError {
        code,
        msg: get_str(v, &["msg", "message"]).unwrap_or_default(),
        trace_id: get_str(v, &["trace_id"]),
    })
}

pub(crate) fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}… ({} bytes total)", &s[..end], s.len())
}

// ---------------------------------------------------------------------------
// login

/// What `/passport/login` returns that we need.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LoginInfo {
    /// The account ID (`user_id`). The BLE handshake's `userId`.
    pub user_id: String,
    pub auth_token: String,
    /// Unix seconds.
    pub token_expires_at: Option<i64>,
    pub nick_name: Option<String>,
    pub email: Option<String>,
    /// Account region/country code as the server reports it.
    pub ab_code: Option<String>,
}

pub fn parse_login(url: &str, envelope: &Value) -> Result<LoginInfo> {
    let data = envelope.get("data").unwrap_or(&Value::Null);
    let missing = |what: &str| Error::Decode {
        url: url.into(),
        detail: format!("login response has no {what}"),
        body: truncate(&crate::redact::json(envelope).to_string(), 2000),
    };
    Ok(LoginInfo {
        user_id: get_str(data, &["user_id"]).ok_or_else(|| missing("user_id"))?,
        auth_token: get_str(data, &["auth_token"]).ok_or_else(|| missing("auth_token"))?,
        token_expires_at: get_i64(data, &["token_expires_at"]),
        nick_name: get_str(data, &["nick_name"]),
        email: get_str(data, &["email"]),
        ab_code: get_str(data, &["ab_code", "ab"]),
    })
}

/// `data.terminal_id` of a `/passport/terminal_id` envelope.
pub fn parse_terminal_id(url: &str, envelope: &Value) -> Result<String> {
    let data = envelope.get("data").unwrap_or(&Value::Null);
    get_str(data, &["terminal_id"]).ok_or_else(|| Error::Decode {
        url: url.into(),
        detail: "terminal_id response has no data.terminal_id".into(),
        body: truncate(&crate::redact::json(envelope).to_string(), 2000),
    })
}

// ---------------------------------------------------------------------------
// devices

/// One device bound to the account.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Device {
    pub sn: String,
    pub product_code: Option<String>,
    pub name: Option<String>,
    pub firmware: Option<String>,
    pub ble_mac: Option<String>,
    pub wifi_online: Option<bool>,
}

fn device_list(data: &Value) -> &[Value] {
    if let Some(a) = data.as_array() {
        return a;
    }
    for k in ["data", "device_list", "devices", "list"] {
        if let Some(a) = data.get(k).and_then(Value::as_array) {
            return a;
        }
    }
    &[]
}

/// Parse the `get_relate_and_bind_devices` envelope (`data.data[]`).
pub fn parse_devices(envelope: &Value) -> Vec<Device> {
    let data = envelope.get("data").unwrap_or(&Value::Null);
    device_list(data)
        .iter()
        .filter_map(|d| {
            Some(Device {
                sn: get_str(d, &["device_sn", "sn"])?,
                product_code: get_str(d, &["product_code", "device_pn", "pn"]),
                name: get_str(d, &["alias_name", "device_name", "name"]),
                firmware: get_str(d, &["device_sw_version", "sw_version", "main_version"]),
                ble_mac: get_str(d, &["bt_ble_mac", "device_mac", "bt_ble_id"]),
                wifi_online: get_bool(d, &["wifi_online"]),
            })
        })
        .collect()
}

// ---------------------------------------------------------------------------
// OTA

/// One downloadable image (the top-level `lastPackage` or a `children[]` chip).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct FirmwareImage {
    /// `device_type` of the child ("mcu", "esp32", "A2687_xxx"), or the
    /// `product_code`/"ALL" for `lastPackage`.
    pub component: String,
    /// Where in the response it came from (`lastPackage`, `children[1]`).
    pub source: String,
    pub version: Option<String>,
    pub url: Option<String>,
    pub size: Option<u64>,
    pub md5: Option<String>,
    pub need_update: Option<bool>,
    pub forced: Option<bool>,
    pub change_log: Option<String>,
    /// What the server thinks the chip runs now (`sub_current_version`).
    pub current_version: Option<String>,
}

/// One device's OTA answer.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct OtaUpdate {
    pub device_sn: Option<String>,
    pub need_update: Option<bool>,
    pub current_version: Option<String>,
    pub change_log: Option<String>,
    pub images: Vec<FirmwareImage>,
}

impl OtaUpdate {
    /// Images that have a download URL.
    pub fn downloadable(&self) -> impl Iterator<Item = &FirmwareImage> {
        self.images.iter().filter(|i| i.url.is_some())
    }
}

fn parse_one_update(u: &Value) -> OtaUpdate {
    let mut images = Vec::new();
    if let Some(lp) = u.get("lastPackage").or_else(|| u.get("last_package"))
        && lp.is_object()
    {
        let img = FirmwareImage {
            component: get_str(lp, &["product_component"])
                .or_else(|| get_str(lp, &["product_code"]))
                .unwrap_or_else(|| "ALL".into()),
            source: "lastPackage".into(),
            version: get_str(lp, &["version"]),
            url: get_str(lp, &["url", "file_path"]),
            size: get_u64(lp, &["size", "file_size"]).filter(|s| *s > 0),
            md5: get_str(lp, &["md5", "file_md5"]),
            need_update: None,
            forced: get_bool(lp, &["is_forced"]),
            change_log: None,
            current_version: None,
        };
        // An all-empty lastPackage (seen when nothing is offered) is noise.
        if img.url.is_some() || img.version.is_some() {
            images.push(img);
        }
    }
    if let Some(children) = u.get("children").and_then(Value::as_array) {
        for (i, c) in children.iter().enumerate() {
            let fp = c
                .get("full_package")
                .filter(|x| x.is_object())
                .unwrap_or(&Value::Null);
            images.push(FirmwareImage {
                component: get_str(c, &["device_type"]).unwrap_or_else(|| format!("child{i}")),
                source: format!("children[{i}]"),
                version: get_str(c, &["rom_version_name", "version"]),
                url: get_str(fp, &["file_path", "url"]),
                size: get_u64(fp, &["file_size", "size"]).filter(|s| *s > 0),
                md5: get_str(fp, &["file_md5", "md5"]),
                need_update: get_bool(c, &["needUpdate", "need_update"]),
                forced: get_bool(c, &["force_upgrade"]),
                change_log: get_str(c, &["change_log"]),
                current_version: get_str(c, &["sub_current_version"]),
            });
        }
    }
    OtaUpdate {
        device_sn: get_str(u, &["device_sn"]),
        need_update: get_bool(u, &["needUpdate", "need_update"]),
        current_version: get_str(u, &["current_version"]),
        change_log: get_str(u, &["change_log"]),
        images,
    }
}

/// Parse an OTA envelope: the single-device model in `data`, or the batch
/// shape `data.update_infos[]`.
pub fn parse_ota(envelope: &Value) -> Vec<OtaUpdate> {
    let data = envelope.get("data").unwrap_or(&Value::Null);
    if let Some(list) = data.get("update_infos").and_then(Value::as_array) {
        return list.iter().map(parse_one_update).collect();
    }
    if data.is_object() {
        return vec![parse_one_update(data)];
    }
    if let Some(list) = data.as_array() {
        return list.iter().map(parse_one_update).collect();
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOGIN: &str = include_str!("../tests/fixtures/login_ok.json");
    const LOGIN_BAD: &str = include_str!("../tests/fixtures/login_bad_password.json");
    const DEVICES: &str = include_str!("../tests/fixtures/bind_devices.json");
    const OTA_SINGLE: &str = include_str!("../tests/fixtures/ota_single.json");
    const OTA_BATCH: &str = include_str!("../tests/fixtures/ota_batch.json");
    const OTA_NONE: &str = include_str!("../tests/fixtures/ota_none.json");
    const TERMINAL_ID: &str = include_str!("../tests/fixtures/terminal_id.json");
    const GUEST_SINGLE: &str = include_str!("../tests/fixtures/ota_guest_single.json");
    const GUEST_BATCH: &str = include_str!("../tests/fixtures/ota_guest_batch.json");
    const GUEST_NO_TOKEN: &str = include_str!("../tests/fixtures/ota_guest_no_token.json");

    #[test]
    fn terminal_id() {
        let v = parse_envelope("u", TERMINAL_ID).unwrap();
        assert_eq!(
            parse_terminal_id("u", &v).unwrap(),
            "00000000-1111-4222-8333-444444444444"
        );
        let v = serde_json::json!({"code": 0, "data": {}});
        assert!(parse_terminal_id("u", &v).is_err());
    }

    /// Live guest answers for an A2687 (December 20, 2026): HTTP 200, code 0, and
    /// nothing offered.
    #[test]
    fn ota_guest_empty_answers() {
        let v = parse_envelope("u", GUEST_SINGLE).unwrap();
        let u = parse_ota(&v);
        assert_eq!(u.len(), 1);
        assert_eq!(u[0].need_update, Some(false));
        assert_eq!(u[0].current_version, None);
        assert!(u[0].images.is_empty());
        let v = parse_envelope("u", GUEST_BATCH).unwrap();
        assert!(parse_ota(&v).is_empty());
        // Without any token the server says 401 / "token error".
        let e = parse_envelope("u", GUEST_NO_TOKEN).unwrap_err();
        assert_eq!(e.api().unwrap().code, 401);
    }

    #[test]
    fn login_ok() {
        let v = parse_envelope("u", LOGIN).unwrap();
        let l = parse_login("u", &v).unwrap();
        assert_eq!(l.user_id, "8a2f6c0e5d1b4f37a9c2e8b1d0f3a6c45e7b9d21");
        assert_eq!(l.auth_token, "f0e1d2c3b4a5968778695a4b3c2d1e0f00112233");
        assert_eq!(l.token_expires_at, Some(1_767_225_600));
        assert_eq!(l.nick_name.as_deref(), Some("David"));
        assert_eq!(l.ab_code.as_deref(), Some("US"));
    }

    #[test]
    fn login_error_envelope() {
        let e = parse_envelope("u", LOGIN_BAD).unwrap_err();
        let api = e.api().unwrap();
        assert_eq!(api.code, 26108);
        assert!(api.msg.contains("password"));
        assert_eq!(api.trace_id.as_deref(), Some("4d1c0a9b8e7f6a5b"));
        assert!(e.hint().contains("wrong email or password"));
    }

    #[test]
    fn not_json() {
        let e = parse_envelope("u", "<html>gateway</html>").unwrap_err();
        assert!(matches!(e, Error::Decode { .. }));
    }

    #[test]
    fn encrypted_response_is_reported() {
        let e = parse_envelope(
            "u",
            r#"{"code":0,"msg":"ok","signature":"ab","data":"Zm9v"}"#,
        )
        .unwrap_err();
        assert!(e.to_string().contains("encrypted"));
    }

    #[test]
    fn devices() {
        let v = parse_envelope("u", DEVICES).unwrap();
        let d = parse_devices(&v);
        assert_eq!(d.len(), 3);
        assert_eq!(d[0].sn, "AQ12A2687000001A");
        assert_eq!(d[0].product_code.as_deref(), Some("A2687"));
        assert_eq!(d[0].name.as_deref(), Some("Desk charger"));
        assert_eq!(d[0].firmware.as_deref(), Some("v1.2.3.4"));
        assert_eq!(d[0].ble_mac.as_deref(), Some("A1B2C3D4E5F6"));
        assert_eq!(d[0].wifi_online, Some(false));
        // device_name used when alias_name is empty; numeric version tolerated
        assert_eq!(
            d[1].name.as_deref(),
            Some("Anker Prime Charger (160W, 3C1A)")
        );
        assert_eq!(d[2].firmware, None);
    }

    #[test]
    fn ota_single() {
        let v = parse_envelope("u", OTA_SINGLE).unwrap();
        let u = parse_ota(&v);
        assert_eq!(u.len(), 1);
        let u = &u[0];
        assert_eq!(u.need_update, Some(true));
        assert_eq!(u.current_version.as_deref(), Some("v1.2.3.4"));
        assert_eq!(u.images.len(), 3);
        let lp = &u.images[0];
        assert_eq!(lp.source, "lastPackage");
        assert_eq!(lp.component, "A2687");
        assert_eq!(lp.version.as_deref(), Some("v1.3.0.0"));
        assert_eq!(lp.size, Some(262_144));
        let mcu = &u.images[1];
        assert_eq!(mcu.component, "A2687_mcu");
        assert_eq!(mcu.size, Some(196_608)); // given as a string in the fixture
        assert_eq!(mcu.md5.as_deref(), Some("0123456789abcdef0123456789abcdef"));
        assert_eq!(mcu.need_update, Some(true));
        assert_eq!(mcu.forced, Some(false));
        assert_eq!(mcu.current_version.as_deref(), Some("v1.2.3.4"));
        let esp = &u.images[2];
        assert_eq!(esp.component, "A2687_esp32");
        assert_eq!(u.downloadable().count(), 3);
    }

    #[test]
    fn ota_batch() {
        let v = parse_envelope("u", OTA_BATCH).unwrap();
        let u = parse_ota(&v);
        assert_eq!(u.len(), 2);
        assert_eq!(u[0].device_sn.as_deref(), Some("AQ12A2687000001A"));
        // all-empty lastPackage is dropped
        assert_eq!(u[0].images.len(), 2);
        assert_eq!(u[0].images[0].version.as_deref(), Some("v0.2.1.0"));
        assert_eq!(u[1].images.len(), 0);
    }

    #[test]
    fn ota_none() {
        let v = parse_envelope("u", OTA_NONE).unwrap();
        let u = parse_ota(&v);
        assert_eq!(u.len(), 1);
        assert_eq!(u[0].need_update, Some(false));
        assert_eq!(u[0].downloadable().count(), 0);
    }

    #[test]
    fn tolerant_getters() {
        let v = serde_json::json!({"a": "12", "b": 12, "c": "", "d": 1, "e": "true"});
        assert_eq!(get_u64(&v, &["a"]), Some(12));
        assert_eq!(get_u64(&v, &["b"]), Some(12));
        assert_eq!(get_str(&v, &["c"]), None);
        assert_eq!(get_str(&v, &["b"]).as_deref(), Some("12"));
        assert_eq!(get_bool(&v, &["d"]), Some(true));
        assert_eq!(get_bool(&v, &["e"]), Some(true));
        assert_eq!(truncate("héllo", 2), "h… (6 bytes total)");
    }
}
