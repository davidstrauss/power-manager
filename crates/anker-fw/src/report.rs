//! Human-readable output.

use anker_cloud::{Device, Error, FirmwareImage, OtaUpdate, redact};
use serde_json::Value;

fn opt<T: std::fmt::Display>(v: &Option<T>) -> String {
    v.as_ref()
        .map(|x| x.to_string())
        .unwrap_or_else(|| "-".into())
}

pub fn devices_table(devs: &[Device]) -> String {
    let mut rows = vec![[
        "SERIAL".to_string(),
        "MODEL".into(),
        "FIRMWARE".into(),
        "BLE MAC".into(),
        "WIFI".into(),
        "NAME".into(),
    ]];
    for d in devs {
        rows.push([
            d.sn.clone(),
            opt(&d.product_code),
            opt(&d.firmware),
            opt(&d.ble_mac),
            match d.wifi_online {
                Some(true) => "online".into(),
                Some(false) => "offline".into(),
                None => "-".into(),
            },
            opt(&d.name),
        ]);
    }
    let mut w = [0usize; 6];
    for r in &rows {
        for (i, c) in r.iter().enumerate() {
            w[i] = w[i].max(c.chars().count());
        }
    }
    let mut out = String::new();
    for r in &rows {
        let line: Vec<String> = r
            .iter()
            .enumerate()
            .map(|(i, c)| {
                if i == 5 {
                    c.clone()
                } else {
                    format!("{c:<width$}", width = w[i])
                }
            })
            .collect();
        out.push_str(line.join("  ").trim_end());
        out.push('\n');
    }
    out
}

fn image_block(img: &FirmwareImage) -> String {
    let mut s = format!("  - {} ({})\n", img.component, img.source);
    s.push_str(&format!(
        "      version:   {}{}\n",
        opt(&img.version),
        img.current_version
            .as_ref()
            .map(|c| format!("   (device reports {c})"))
            .unwrap_or_default()
    ));
    s.push_str(&format!(
        "      update:    {}   forced: {}\n",
        opt(&img.need_update),
        opt(&img.forced)
    ));
    s.push_str(&format!(
        "      size:      {}\n",
        img.size
            .map(|b| format!("{b} bytes"))
            .unwrap_or_else(|| "-".into())
    ));
    s.push_str(&format!("      md5:       {}\n", opt(&img.md5)));
    s.push_str(&format!("      url:       {}\n", opt(&img.url)));
    if let Some(c) = &img.change_log {
        s.push_str(&format!("      notes:     {}\n", one_line(c)));
    }
    s
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn ota_summary(updates: &[OtaUpdate]) -> String {
    if updates.is_empty() {
        return "  (the response contained no OTA record)\n".into();
    }
    let mut s = String::new();
    for u in updates {
        s.push_str(&format!(
            "  device {}: need_update={} current_version={}\n",
            opt(&u.device_sn),
            opt(&u.need_update),
            opt(&u.current_version)
        ));
        if let Some(c) = &u.change_log {
            s.push_str(&format!("  release notes: {}\n", one_line(c)));
        }
        if u.images.is_empty() {
            s.push_str("  no images listed (no lastPackage URL and no children[])\n");
        }
        for img in &u.images {
            s.push_str(&image_block(img));
        }
    }
    s
}

pub fn pretty_redacted(v: &Value) -> String {
    serde_json::to_string_pretty(&redact::json(v)).unwrap_or_default()
}

/// Multi-line error report: what failed, Anker's code/message, what to try.
pub fn error(context: &str, e: &Error) -> String {
    let mut s = format!("error: {context}: {e}\n");
    if let Error::Http { status, body, .. } = e {
        s.push_str(&format!("  HTTP status: {status}\n"));
        if !body.is_empty() {
            s.push_str(&format!("  response body: {body}\n"));
        }
    }
    if let Error::Decode { body, .. } = e
        && !body.is_empty()
    {
        s.push_str(&format!("  response body: {body}\n"));
    }
    if let Some(api) = e.api() {
        s.push_str(&format!(
            "  Anker code: {}  message: {:?}\n",
            api.code, api.msg
        ));
        if let Some(t) = &api.trace_id {
            s.push_str(&format!("  trace_id: {t}\n"));
        }
    }
    s.push_str(&format!("  try: {}\n", e.hint()));
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use anker_cloud::ApiError;

    #[test]
    fn table() {
        let t = devices_table(&[Device {
            sn: "SN1".into(),
            product_code: Some("A2687".into()),
            name: Some("Desk".into()),
            firmware: Some("v1.2".into()),
            ble_mac: None,
            wifi_online: Some(false),
        }]);
        assert!(t.starts_with("SERIAL"));
        assert!(t.contains("SN1     A2687  v1.2      -        offline  Desk"));
    }

    #[test]
    fn error_report() {
        let e = Error::Http {
            method: "POST".into(),
            url: "https://x/app/ota".into(),
            status: 401,
            api: Some(Box::new(ApiError {
                code: 26084,
                msg: "token expired".into(),
                trace_id: None,
            })),
            body: "{}".into(),
        };
        let r = error("OTA check", &e);
        assert!(r.contains("HTTP status: 401"));
        assert!(r.contains("Anker code: 26084"));
        assert!(r.contains("try: the token was rejected"));
    }
}
