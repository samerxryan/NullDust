//! Tips ("buy the maker a coffee") profile and checkout. Mirrors `electron/services/tips.ts`.

use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::models::{TipCheckout, TipsProfile};
use crate::state::AppState;
use crate::util::{js_round, now_ms, take_chars};

const TIPS_API: &str = "https://beyond-media.ai/api/tips";
const TIPS_CREATOR: &str = "beyond-apps";
const TIPS_RETURN_URL: &str = "https://beyond-media.ai/tips?creator=beyond-apps";

const TIMEOUT: Duration = Duration::from_millis(15_000);
const PROFILE_TTL_MS: i64 = 10 * 60_000;
const MAX_NAME: usize = 60;
const MAX_MESSAGE: usize = 280;

fn server_message(body: &Value) -> Option<String> {
    let obj = body.as_object()?;
    for k in ["error", "message", "detail"] {
        let Some(v) = obj.get(k) else { continue };
        if let Some(s) = v.as_str() {
            if !s.trim().is_empty() {
                return Some(take_chars(s.trim(), 200));
            }
        }
        if let Some(inner) = v.as_object() {
            if let Some(m) = inner.get("message").and_then(|m| m.as_str()) {
                return Some(take_chars(m.trim(), 200));
            }
        }
    }
    None
}

async fn request(state: &AppState, url: &str, post_body: Option<&Value>) -> Result<Value, String> {
    let request = match post_body {
        Some(body) => state
            .http
            .post(url)
            .header("content-type", "application/json")
            .header("accept", "application/json")
            .json(body),
        None => state.http.get(url).header("accept", "application/json"),
    };
    let res = request.timeout(TIMEOUT).send().await.map_err(|err| {
        if err.is_timeout() {
            "The tips service took too long to answer. Please try again.".to_string()
        } else {
            "Could not reach the tips service. Check your internet connection.".to_string()
        }
    })?;
    let status = res.status();
    let text = res.text().await.unwrap_or_default();
    let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(server_message(&body)
            .unwrap_or_else(|| format!("The tips service returned an error ({}).", status.as_u16())));
    }
    Ok(body)
}

fn num(v: Option<&Value>, fallback: f64) -> f64 {
    match v.and_then(|v| v.as_f64()) {
        Some(n) if n.is_finite() => n,
        _ => fallback,
    }
}

fn str_or(v: Option<&Value>, fallback: &str) -> String {
    match v.and_then(|v| v.as_str()) {
        Some(s) => s.to_string(),
        None => fallback.to_string(),
    }
}

fn to_profile(body: &Value) -> Result<TipsProfile, String> {
    let unexpected = || "The tips service sent an unexpected answer.".to_string();
    let outer = body.as_object().ok_or_else(unexpected)?;
    let c: &Map<String, Value> = outer.get("creator").and_then(|v| v.as_object()).ok_or_else(unexpected)?;
    let min = num(c.get("min"), 1.0).max(0.0);
    let max = num(c.get("max"), 500.0).max(min);
    let presets: Vec<f64> = match c.get("presets") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|p| p.as_f64())
            .filter(|p| p.is_finite() && *p >= min && *p <= max)
            .take(8)
            .collect(),
        _ => Vec::new(),
    };
    let name = str_or(c.get("name"), "Beyond Apps");
    let tagline = str_or(c.get("tagline"), "");
    let currency = str_or(c.get("currency"), "usd").to_lowercase();
    let supporters = js_round(num(outer.get("supporterCount"), 0.0));
    let supporter_count = if supporters > 0.0 { supporters as u64 } else { 0 };
    Ok(TipsProfile { name, tagline, currency, presets, min, max, supporter_count })
}

pub async fn get_tips_profile(state: &AppState) -> Result<TipsProfile, String> {
    // Holding the cache lock across the request also de-duplicates concurrent refreshes.
    let mut guard = state.tips.lock().await;
    if let Some(profile) = &guard.profile {
        if now_ms() - guard.at < PROFILE_TTL_MS {
            return Ok(profile.clone());
        }
    }
    let url = format!("{TIPS_API}?creator={TIPS_CREATOR}");
    let body = request(state, &url, None).await?;
    let profile = to_profile(&body)?;
    guard.profile = Some(profile.clone());
    guard.at = now_ms();
    Ok(profile)
}

fn clean_text(v: Option<&Value>, max: usize) -> String {
    let Some(s) = v.and_then(|v| v.as_str()) else { return String::new() };
    // Strip control characters, collapse whitespace runs.
    let cleaned: String = s
        .chars()
        .map(|c| if (c as u32) <= 0x1f || c as u32 == 0x7f { ' ' } else { c })
        .collect();
    let joined = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    take_chars(&joined, max)
}

pub async fn create_tip_checkout(state: &AppState, req: &Value) -> Result<TipCheckout, String> {
    let Some(obj) = req.as_object() else { return Err("Invalid tip.".to_string()) };
    let Some(amount) = obj.get("amount").and_then(|v| v.as_f64()).filter(|a| a.is_finite()) else {
        return Err("Please choose an amount.".to_string());
    };

    let cached = state.tips.lock().await.profile.clone();
    let profile = match cached {
        Some(p) => p,
        None => get_tips_profile(state).await?,
    };
    if amount < profile.min || amount > profile.max {
        return Err(format!(
            "Please choose an amount between {} and {} {}.",
            profile.min,
            profile.max,
            profile.currency.to_uppercase()
        ));
    }

    let body = json!({
        "creator": TIPS_CREATOR,
        "amount": amount,
        "name": clean_text(obj.get("name"), MAX_NAME),
        "message": clean_text(obj.get("message"), MAX_MESSAGE),
        "monthly": obj.get("monthly") == Some(&Value::Bool(true)),
        "returnUrl": TIPS_RETURN_URL,
    });
    let response = request(state, TIPS_API, Some(&body)).await?;
    let url = match response.as_object().and_then(|o| o.get("url")) {
        Some(Value::String(u)) => u.clone(),
        _ => return Err("The tips service did not return a checkout link.".to_string()),
    };
    match url::Url::parse(&url) {
        Ok(parsed) if parsed.scheme() == "https" => Ok(TipCheckout { url }),
        _ => Err("The tips service returned an invalid checkout link.".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_defaults_and_filters_presets() {
        let body = json!({
            "creator": { "name": "Maker", "min": 2, "max": 100, "presets": [1, 5, 10, 50, 200, "x", 7], "currency": "EUR" },
            "supporterCount": 3.6
        });
        let p = to_profile(&body).unwrap();
        assert_eq!(p.name, "Maker");
        assert_eq!(p.tagline, "");
        assert_eq!(p.currency, "eur");
        assert_eq!(p.presets, vec![5.0, 10.0, 50.0, 7.0]);
        assert_eq!(p.min, 2.0);
        assert_eq!(p.max, 100.0);
        assert_eq!(p.supporter_count, 4);
        assert!(to_profile(&json!({"creator": "nope"})).is_err());
    }

    #[test]
    fn clean_text_collapses_whitespace_and_controls() {
        assert_eq!(clean_text(Some(&json!("  hi\u{0007}\n there  ")), 60), "hi there");
        assert_eq!(clean_text(Some(&json!("abcdef")), 3), "abc");
        assert_eq!(clean_text(None, 60), "");
        assert_eq!(clean_text(Some(&json!(42)), 60), "");
    }
}
