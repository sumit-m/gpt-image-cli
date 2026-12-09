//! Settings. Precedence for each: command-line flag > environment variable >
//! `config.ini` `[settings]` > built-in default. Every file lives next to the
//! binary, so the tool is portable.

use std::path::{Path, PathBuf};

use crate::ini;

pub const DEFAULT_BASE_URL: &str = "https://chatgpt.com/backend-api/codex";
pub const DEFAULT_MODEL: &str = "gpt-image-2";
pub const DEFAULT_TIMEOUT_SECONDS: f64 = 300.0;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Overrides {
    pub base_url: Option<String>,
    pub timeout: Option<String>,
    pub proxy: Option<String>,
    pub verbose: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub home: PathBuf,
    pub base_url: String,
    pub model: String,
    pub timeout: f64,
    pub proxy: Option<String>,
    pub verbose: bool,
    /// Fixed to OpenAI's; tests point it at a stub.
    pub token_url: String,
}

impl Settings {
    pub fn config_path(&self) -> PathBuf {
        self.home.join("config.ini")
    }
    pub fn lock_path(&self) -> PathBuf {
        self.home.join("config.ini.lock")
    }
    pub fn models_path(&self) -> PathBuf {
        self.home.join("models.ini")
    }
    pub fn presets_path(&self) -> PathBuf {
        self.home.join("presets.ini")
    }
}

/// The folder holding the binary and its files.
pub fn home_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// The host of an https URL, lower-case; None for anything else.
pub fn https_host(url: &str) -> Option<String> {
    let rest = url.trim().strip_prefix("https://")?;
    Some(
        rest.split(['/', '?', '#'])
            .next()?
            .rsplit('@')
            .next()?
            .split(':')
            .next()?
            .to_ascii_lowercase(),
    )
}

pub fn on_domain(url: &str, domain: &str) -> bool {
    https_host(url).is_some_and(|host| host == domain || host.ends_with(&format!(".{domain}")))
}

/// Pins the base URL to HTTPS on chatgpt.com: the ChatGPT bearer must never
/// go to another host. A bad override falls back to the default.
pub fn validate_base_url(candidate: &str) -> String {
    let value = candidate.trim().trim_end_matches('/');
    if on_domain(value, "chatgpt.com") {
        value.to_string()
    } else {
        DEFAULT_BASE_URL.to_string()
    }
}

fn first(values: &[Option<String>]) -> Option<String> {
    values
        .iter()
        .flatten()
        .find(|v| !v.trim().is_empty())
        .map(|v| v.trim().to_string())
}

fn truthy(value: Option<String>) -> bool {
    !matches!(
        value
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "" | "0" | "false" | "no" | "off"
    )
}

pub fn resolve(
    overrides: &Overrides,
    env: &dyn Fn(&str) -> Option<String>,
    file_text: &str,
    home: PathBuf,
) -> Settings {
    let sections = ini::parse(file_text);
    let file = |key: &str| {
        ini::section(&sections, "settings")
            .and_then(|fields| ini::get(fields, key))
            .map(str::to_string)
    };
    let base_url = validate_base_url(
        &first(&[
            overrides.base_url.clone(),
            env("GPT_IMAGE_BASE_URL"),
            file("base-url"),
        ])
        .unwrap_or_else(|| DEFAULT_BASE_URL.to_string()),
    );
    let timeout = first(&[
        overrides.timeout.clone(),
        env("GPT_IMAGE_TIMEOUT"),
        file("timeout"),
    ])
    .and_then(|v| v.parse::<f64>().ok())
    .map(|v| v.max(1.0))
    .unwrap_or(DEFAULT_TIMEOUT_SECONDS);
    let proxy = first(&[
        overrides.proxy.clone(),
        env("HTTPS_PROXY"),
        env("https_proxy"),
        env("ALL_PROXY"),
        file("proxy"),
    ]);
    Settings {
        home,
        base_url,
        model: file("model").unwrap_or_else(|| DEFAULT_MODEL.to_string()),
        timeout,
        proxy,
        verbose: overrides.verbose || truthy(env("GPT_IMAGE_VERBOSE")),
        token_url: crate::auth::oauth::TOKEN_URL.to_string(),
    }
}

pub fn load(overrides: &Overrides) -> Settings {
    let home = home_dir();
    let text = std::fs::read_to_string(home.join("config.ini")).unwrap_or_default();
    resolve(overrides, &|key| std::env::var(key).ok(), &text, home)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_urls_off_chatgpt_fall_back() {
        assert_eq!(
            validate_base_url("https://chatgpt.com/backend-api/codex/"),
            "https://chatgpt.com/backend-api/codex"
        );
        for bad in [
            "http://chatgpt.com/x",
            "https://chatgpt.com.evil.com/x",
            "https://evil.com/chatgpt.com",
            "https://u@evil.com/",
            "",
        ] {
            assert_eq!(validate_base_url(bad), DEFAULT_BASE_URL, "{bad}");
        }
        assert!(on_domain(
            "https://auth.openai.com/oauth/token",
            "openai.com"
        ));
    }

    #[test]
    fn flags_beat_env_beat_the_file() {
        let file = "[settings]\ntimeout=20\nproxy=http://file\n[login]\ntimeout=99\n";
        let env = |key: &str| (key == "GPT_IMAGE_TIMEOUT").then(|| "40".to_string());
        let none = Overrides::default();
        let from_env = resolve(&none, &env, file, PathBuf::from("h"));
        assert_eq!(from_env.timeout, 40.0);
        assert_eq!(from_env.proxy.as_deref(), Some("http://file"));
        assert_eq!(from_env.model, DEFAULT_MODEL);
        let flagged = Overrides {
            timeout: Some("0.5".into()),
            verbose: true,
            ..none
        };
        let from_flag = resolve(&flagged, &env, file, PathBuf::from("h"));
        assert_eq!(from_flag.timeout, 1.0);
        assert!(from_flag.verbose);
    }
}
