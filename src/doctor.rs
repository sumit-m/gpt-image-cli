//! `gpt-image doctor`: files, sign-in and access checked end to end. Every
//! check runs; the exit code is the first failure's. `--live` also makes one
//! square image and checks its size, since the size sentence is the part the
//! backend is most likely to change.

use std::time::{Instant, SystemTime};

use serde_json::{json, Value};

use crate::auth::store::{AuthState, Store};
use crate::auth::tokens;
use crate::client::CodexClient;
use crate::config::Settings;
use crate::errors::{Error, ExitCode, Result};
use crate::media::image::{self, ImageRequest};
use crate::{models, quota};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Level {
    Ok,
    Warn,
    Fail,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    pub name: String,
    pub level: Level,
    pub detail: String,
    pub hint: String,
    pub exit_code: Option<ExitCode>,
}

fn check(name: &str, level: Level, detail: impl Into<String>) -> Check {
    Check {
        name: name.into(),
        level,
        detail: detail.into(),
        hint: String::new(),
        exit_code: None,
    }
}

fn fail(name: &str, error: &Error) -> Check {
    Check {
        name: name.into(),
        level: Level::Fail,
        detail: error.message.clone(),
        hint: error.hint.clone().unwrap_or_default(),
        exit_code: Some(error.exit_code),
    }
}

pub struct Report {
    pub checks: Vec<Check>,
}

impl Report {
    pub fn ok(&self) -> bool {
        self.checks.iter().all(|c| c.level != Level::Fail)
    }

    pub fn exit_code(&self) -> i32 {
        self.checks
            .iter()
            .find(|c| c.level == Level::Fail)
            .map(|c| c.exit_code.unwrap_or(ExitCode::General) as i32)
            .unwrap_or(0)
    }

    pub fn to_json(&self) -> Value {
        let checks: Vec<Value> = self
            .checks
            .iter()
            .map(|c| {
                let level = match c.level {
                    Level::Ok => "ok",
                    Level::Warn => "warn",
                    Level::Fail => "fail",
                };
                let mut out = json!({"name": c.name, "level": level, "detail": c.detail});
                if !c.hint.is_empty() {
                    out["hint"] = c.hint.clone().into();
                }
                out
            })
            .collect();
        json!({"ok": self.ok(), "checks": checks})
    }

    pub fn to_text(&self) -> String {
        let mut lines = vec!["gpt-image doctor".to_string()];
        for c in &self.checks {
            let symbol = match c.level {
                Level::Ok => "✓",
                Level::Warn => "⚠",
                Level::Fail => "✗",
            };
            lines.push(format!("  {symbol} {}: {}", c.name, c.detail));
            if !c.hint.is_empty() {
                lines.push(format!("      → {}", c.hint));
            }
        }
        lines.push(String::new());
        lines.push(
            if self.ok() {
                "All checks passed."
            } else {
                "Some checks failed."
            }
            .into(),
        );
        lines.join("\n")
    }
}

fn check_files(settings: &Settings) -> Check {
    let text = std::fs::read_to_string(settings.models_path()).unwrap_or_default();
    match models::find(&models::parse(&text), &settings.model) {
        Some(model) => check(
            "Files",
            Level::Ok,
            format!("{} ({} in models.ini)", settings.home.display(), model.id),
        ),
        None => {
            let mut c = check(
                "Files",
                Level::Fail,
                format!(
                    "no {} in {}",
                    settings.model,
                    settings.models_path().display()
                ),
            );
            c.hint = "Keep models.ini next to the gpt-image binary.".into();
            c
        }
    }
}

fn check_credentials(state: Option<&AuthState>) -> Check {
    match state {
        None => fail("Credentials", &tokens::not_logged_in()),
        Some(state) if state.account_id.is_empty() => fail(
            "Credentials",
            &Error::auth("no ChatGPT account in the sign-in").relogin(),
        ),
        Some(state) => {
            let plan = if state.plan.is_empty() {
                "unknown plan"
            } else {
                &state.plan
            };
            check("Credentials", Level::Ok, format!("signed in ({plan})"))
        }
    }
}

fn check_token(state: &AuthState) -> Check {
    let Some(at) = tokens::expiry_time(state) else {
        return check(
            "Access token",
            Level::Warn,
            "expiry unknown (refreshed on a 401)",
        );
    };
    let text = humantime::format_rfc3339_seconds(at).to_string();
    if at <= SystemTime::now() {
        check(
            "Access token",
            Level::Warn,
            format!("expired {text}; refreshed on the next request"),
        )
    } else if tokens::is_expiring(state) {
        check(
            "Access token",
            Level::Ok,
            format!("valid until {text}; refreshed on the next request"),
        )
    } else {
        check("Access token", Level::Ok, format!("valid until {text}"))
    }
}

fn check_access(settings: &Settings) -> Check {
    match CodexClient::new(settings).and_then(|client| quota::codex_limits(&client)) {
        Ok(limits) => check(
            "ChatGPT access",
            Level::Ok,
            format!("plan {}", limits["plan"].as_str().unwrap_or("unknown")),
        ),
        Err(error) => fail("ChatGPT access", &error),
    }
}

/// One 1:1 image, its size compared with models.ini's.
fn check_size(settings: &Settings) -> Check {
    let text = std::fs::read_to_string(settings.models_path()).unwrap_or_default();
    let models = models::parse(&text);
    let Some(model) = models::find(&models, &settings.model) else {
        return check(
            "Size sentence",
            Level::Warn,
            "skipped: no model in models.ini",
        );
    };
    let res = model.res_default.clone().unwrap_or_default();
    let Some(wanted) = model.size_of(&res, "1:1") else {
        return check(
            "Size sentence",
            Level::Warn,
            "skipped: no 1:1 size in models.ini",
        );
    };
    let request = ImageRequest {
        prompt: "A plain grey square tile, flat colour.".into(),
        model: model.id.clone(),
        size: Some(("1:1".into(), wanted)),
        background: "opaque".into(),
    };
    let started = Instant::now();
    let made = CodexClient::new(settings).and_then(|client| image::create(&client, &request, &[]));
    match made {
        Ok((result, headers)) => {
            let _ = quota::remember_limits(settings, &headers);
            let got = imagesize::blob_size(&result.bytes)
                .ok()
                .map(|s| (s.width as u32, s.height as u32));
            let seconds = started.elapsed().as_secs();
            match got {
                Some(size) if size == wanted => check(
                    "Size sentence",
                    Level::Ok,
                    format!("1:1 came back {}x{} as asked ({seconds}s)", size.0, size.1),
                ),
                other => {
                    let mut c = check(
                        "Size sentence",
                        Level::Warn,
                        format!(
                            "1:1 asked {}x{}, got {}",
                            wanted.0,
                            wanted.1,
                            other.map_or("an unreadable image".into(), |(w, h)| format!("{w}x{h}"))
                        ),
                    );
                    c.hint = "The backend changed: update aspect_size_* in models.ini.".into();
                    c
                }
            }
        }
        Err(error) => fail("Size sentence", &error),
    }
}

pub fn run_doctor(settings: &Settings, online: bool, live: bool) -> Result<Report> {
    let mut report = Report {
        checks: vec![
            check("gpt-image version", Level::Ok, env!("CARGO_PKG_VERSION")),
            check_files(settings),
        ],
    };
    let state = Store::new(settings).load()?;
    report.checks.push(check_credentials(state.as_ref()));
    let Some(state) = state else {
        return Ok(report);
    };
    report.checks.push(check_token(&state));
    if !online {
        return Ok(report);
    }
    let access = check_access(settings);
    let reachable = access.level != Level::Fail;
    report.checks.push(access);
    if live && reachable {
        report.checks.push(check_size(settings));
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::store::tests::settings_in;

    #[test]
    fn an_offline_doctor_without_a_login_fails_on_credentials() {
        let settings = settings_in("doctor");
        std::fs::write(settings.models_path(), include_str!("../models.ini")).unwrap();
        let report = run_doctor(&settings, false, false).unwrap();
        assert_eq!(report.checks.len(), 3);
        assert_eq!(report.exit_code(), 3);
        assert!(report
            .to_text()
            .contains("✗ Credentials: Not signed in.\n      → Run `gpt-image login`"));
        assert_eq!(report.to_json()["ok"], false);
    }
}
