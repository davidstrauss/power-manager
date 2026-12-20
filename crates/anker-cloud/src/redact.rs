//! Redaction for anything we print or log.

use serde_json::Value;

/// Keys whose values are secrets and are fully masked (only a short
/// fingerprint survives so two outputs can be compared).
const SECRET_KEYS: &[&str] = &[
    "auth_token",
    "x-auth-token",
    "token",
    "access_token",
    "refresh_token",
    "gtoken",
    "password",
    "private_key",
    "secret",
    "server_secret_info",
    "client_secret_info",
    "geo_key",
    // The guest credential: a server-issued install ID.
    "x-terminal-id",
    "terminal_id",
];

/// Keys that are personal but not secret: partly masked.
const PERSONAL_KEYS: &[&str] = &["email"];

/// `abcd…wxyz (len 64)`; short values are masked entirely.
pub fn token(s: &str) -> String {
    let n = s.chars().count();
    if n < 16 {
        return format!("<redacted, len {n}>");
    }
    let head: String = s.chars().take(4).collect();
    let tail: String = s.chars().skip(n - 4).collect();
    format!("{head}…{tail} (len {n})")
}

/// `d***@example.com`.
pub fn email(s: &str) -> String {
    match s.split_once('@') {
        Some((user, domain)) => {
            let first: String = user.chars().take(1).collect();
            format!("{first}***@{domain}")
        }
        None => "<redacted>".into(),
    }
}

fn is_key(set: &[&str], key: &str) -> bool {
    set.iter().any(|k| k.eq_ignore_ascii_case(key))
}

/// Deep copy of `v` with secret and personal values masked.
pub fn json(v: &Value) -> Value {
    match v {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| {
                    let nv = if k.eq_ignore_ascii_case("password") {
                        Value::String("<redacted>".into())
                    } else if is_key(SECRET_KEYS, k) {
                        match v {
                            Value::String(s) => Value::String(token(s)),
                            Value::Null => Value::Null,
                            _ => Value::String("<redacted>".into()),
                        }
                    } else if is_key(PERSONAL_KEYS, k) {
                        match v {
                            Value::String(s) => Value::String(email(s)),
                            other => json(other),
                        }
                    } else {
                        json(v)
                    };
                    (k.clone(), nv)
                })
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(json).collect()),
        other => other.clone(),
    }
}

/// Header value for printing: secrets masked.
pub fn header(name: &str, value: &str) -> String {
    if is_key(SECRET_KEYS, name) {
        token(value)
    } else {
        value.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn masks() {
        assert_eq!(
            token("0123456789abcdefghij"),
            "0123…ghij (len 20)".to_string()
        );
        assert_eq!(token("short"), "<redacted, len 5>");
        assert_eq!(email("david@example.com"), "d***@example.com");
        let v = json!({"data": {"auth_token": "0123456789abcdefghij", "user_id": "u1",
            "email": "a@b.c", "list": [{"password": "x"}]}});
        let r = super::json(&v);
        assert_eq!(r["data"]["auth_token"], "0123…ghij (len 20)");
        assert_eq!(r["data"]["user_id"], "u1");
        assert_eq!(r["data"]["email"], "a***@b.c");
        assert_eq!(r["data"]["list"][0]["password"], "<redacted>");
        assert_eq!(header("X-Auth-Token", "abc"), "<redacted, len 3>");
        assert_eq!(header("Country", "US"), "US");
    }
}
