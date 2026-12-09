//! Cost and limits. Cost is an estimate: each response's `usage` tokens at
//! OpenAI's gpt-image-2 list prices (what the Image API would bill; the plan
//! itself bills nothing per image). The plan's image limit comes only in the
//! `x-codex-*` headers of an image response, so the last one seen is kept in
//! `config.ini` `[limits]`; Codex's usage endpoint has the general limits.

use std::time::{Duration, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::auth::store::{now_iso, Store};
use crate::client::CodexClient;
use crate::config::Settings;
use crate::errors::Result;
use crate::media::image::Usage;

/// USD per 1M tokens, gpt-image-2 list prices (genai-prices, verified 2026-10-14).
pub const TEXT_INPUT_PER_M: f64 = 5.0;
pub const IMAGE_INPUT_PER_M: f64 = 8.0;
pub const IMAGE_OUTPUT_PER_M: f64 = 30.0;
/// Typical output tokens of one image (low 301-343, medium ~600, transparent ~1400).
const TYPICAL_OUTPUT_TOKENS: u64 = 600;
/// Input image tokens per 1536x1024 reference (probe).
const TOKENS_PER_REFERENCE: u64 = 1536;
const USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const LIMITS: &str = "limits";

pub fn cost(usage: &Usage) -> f64 {
    let usd = (usage.input_text_tokens as f64 * TEXT_INPUT_PER_M
        + usage.input_image_tokens as f64 * IMAGE_INPUT_PER_M
        + usage.output_tokens as f64 * IMAGE_OUTPUT_PER_M)
        / 1_000_000.0;
    (usd * 10_000.0).round() / 10_000.0
}

pub fn estimate(count: u32, references: u32) -> f64 {
    let each = Usage {
        input_text_tokens: 50,
        input_image_tokens: references as u64 * TOKENS_PER_REFERENCE,
        output_tokens: TYPICAL_OUTPUT_TOKENS,
    };
    cost(&each) * count as f64
}

const KEPT: [(&str, &str); 5] = [
    ("x-codex-active-limit", "limit"),
    ("x-codex-plan-type", "plan"),
    ("x-codex-primary-window-minutes", "window-minutes"),
    ("x-codex-primary-used-percent", "used-percent"),
    ("x-codex-primary-reset-at", "reset-at"),
];

/// Keeps an image response's limit headers; nothing when it had none.
pub fn remember_limits(settings: &Settings, headers: &[(String, String)]) -> Result<()> {
    let mut fields: Vec<(&str, String)> = KEPT
        .iter()
        .filter_map(|(header, key)| {
            headers
                .iter()
                .find(|(name, _)| name == header)
                .map(|(_, value)| (*key, value.clone()))
        })
        .collect();
    if !fields.iter().any(|(key, _)| *key == "used-percent") {
        return Ok(());
    }
    fields.push(("seen-at", now_iso()));
    let store = Store::new(settings);
    let _lock = store.lock()?;
    store.write_section_unlocked(LIMITS, Some(&fields))
}

fn number(text: Option<&str>) -> Option<f64> {
    text.and_then(|t| t.trim().parse().ok())
}

fn iso(epoch: f64) -> String {
    humantime::format_rfc3339_seconds(UNIX_EPOCH + Duration::from_secs_f64(epoch.max(0.0)))
        .to_string()
}

/// The image limit as last seen; a window that has reset since counts as unused.
pub fn image_limit(settings: &Settings, now: f64) -> Option<Value> {
    let fields = Store::new(settings).section(LIMITS)?;
    let get = |key: &str| crate::ini::get(&fields, key);
    let reset_at = number(get("reset-at"));
    let reset_since = reset_at.is_some_and(|at| at <= now);
    let used = if reset_since {
        Some(0.0)
    } else {
        number(get("used-percent"))
    };
    Some(json!({
        "limit": get("limit"),
        "plan": get("plan"),
        "window_minutes": number(get("window-minutes")),
        "used_percent": used,
        "resets_at": reset_at.filter(|_| !reset_since).map(iso),
        "seen_at": get("seen-at"),
    }))
}

fn window(value: &Value) -> Value {
    json!({
        "used_percent": value.get("used_percent"),
        "window_minutes": value.get("limit_window_seconds").and_then(Value::as_f64).map(|s| s / 60.0),
        "resets_at": value.get("reset_at").and_then(Value::as_f64).map(iso),
    })
}

/// Codex's general limits (shared with Codex agents on the account).
pub fn codex_limits(client: &CodexClient) -> Result<Value> {
    let (data, _) = client.request_json("GET", USAGE_URL, None)?;
    let limits = data.get("rate_limit").cloned().unwrap_or(Value::Null);
    Ok(json!({
        "plan": data.get("plan_type"),
        "primary": limits.get("primary_window").map(window),
        "secondary": limits.get("secondary_window").map(window),
    }))
}

fn hours(minutes: Option<f64>) -> String {
    match minutes {
        Some(m) if m >= 1440.0 && m % 1440.0 == 0.0 => format!("{}-day", m / 1440.0),
        Some(m) if m >= 60.0 => format!("{}-hour", (m / 60.0).round()),
        Some(m) => format!("{m}-minute"),
        None => "unknown".into(),
    }
}

fn line(name: &str, window: &Value) -> String {
    let used = window["used_percent"]
        .as_f64()
        .map_or("?".into(), |p| format!("{p}%"));
    let resets = window["resets_at"]
        .as_str()
        .map(|at| format!(", resets {at}"))
        .unwrap_or_default();
    format!(
        "{name}: {used} used of the {} window{resets}",
        hours(window["window_minutes"].as_f64())
    )
}

pub fn format_text(summary: &Value) -> String {
    let mut lines = Vec::new();
    match &summary["image_limit"] {
        Value::Null => lines.push("Image limit: not seen yet (shown after the first image)".into()),
        limit => {
            let seen = limit["seen_at"].as_str().unwrap_or("?");
            lines.push(format!("{} (as of {seen})", line("Image limit", limit)));
        }
    }
    match &summary["codex_limits"] {
        Value::Null => {}
        codex => {
            for key in ["primary", "secondary"] {
                if codex[key].is_object() {
                    lines.push(line(&format!("Codex {key} limit"), &codex[key]));
                }
            }
        }
    }
    if let Some(job) = summary.get("estimate") {
        lines.push(format!(
            "Estimate: {} image(s), {} reference(s): ${:.2} at API list prices",
            job["count"],
            job["references"],
            job["cost"].as_f64().unwrap_or(0.0)
        ));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::store::tests::settings_in;

    #[test]
    fn cost_is_tokens_at_list_prices() {
        let low = Usage {
            input_text_tokens: 18,
            input_image_tokens: 0,
            output_tokens: 343,
        };
        assert_eq!(cost(&low), 0.0104);
        let edit = Usage {
            input_text_tokens: 18,
            input_image_tokens: 1536,
            output_tokens: 343,
        };
        assert_eq!(cost(&edit), 0.0227);
        assert!((estimate(2, 0) - 0.0365).abs() < 0.001);
    }

    #[test]
    fn limits_are_kept_from_headers_and_age_out() {
        let settings = settings_in("limits");
        std::fs::write(settings.config_path(), "[login]\naccess-token=a\n").unwrap();
        let headers: Vec<(String, String)> = [
            ("x-codex-active-limit", "imagegen_premium"),
            ("x-codex-primary-used-percent", "2"),
            ("x-codex-primary-window-minutes", "1440"),
            ("x-codex-primary-reset-at", "2000"),
            (
                "x-codex-imagegen-request-id",
                "0f1e2d3c-4b5a-4968-8776-a5b4c3d2e1f0",
            ),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        remember_limits(&settings, &headers).unwrap();
        let text = std::fs::read_to_string(settings.config_path()).unwrap();
        assert!(text.contains("access-token=a") && !text.contains("0f1e2d3c"));
        let limit = image_limit(&settings, 1000.0).unwrap();
        assert_eq!(limit["used_percent"], 2.0);
        assert_eq!(limit["limit"], "imagegen_premium");
        let summary = json!({"image_limit": limit, "codex_limits": null});
        assert!(format_text(&summary)
            .starts_with("Image limit: 2% used of the 1-day window, resets 1970-01-01T00:33:20Z"));
        assert_eq!(image_limit(&settings, 3000.0).unwrap()["used_percent"], 0.0);
        remember_limits(&settings, &[]).unwrap();
        assert!(image_limit(&settings, 1000.0).is_some());
    }
}
