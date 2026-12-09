//! HTTP transport (after grokcli's `transport.py`): JSON requests, retries
//! for idempotent requests and short 429 waits only, and one mapping from
//! HTTP status to errors. Auth-agnostic: callers pass the `Authorization`
//! header. ureq never forwards `Authorization` on a redirect.

use std::io::Read;
use std::time::Duration;

use serde_json::Value;

use crate::errors::{Error, Result};

pub const USER_AGENT: &str = concat!("gpt-image/", env!("CARGO_PKG_VERSION"));
const RETRYABLE_STATUS: [u16; 4] = [500, 502, 503, 504];
/// A 5xx after a POST means the server may already have acted, so replaying
/// it could make (and charge) a second image. A 429 was refused before any
/// work, so a short wait is retried for every method.
const IDEMPOTENT_METHODS: [&str; 5] = ["GET", "HEAD", "PUT", "DELETE", "OPTIONS"];
const MAX_RATE_LIMIT_WAIT_SECONDS: f64 = 60.0;
const MAX_RESPONSE_BYTES: u64 = 128 * 1024 * 1024;
const MAX_ERROR_BYTES: u64 = 64 * 1024;
const QUOTA_KEYWORDS: [&str; 5] = [
    "quota",
    "usage limit",
    "rate limit",
    "too many requests",
    "limit reached",
];
const MODERATION_KEYWORDS: [&str; 5] = [
    "content policy",
    "moderation",
    "safety",
    "blocked",
    "not allowed",
];

pub type Headers = Vec<(String, String)>;

pub struct HttpClient {
    agent: ureq::Agent,
    max_retries: u32,
    verbose: bool,
}

pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
    /// Lower-case names; only `x-codex-*` and `retry-after` are kept.
    pub headers: Headers,
}

impl Response {
    pub fn json(&self) -> Result<Value> {
        serde_json::from_slice(&self.body).map_err(|_| {
            let preview: String = scrub_ids(&String::from_utf8_lossy(&self.body))
                .chars()
                .take(200)
                .collect();
            Error::api(
                format!("Expected a JSON reply from OpenAI, got: {preview}"),
                Some(self.status),
            )
            .code("invalid_json")
        })
    }
}

fn is_hex_id(word: &str) -> bool {
    let parts: Vec<&str> = word.split('-').collect();
    parts.iter().map(|p| p.len()).collect::<Vec<_>>() == [8, 4, 4, 4, 12]
        && parts
            .iter()
            .all(|p| p.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Replaces account, organisation, user and request ids with `[id]`: error
/// text reaches chat, and the backend's errors may name them.
pub fn scrub_ids(text: &str) -> String {
    const PREFIXES: [&str; 6] = ["org-", "user-", "acct_", "req_", "account-", "proj_"];
    text.split_inclusive(char::is_whitespace)
        .map(|chunk| {
            let word = chunk.trim_end();
            let core =
                word.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_');
            let id = is_hex_id(core)
                || PREFIXES.iter().any(|p| {
                    core.strip_prefix(p).is_some_and(|rest| {
                        rest.len() >= 6
                            && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                            && rest.chars().any(|c| c.is_ascii_digit())
                    })
                });
            if id && !core.is_empty() {
                chunk.replacen(core, "[id]", 1)
            } else {
                chunk.to_string()
            }
        })
        .collect()
}

/// A human message from an OpenAI-style error body (`error.message`,
/// `detail`, `message`), else the raw text; ids scrubbed.
pub fn extract_api_message(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body).trim().to_string();
    if text.is_empty() {
        return String::new();
    }
    let clip = |s: &str| scrub_ids(&s.chars().take(500).collect::<String>());
    let Ok(data) = serde_json::from_str::<Value>(&text) else {
        return clip(&text);
    };
    let field = |value: Option<&Value>| match value {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Object(map)) => map
            .get("message")
            .or_else(|| map.get("code"))
            .and_then(Value::as_str)
            .map(str::to_string),
        _ => None,
    };
    let found = field(data.get("error"))
        .or_else(|| field(data.get("detail")))
        .or_else(|| field(data.get("message")));
    clip(found.as_deref().unwrap_or(&text))
}

fn unauthorized(status: u16, message: &str) -> Error {
    Error::auth(format!("Authentication failed (HTTP {status}): {message}"))
        .code("unauthorized")
        .status(Some(status))
        .relogin()
}

pub fn map_status(status: u16, body: &[u8], retry_after: Option<&str>) -> Error {
    let extracted = extract_api_message(body);
    let message = if extracted.is_empty() {
        format!("HTTP {status}")
    } else {
        extracted
    };
    let lowered = message.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| lowered.contains(w));
    match status {
        401 => unauthorized(status, &message),
        403 if has(&QUOTA_KEYWORDS) => {
            Error::quota(format!("Quota exceeded (HTTP 403): {message}"))
                .status(Some(403))
                .code("quota")
        }
        403 => Error::plan_denied(format!("Access denied (HTTP 403): {message}")).status(Some(403)),
        429 => {
            let wait = retry_after
                .map(|s| format!(" Retry after {s}s."))
                .unwrap_or_default();
            Error::quota(format!("Rate limited (HTTP 429): {message}"))
                .code("rate_limited")
                .status(Some(429))
                .hint(format!(
                    "You hit the plan's image limit or a rate limit.{wait} `gpt-image quota` shows the image limit."
                ))
        }
        400 | 422 if has(&MODERATION_KEYWORDS) => {
            Error::content_filter(format!("Content blocked (HTTP {status}): {message}"))
                .status(Some(status))
                .code("content_filter")
        }
        _ => Error::api(
            format!("OpenAI error (HTTP {status}): {message}"),
            Some(status),
        ),
    }
}

pub fn map_transport(error: &ureq::Transport) -> Error {
    let text = error.to_string();
    let lowered = text.to_ascii_lowercase();
    if lowered.contains("timed out") || lowered.contains("timeout") {
        Error::timeout("Request timed out.")
            .code("timeout")
            .hint("Images take 10-30s; raise --timeout if this repeats.")
    } else if lowered.contains("tls") || lowered.contains("certificate") {
        Error::network(format!("TLS error: {text}")).code("tls_error")
    } else {
        Error::network(format!("Could not reach OpenAI: {text}"))
            .code("network")
            .hint("Check your internet connection or proxy settings.")
    }
}

/// Redacts a bearer for verbose logs, showing at most 4 characters of it.
pub fn mask_auth(auth: Option<&str>) -> String {
    match auth {
        None | Some("") => "(none)".into(),
        Some(value) => match value.strip_prefix("Bearer ") {
            Some(token) if token.len() > 8 => {
                format!("Bearer {}…({} chars)", &token[..4], token.len())
            }
            Some(_) => "Bearer [REDACTED]".into(),
            None => "[REDACTED]".into(),
        },
    }
}

fn backoff_delay(attempt: u32, retry_after: Option<&str>) -> Duration {
    if let Some(seconds) = retry_after.and_then(|s| s.trim().parse::<f64>().ok()) {
        return Duration::from_secs_f64(seconds.clamp(0.1, MAX_RATE_LIMIT_WAIT_SECONDS));
    }
    Duration::from_secs_f64(0.3 * 2f64.powi(attempt as i32))
}

fn short_wait(retry_after: Option<&str>) -> bool {
    retry_after
        .and_then(|s| s.trim().parse::<f64>().ok())
        .is_some_and(|s| s <= MAX_RATE_LIMIT_WAIT_SECONDS)
}

fn read_capped(response: ureq::Response, cap: u64) -> std::io::Result<Vec<u8>> {
    let mut body = Vec::new();
    response
        .into_reader()
        .take(cap + 1)
        .read_to_end(&mut body)?;
    Ok(body)
}

fn kept_headers(response: &ureq::Response) -> Headers {
    response
        .headers_names()
        .into_iter()
        .filter(|name| name.starts_with("x-codex-") || name == "retry-after")
        .filter_map(|name| {
            let value = response.header(&name)?.to_string();
            Some((name, value))
        })
        .collect()
}

impl HttpClient {
    pub fn new(
        timeout: f64,
        proxy: Option<&str>,
        max_retries: u32,
        verbose: bool,
        user_agent: &str,
    ) -> Result<Self> {
        let mut builder = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs_f64(timeout))
            .user_agent(user_agent);
        builder = match proxy {
            Some(url) => builder.proxy(
                ureq::Proxy::new(url)
                    .map_err(|e| Error::usage(format!("Invalid proxy {url}: {e}")))?,
            ),
            None => builder.try_proxy_from_env(true),
        };
        Ok(HttpClient {
            agent: builder.build(),
            max_retries,
            verbose,
        })
    }

    fn log_request(&self, method: &str, url: &str, headers: &Headers) {
        if self.verbose {
            let auth = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                .map(|(_, v)| v.as_str());
            eprintln!("> {method} {url}\n> Authorization: {}", mask_auth(auth));
        }
    }

    /// One request, retrying transient failures for idempotent methods and
    /// short 429 waits for any.
    pub fn request(
        &self,
        method: &str,
        url: &str,
        headers: &Headers,
        body: Option<&[u8]>,
    ) -> Result<Response> {
        let method = method.to_ascii_uppercase();
        let idempotent = IDEMPOTENT_METHODS.contains(&method.as_str());
        let mut attempt = 0;
        loop {
            self.log_request(&method, url, headers);
            let mut request = self.agent.request(&method, url);
            for (key, value) in headers {
                request = request.set(key, value);
            }
            let outcome = match body {
                Some(bytes) => request.send_bytes(bytes),
                None => request.call(),
            };
            let retries_left = attempt < self.max_retries;
            match outcome {
                Ok(response) => {
                    let status = response.status();
                    let kept = kept_headers(&response);
                    let body = read_capped(response, MAX_RESPONSE_BYTES).map_err(|e| {
                        Error::network(format!("Could not read the reply from OpenAI: {e}"))
                    })?;
                    if body.len() as u64 > MAX_RESPONSE_BYTES {
                        return Err(Error::general(format!(
                            "Response exceeded {MAX_RESPONSE_BYTES} bytes; refusing to buffer."
                        ))
                        .code("response_too_large"));
                    }
                    if self.verbose {
                        eprintln!("< {status} ({} bytes)", body.len());
                    }
                    return Ok(Response {
                        status,
                        body,
                        headers: kept,
                    });
                }
                Err(ureq::Error::Status(status, response)) => {
                    let retry_after = response.header("retry-after").map(str::to_string);
                    let body = read_capped(response, MAX_ERROR_BYTES).unwrap_or_default();
                    if self.verbose {
                        eprintln!("< {status} ({} bytes): {}", body.len(), extract_api_message(&body));
                    }
                    let retry = retries_left
                        && ((RETRYABLE_STATUS.contains(&status) && idempotent)
                            || (status == 429 && short_wait(retry_after.as_deref())));
                    if retry {
                        std::thread::sleep(backoff_delay(attempt, retry_after.as_deref()));
                        attempt += 1;
                        continue;
                    }
                    return Err(map_status(status, &body, retry_after.as_deref()));
                }
                Err(ureq::Error::Transport(transport)) => {
                    // A POST may have reached the server before the connection dropped.
                    if idempotent && retries_left {
                        std::thread::sleep(backoff_delay(attempt, None));
                        attempt += 1;
                        continue;
                    }
                    return Err(map_transport(&transport));
                }
            }
        }
    }

    pub fn request_json(
        &self,
        method: &str,
        url: &str,
        json_body: Option<&Value>,
        headers: &Headers,
    ) -> Result<(Value, Response)> {
        let mut merged = headers.clone();
        let body = json_body.map(|value| value.to_string().into_bytes());
        if body.is_some()
            && !merged
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        {
            merged.push(("Content-Type".into(), "application/json".into()));
        }
        let response = self.request(method, url, &merged, body.as_deref())?;
        Ok((response.json()?, response))
    }

    /// The bytes at a public URL, sent without credentials.
    pub fn fetch(&self, url: &str, cap: u64) -> Result<Vec<u8>> {
        self.log_request("GET", url, &Vec::new());
        match self.agent.get(url).call() {
            Ok(response) => {
                let body = read_capped(response, cap)
                    .map_err(|e| Error::network(format!("Could not download {url}: {e}")))?;
                if body.len() as u64 > cap {
                    return Err(Error::usage(format!(
                        "{url} is larger than {} MB.",
                        cap >> 20
                    )));
                }
                Ok(body)
            }
            Err(ureq::Error::Status(status, _)) => Err(Error::usage(format!(
                "Could not download {url} (HTTP {status})."
            ))),
            Err(ureq::Error::Transport(transport)) => Err(map_transport(&transport)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::ExitCode;

    #[test]
    fn statuses_map_to_exit_codes() {
        assert!(map_status(401, b"", None).relogin_required);
        let quota = map_status(403, br#"{"error":{"message":"Usage limit reached"}}"#, None);
        assert_eq!(quota.exit_code, ExitCode::Quota);
        assert!(map_status(403, b"nope", None).entitlement_denied);
        let limited = map_status(429, b"", Some("7"));
        assert_eq!(limited.exit_code, ExitCode::Quota);
        assert!(limited.hint.unwrap().contains("Retry after 7s."));
        let blocked = map_status(
            400,
            br#"{"error":{"message":"Your request was rejected by the safety system."}}"#,
            None,
        );
        assert_eq!(blocked.exit_code, ExitCode::ContentFilter);
        let other = map_status(
            400,
            br#"{"detail":"GIF output is not enabled for this request"}"#,
            None,
        );
        assert_eq!(
            other.message,
            "OpenAI error (HTTP 400): GIF output is not enabled for this request"
        );
    }

    #[test]
    fn error_text_leaves_out_ids() {
        assert_eq!(
            scrub_ids("Limit for org-AbCdEfGh1234 (request 0f1e2d3c-4b5a-4968-8776-a5b4c3d2e1f0)."),
            "Limit for [id] (request [id])."
        );
        assert_eq!(scrub_ids("user-Ab12Cd34Ef56Gh78 over"), "[id] over");
        assert_eq!(
            scrub_ids("a user-friendly message"),
            "a user-friendly message"
        );
        assert_eq!(
            extract_api_message(br#"{"error":{"message":"bad for acct_1234567890"}}"#),
            "bad for [id]"
        );
    }

    #[test]
    fn bearers_and_waits() {
        assert_eq!(
            mask_auth(Some("Bearer abcdefghijkl")),
            "Bearer abcd…(12 chars)"
        );
        assert_eq!(mask_auth(Some("Bearer short")), "Bearer [REDACTED]");
        assert!(short_wait(Some("20")) && !short_wait(Some("3600")) && !short_wait(None));
        assert_eq!(backoff_delay(0, Some("99")), Duration::from_secs(60));
    }
}
