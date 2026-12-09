//! The signed-in client for Codex's image endpoints: every call carries a
//! (refreshed) bearer and the ChatGPT account, with the headers Codex sends;
//! a 401 forces one refresh and a retry.

use serde_json::Value;

use crate::auth::tokens;
use crate::config::Settings;
use crate::errors::Result;
use crate::transport::{Headers, HttpClient, Response};

/// The Codex CLI release whose requests these mirror (checked with the
/// 2026-12 probe).
pub const CODEX_VERSION: &str = "0.172.0";
pub const ORIGINATOR: &str = "codex_cli_rs";

pub struct CodexClient<'a> {
    pub settings: &'a Settings,
    http: HttpClient,
}

impl<'a> CodexClient<'a> {
    pub fn new(settings: &'a Settings) -> Result<Self> {
        let agent = format!(
            "{ORIGINATOR}/{CODEX_VERSION} ({}; {})",
            os_name(),
            std::env::consts::ARCH
        );
        Ok(CodexClient {
            settings,
            http: HttpClient::new(
                settings.timeout,
                settings.proxy.as_deref(),
                2,
                settings.verbose,
                &agent,
            )?,
        })
    }

    fn headers(&self, force_refresh: bool) -> Result<Headers> {
        let creds = tokens::resolve_runtime_credentials(self.settings, force_refresh)?;
        Ok(vec![
            (
                "Authorization".into(),
                format!("Bearer {}", creds.access_token),
            ),
            ("ChatGPT-Account-Id".into(), creds.account_id),
            ("originator".into(), ORIGINATOR.into()),
            ("version".into(), CODEX_VERSION.into()),
        ])
    }

    pub fn url(&self, path: &str) -> String {
        format!(
            "{}/{}",
            self.settings.base_url.trim_end_matches('/'),
            path.trim_start_matches('/')
        )
    }

    /// A JSON call on the base URL (or an absolute chatgpt.com URL).
    pub fn request_json(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(Value, Response)> {
        let url = if path.starts_with("https://") {
            if !crate::config::on_domain(path, "chatgpt.com") {
                return Err(crate::errors::Error::general(format!(
                    "Refusing to send the sign-in to {path}."
                )));
            }
            path.to_string()
        } else {
            self.url(path)
        };
        match self
            .http
            .request_json(method, &url, body, &self.headers(false)?)
        {
            Err(error) if error.code.as_deref() == Some("unauthorized") => {
                self.http
                    .request_json(method, &url, body, &self.headers(true)?)
            }
            other => other,
        }
    }

    pub fn fetch(&self, url: &str, cap: u64) -> Result<Vec<u8>> {
        self.http.fetch(url, cap)
    }
}

fn os_name() -> &'static str {
    match std::env::consts::OS {
        "linux" => "Linux",
        "macos" => "Mac OS",
        "windows" => "Windows",
        other => other,
    }
}
