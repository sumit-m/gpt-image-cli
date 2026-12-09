//! What gpt-image prints and writes: the result lines (`model: …`,
//! `saved: …`, `cost: …`), the `.json` sidecar beside each saved image, and
//! imagine's error rendering (`Error: …` and `→ hint`, or JSON on stderr).

use std::io::{IsTerminal, Write};
use std::path::Path;
use std::time::SystemTime;

use serde_json::{Map, Value};

use crate::errors::Error;

/// `model: <id>, <aspect>, <w>x<h>, <quality>, <n>s`, leaving out what's unknown.
pub fn model_line(
    model: &str,
    aspect: Option<&str>,
    size: Option<(usize, usize)>,
    quality: Option<&str>,
    seconds: f64,
) -> String {
    let mut parts = vec![model.to_string()];
    parts.extend(aspect.map(str::to_string));
    parts.extend(size.map(|(w, h)| format!("{w}x{h}")));
    parts.extend(quality.map(str::to_string));
    parts.push(format!("{}s", seconds.round() as u64));
    format!("model: {}", parts.join(", "))
}

pub fn cost_line(usd: f64) -> String {
    format!("cost: ${usd:.2} (estimate)")
}

pub fn saved_line(path: &Path) -> String {
    let shown = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    format!("saved: {}", shown.display())
}

pub struct Record<'a> {
    pub prompt: &'a str,
    pub model_id: &'a str,
    pub aspect_ratio: Option<&'a str>,
    pub resolution: Option<&'a str>,
    pub size: Option<(usize, usize)>,
    pub kind: &'a str,
    pub duration_sec: f64,
    pub created_at: SystemTime,
    pub extra: Vec<(&'a str, Value)>,
}

/// imagine's sidecar keys (no `result_url`: the image comes back inline),
/// then the request fields used.
pub fn sidecar(media: &Path, record: &Record) -> Value {
    let mut map = Map::new();
    let mut put = |key: &str, value: Value| {
        if !value.is_null() {
            map.insert(key.to_string(), value);
        }
    };
    put(
        "name",
        media
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .into(),
    );
    put("prompt", record.prompt.into());
    put("architecture", "openai".into());
    put("model_id", record.model_id.into());
    put("aspect_ratio", record.aspect_ratio.into());
    put("resolution", record.resolution.into());
    put("width", record.size.map(|(w, _)| w).into());
    put("height", record.size.map(|(_, h)| h).into());
    put("type", record.kind.into());
    put(
        "duration_sec",
        ((record.duration_sec * 10.0).round() / 10.0).into(),
    );
    put("status", "success".into());
    put(
        "created_at",
        humantime::format_rfc3339_seconds(record.created_at)
            .to_string()
            .into(),
    );
    for (key, value) in &record.extra {
        put(key, value.clone());
    }
    Value::Object(map)
}

pub fn render_error(error: &Error, as_json: bool) {
    if as_json {
        let mut payload =
            serde_json::json!({"code": error.exit_code as i32, "message": error.message});
        if let Some(code) = &error.code {
            payload["error_code"] = code.as_str().into();
        }
        if let Some(hint) = &error.hint {
            payload["hint"] = hint.as_str().into();
        }
        if let Some(status) = error.status_code {
            payload["status_code"] = status.into();
        }
        if error.relogin_required {
            payload["relogin_required"] = true.into();
        }
        if error.entitlement_denied {
            payload["entitlement_denied"] = true.into();
        }
        eprintln!("{}", serde_json::json!({ "error": payload }));
        return;
    }
    eprintln!("Error: {}", error.message);
    if let Some(hint) = &error.hint {
        eprintln!("  → {hint}");
    }
}

/// A one-line progress status on stderr, only when stderr is a terminal.
pub struct Status {
    enabled: bool,
    shown: bool,
}

impl Status {
    pub fn new() -> Self {
        Status {
            enabled: std::io::stderr().is_terminal(),
            shown: false,
        }
    }

    pub fn update(&mut self, text: &str) {
        if self.enabled {
            eprint!("\r\x1b[2K{text}");
            let _ = std::io::stderr().flush();
            self.shown = true;
        }
    }

    pub fn finish(&mut self) {
        if self.shown {
            eprint!("\r\x1b[2K");
            let _ = std::io::stderr().flush();
            self.shown = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn result_lines_and_sidecar_keys() {
        assert_eq!(
            model_line(
                "gpt-image-2",
                Some("16:9"),
                Some((1672, 941)),
                Some("medium"),
                24.6
            ),
            "model: gpt-image-2, 16:9, 1672x941, medium, 25s"
        );
        assert_eq!(cost_line(0.0104), "cost: $0.01 (estimate)");
        let record = Record {
            prompt: "a fox",
            model_id: "gpt-image-2",
            aspect_ratio: None,
            resolution: Some("1.5MP"),
            size: Some((1536, 1024)),
            kind: "edit",
            duration_sec: 12.34,
            created_at: UNIX_EPOCH + Duration::from_secs(1_795_000_000),
            extra: vec![("quality", "low".into()), ("output_tokens", 343.into())],
        };
        let json = sidecar(Path::new("out/fox.png"), &record);
        assert_eq!(json["name"], "fox.png");
        assert_eq!(json["architecture"], "openai");
        assert_eq!(json["type"], "edit");
        assert_eq!(json["width"], 1536);
        assert_eq!(json["duration_sec"], 12.3);
        assert_eq!(json["output_tokens"], 343);
        assert!(json.get("aspect_ratio").is_none() && json.get("result_url").is_none());
    }
}
