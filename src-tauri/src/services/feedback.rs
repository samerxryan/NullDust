//! Feedback. Mirrors `electron/services/feedback.ts`: with the shipped config (no endpoint, a support
//! email) the message is handed to the user's mail app, so nothing is sent anywhere by NullDust itself.

use std::sync::OnceLock;
use std::time::Duration;

use regex::Regex;
use serde_json::{json, Map, Value};

use crate::models::{FeedbackResult, SystemInfo};
use crate::state::AppState;
use crate::util::{char_len, civil_from_days, now_ms, take_chars, DAY_MS};

/// Build-time endpoints. Empty strings disable the feature they configure.
const FEEDBACK_ENDPOINT: &str = "";
const FEEDBACK_EMAIL: &str = "contact@beyond-media.ai";
const MAILTO_BODY_MAX: usize = 1800;
const KINDS: [&str; 3] = ["idea", "bug", "love"];

struct CleanFeedback {
    kind: String,
    message: String,
    rating: Option<i64>,
    email: Option<String>,
    include_system_info: bool,
}

fn email_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?i)^[^\s@<>()\[\]\\,;:"]+@[^\s@<>()\[\]\\,;:"]+\.[a-z]{2,}$"#).expect("valid regex"))
}

fn validate(payload: &Value) -> Result<CleanFeedback, String> {
    // `typeof payload !== 'object' || payload === null` — arrays are objects in JS and fall through to the kind check.
    if payload.is_null() || !(payload.is_object() || payload.is_array()) {
        return Err("Invalid feedback.".to_string());
    }
    let kind = payload.get("kind").and_then(|v| v.as_str()).unwrap_or("");
    if !KINDS.contains(&kind) {
        return Err("Please pick what kind of feedback this is.".to_string());
    }
    let message = match payload.get("message") {
        Some(Value::String(s)) => s.replace("\r\n", "\n").trim().to_string(),
        _ => String::new(),
    };
    let len = char_len(&message);
    if len < 3 {
        return Err("Please write a little more so we know what you mean.".to_string());
    }
    if len > 4000 {
        return Err("That message is a bit long. Please keep it under 4000 characters.".to_string());
    }

    let rating = match payload.get("rating") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_i64() {
            Some(n) if (1..=5).contains(&n) => Some(n),
            _ => return Err("Rating must be from 1 to 5.".to_string()),
        },
    };

    let email = match payload.get("email") {
        Some(Value::String(s)) if !s.trim().is_empty() => {
            let e = s.trim().to_string();
            if char_len(&e) > 254 || !email_re().is_match(&e) {
                return Err("That email address does not look right.".to_string());
            }
            Some(e)
        }
        _ => None,
    };

    Ok(CleanFeedback {
        kind: kind.to_string(),
        message,
        rating,
        email,
        include_system_info: payload.get("includeSystemInfo") == Some(&Value::Bool(true)),
    })
}

fn system_lines(sys: &SystemInfo) -> String {
    format!("App: NullDust {}\nOS: {} {}\nArch: {}", sys.app_version, sys.platform, sys.os_version, sys.arch)
}

/// The home directory reveals the user's account name, so it never leaves the machine.
fn public_system(sys: &SystemInfo) -> Value {
    json!({
        "platform": sys.platform,
        "arch": sys.arch,
        "osVersion": sys.os_version,
        "appVersion": sys.app_version,
    })
}

async fn via_endpoint(state: &AppState, fb: &CleanFeedback, sys: &SystemInfo) -> Result<FeedbackResult, String> {
    let body = json!({
        "kind": fb.kind,
        "message": fb.message,
        "rating": fb.rating,
        "email": fb.email,
        "system": if fb.include_system_info { public_system(sys) } else { Value::Null },
        "app": "nulldust",
        "version": sys.app_version,
    });
    let res = state
        .http
        .post(FEEDBACK_ENDPOINT)
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .timeout(Duration::from_secs(15))
        .json(&body)
        .send()
        .await
        .map_err(|_| "Could not send feedback. Check your internet connection and try again.".to_string())?;
    let status = res.status();
    if !status.is_success() {
        let text = res.text().await.unwrap_or_default();
        let parsed: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let msg = parsed.get("error").and_then(|v| v.as_str()).map(|s| s.to_string());
        return Err(msg.unwrap_or_else(|| format!("Could not send feedback ({}). Please try again later.", status.as_u16())));
    }
    Ok(FeedbackResult {
        ok: true,
        via: "endpoint".to_string(),
        message: "Sent. Thanks for helping make NullDust better!".to_string(),
    })
}

/// JavaScript's `encodeURIComponent` (leaves `A-Z a-z 0-9 - _ . ! ~ * ' ( )` as-is).
fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        let c = b as char;
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '!' | '~' | '*' | '\'' | '(' | ')') {
            out.push(c);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn via_email(fb: &CleanFeedback, sys: &SystemInfo) -> Result<FeedbackResult, String> {
    let mut parts: Vec<String> = vec![fb.message.clone()];
    if let Some(r) = fb.rating {
        parts.push(format!("Rating: {r}/5"));
    }
    if fb.include_system_info {
        parts.push(system_lines(sys));
    }
    let mut body = parts.join("\n\n");
    if char_len(&body) > MAILTO_BODY_MAX {
        body = format!("{}...", take_chars(&body, MAILTO_BODY_MAX));
    }
    let subject = format!("NullDust feedback: {}", fb.kind);
    let url = format!(
        "mailto:{}?subject={}&body={}",
        encode_uri_component(FEEDBACK_EMAIL),
        encode_uri_component(&subject),
        encode_uri_component(&body)
    );
    match open::that(&url) {
        Ok(_) => Ok(FeedbackResult {
            ok: true,
            via: "email".to_string(),
            message: "Your mail app is open with the message ready to send.".to_string(),
        }),
        Err(_) => Err(format!("Could not open your mail app. You can write to {FEEDBACK_EMAIL} directly.")),
    }
}

/// `new Date(ms).toISOString().replace(/[:.]/g, '-')`.
fn iso_file_stamp(ms: i64) -> String {
    let days = ms.div_euclid(DAY_MS);
    let rem = ms.rem_euclid(DAY_MS);
    let (y, mo, d) = civil_from_days(days);
    let h = rem / 3_600_000;
    let mi = (rem / 60_000) % 60;
    let s = (rem / 1000) % 60;
    let milli = rem % 1000;
    format!("{y:04}-{mo:02}-{d:02}T{h:02}-{mi:02}-{s:02}-{milli:03}Z")
}

fn save_locally(state: &AppState, fb: &CleanFeedback, sys: &SystemInfo) -> Result<FeedbackResult, String> {
    let dir = state.data_dir.join("feedback");
    let stamp = iso_file_stamp(now_ms());
    let mut record = Map::new();
    record.insert("kind".to_string(), Value::String(fb.kind.clone()));
    record.insert("message".to_string(), Value::String(fb.message.clone()));
    record.insert("rating".to_string(), fb.rating.map(|r| json!(r)).unwrap_or(Value::Null));
    if let Some(email) = &fb.email {
        record.insert("email".to_string(), Value::String(email.clone()));
    }
    record.insert("includeSystemInfo".to_string(), Value::Bool(fb.include_system_info));
    record.insert(
        "system".to_string(),
        if fb.include_system_info { public_system(sys) } else { Value::Null },
    );
    record.insert("app".to_string(), Value::String("nulldust".to_string()));
    record.insert("version".to_string(), Value::String(sys.app_version.clone()));
    record.insert("createdAt".to_string(), json!(now_ms()));
    let text = serde_json::to_string_pretty(&Value::Object(record)).unwrap_or_default();
    let failed = || "Could not save your feedback on this computer.".to_string();
    std::fs::create_dir_all(&dir).map_err(|_| failed())?;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    use std::io::Write;
    let mut file = opts.open(dir.join(format!("{stamp}.json"))).map_err(|_| failed())?;
    file.write_all(text.as_bytes()).map_err(|_| failed())?;
    Ok(FeedbackResult {
        ok: true,
        via: "saved".to_string(),
        message: "Saved on this computer. Thanks!".to_string(),
    })
}

pub async fn send_feedback(state: &AppState, payload: &Value, sys: &SystemInfo) -> Result<FeedbackResult, String> {
    let fb = validate(payload)?;
    if !FEEDBACK_ENDPOINT.is_empty() {
        return via_endpoint(state, &fb, sys).await;
    }
    if !FEEDBACK_EMAIL.is_empty() {
        return via_email(&fb, sys);
    }
    save_locally(state, &fb, sys)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(v: Value) -> Result<CleanFeedback, String> {
        validate(&v)
    }

    #[test]
    fn validation_messages_match() {
        assert_eq!(payload(json!(null)).err().unwrap(), "Invalid feedback.");
        assert_eq!(payload(json!({"kind": "x"})).err().unwrap(), "Please pick what kind of feedback this is.");
        assert_eq!(payload(json!({"kind": "idea", "message": " hi "})).err().unwrap(), "Please write a little more so we know what you mean.");
        assert_eq!(
            payload(json!({"kind": "idea", "message": "x".repeat(4001)})).err().unwrap(),
            "That message is a bit long. Please keep it under 4000 characters."
        );
        assert_eq!(payload(json!({"kind": "idea", "message": "hello", "rating": 6})).err().unwrap(), "Rating must be from 1 to 5.");
        assert_eq!(payload(json!({"kind": "idea", "message": "hello", "rating": 2.5})).err().unwrap(), "Rating must be from 1 to 5.");
        assert_eq!(payload(json!({"kind": "bug", "message": "hello", "email": "nope"})).err().unwrap(), "That email address does not look right.");
    }

    #[test]
    fn validation_cleans_fields() {
        let fb = payload(json!({"kind": "love", "message": "  hi\r\nthere  ", "rating": null, "email": "  a@b.co ", "includeSystemInfo": true})).unwrap();
        assert_eq!(fb.message, "hi\nthere");
        assert_eq!(fb.rating, None);
        assert_eq!(fb.email.as_deref(), Some("a@b.co"));
        assert!(fb.include_system_info);
    }

    #[test]
    fn uri_component_matches_js() {
        assert_eq!(encode_uri_component("contact@beyond-media.ai"), "contact%40beyond-media.ai");
        assert_eq!(encode_uri_component("NullDust feedback: bug"), "NullDust%20feedback%3A%20bug");
    }
}
