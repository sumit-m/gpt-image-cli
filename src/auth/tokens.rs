//! Token lifecycle: JWT expiry, refresh under the store lock, and the
//! runtime bearer. Parallel jobs share one access token; only refreshes are
//! serialised, and each re-reads the store first so a refresh token is never
//! spent twice.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::auth::oauth;
use crate::auth::store::{now_iso, AuthErrorRecord, AuthState, Store};
use crate::config::Settings;
use crate::errors::{Error, Result};
use crate::transport::{HttpClient, USER_AGENT};

/// Refresh a day before expiry: access tokens last about 10 days, and an
/// image job may start hours after the check.
pub const REFRESH_SKEW_SECONDS: f64 = 86_400.0;

pub fn access_token_expiry(token: &str) -> Option<f64> {
    oauth::decode_jwt_claims(token)
        .get("exp")
        .and_then(Value::as_f64)
}

pub fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// True if the access token is missing or expires within `skew` seconds;
/// false when its expiry is unknown (a 401 refresh covers that).
pub fn is_expiring_at(state: &AuthState, now: f64, skew: f64) -> bool {
    let access = state.tokens.access_token.trim();
    if access.is_empty() {
        return true;
    }
    access_token_expiry(access).is_some_and(|exp| exp <= now + skew)
}

pub fn is_expiring(state: &AuthState) -> bool {
    is_expiring_at(state, now_secs(), REFRESH_SKEW_SECONDS)
}

pub fn auth_client(settings: &Settings) -> Result<HttpClient> {
    HttpClient::new(
        30.0,
        settings.proxy.as_deref(),
        1,
        settings.verbose,
        USER_AGENT,
    )
}

/// Refreshes the access token if it is expiring (or `force`), saves it and
/// returns `(state, refreshed)`. A token another process replaced while we
/// waited for the lock is used as it is.
pub fn ensure_fresh(
    settings: &Settings,
    state: AuthState,
    force: bool,
) -> Result<(AuthState, bool)> {
    if !force && !is_expiring(&state) {
        return Ok((state, false));
    }
    let store = Store::new(settings);
    let _lock = store.lock()?;
    let mut current = store.read_unlocked().unwrap_or_else(|| state.clone());
    let replaced_meanwhile = current.tokens.access_token != state.tokens.access_token;
    if (!force || replaced_meanwhile) && !is_expiring(&current) {
        return Ok((current, false));
    }
    match oauth::refresh(
        &auth_client(settings)?,
        &settings.token_url,
        &current.tokens,
    ) {
        Ok(tokens) => {
            current.tokens = tokens;
            current.adopt_identity();
            current.last_refresh = now_iso();
            current.last_auth_error = None;
            store.write_unlocked(&current)?;
            Ok((current, true))
        }
        Err(error) if error.is_auth() => {
            current.last_auth_error = Some(AuthErrorRecord {
                code: error
                    .code
                    .clone()
                    .unwrap_or_else(|| "refresh_failed".into()),
                message: error.message.clone(),
                relogin_required: error.relogin_required,
                at: now_iso(),
            });
            store.write_unlocked(&current)?;
            Err(error)
        }
        Err(error) => Err(error),
    }
}

pub struct Credentials {
    pub access_token: String,
    pub account_id: String,
}

pub fn not_logged_in() -> Error {
    Error::auth("Not signed in.")
        .code("not_logged_in")
        .hint("Run `gpt-image login` with a ChatGPT Plus or Pro account.")
        .relogin()
}

/// Loads the sign-in, refreshes it if needed, and returns the bearer.
pub fn resolve_runtime_credentials(
    settings: &Settings,
    force_refresh: bool,
) -> Result<Credentials> {
    let state = Store::new(settings).load()?.ok_or_else(not_logged_in)?;
    let (state, _) = ensure_fresh(settings, state, force_refresh)?;
    if state.account_id.is_empty() {
        return Err(Error::auth("The sign-in names no ChatGPT account.")
            .code("no_account")
            .relogin());
    }
    Ok(Credentials {
        access_token: state.tokens.access_token.trim().to_string(),
        account_id: state.account_id,
    })
}

pub fn expiry_time(state: &AuthState) -> Option<SystemTime> {
    access_token_expiry(&state.tokens.access_token)
        .map(|exp| UNIX_EPOCH + Duration::from_secs_f64(exp.max(0.0)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::oauth::tests::jwt;
    use crate::auth::store::tests::{sample, settings_in};
    use serde_json::json;

    #[test]
    fn expiry_comes_from_the_jwt() {
        let mut state = sample();
        state.tokens.access_token = jwt(&json!({"exp": 100_000}));
        assert!(is_expiring_at(&state, 20_000.0, REFRESH_SKEW_SECONDS));
        assert!(!is_expiring_at(&state, 10_000.0, 60.0));
        state.tokens.access_token = "opaque".into();
        assert!(!is_expiring_at(&state, 1e12, 60.0));
        state.tokens.access_token = String::new();
        assert!(is_expiring_at(&state, 0.0, 60.0));
    }

    #[test]
    fn a_fresh_token_needs_no_network_and_a_missing_login_says_so() {
        let settings = settings_in("tokens");
        let mut state = sample();
        state.tokens.access_token = jwt(&json!({"exp": 4_102_444_800u64}));
        Store::new(&settings).save(&state).unwrap();
        let creds = resolve_runtime_credentials(&settings, false).unwrap();
        assert_eq!(creds.access_token, state.tokens.access_token);
        assert_eq!(creds.account_id, "acc-1");
        let error = resolve_runtime_credentials(&settings_in("tokens-empty"), false)
            .err()
            .unwrap();
        assert_eq!(error.code.as_deref(), Some("not_logged_in"));
        assert!(error.relogin_required);
    }

    /// Reads a whole request, so closing never resets the connection.
    fn read_request(stream: &mut std::net::TcpStream) {
        use std::io::Read;
        let mut data = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = stream.read(&mut buf).unwrap_or(0);
            data.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&data);
            if let Some(end) = text.find("\r\n\r\n") {
                let length: usize = text[..end]
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse().unwrap_or(0))
                    })
                    .unwrap_or(0);
                if data.len() >= end + 4 + length {
                    return;
                }
            }
            if n == 0 {
                return;
            }
        }
    }

    /// A token endpoint that answers `replies` requests with a new token each
    /// and counts them.
    fn stub_token_server(replies: usize) -> (String, std::thread::JoinHandle<usize>) {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/oauth/token", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            listener.set_nonblocking(false).unwrap();
            let mut served = 0;
            for stream in listener.incoming().take(replies) {
                let mut stream = stream.unwrap();
                read_request(&mut stream);
                served += 1;
                let body = json!({
                    "access_token": jwt(&json!({"exp": 4_102_444_800u64, "n": served})),
                    "refresh_token": format!("r{}", served + 1),
                })
                .to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
            served
        });
        (url, handle)
    }

    #[test]
    fn parallel_refreshes_spend_the_refresh_token_once() {
        let mut settings = settings_in("parallel");
        let (url, server) = stub_token_server(1);
        settings.token_url = url;
        let mut stale = sample();
        stale.tokens.access_token = jwt(&json!({"exp": 1}));
        Store::new(&settings).save(&stale).unwrap();
        let workers: Vec<_> = (0..4)
            .map(|_| {
                let settings = settings.clone();
                std::thread::spawn(move || resolve_runtime_credentials(&settings, false).unwrap())
            })
            .collect();
        let tokens: Vec<String> = workers
            .into_iter()
            .map(|w| w.join().unwrap().access_token)
            .collect();
        assert_eq!(server.join().unwrap(), 1);
        assert!(tokens.iter().all(|t| *t == tokens[0]));
        let saved = Store::new(&settings).load().unwrap().unwrap();
        assert_eq!(saved.tokens.refresh_token, "r2");
        assert_eq!(saved.tokens.id_token, "i1");
        assert!(saved.last_auth_error.is_none());
    }

    #[test]
    fn a_token_replaced_while_waiting_is_used_without_refreshing() {
        let settings = settings_in("replaced");
        let mut fresh = sample();
        fresh.tokens.access_token = jwt(&json!({"exp": 4_102_444_800u64}));
        Store::new(&settings).save(&fresh).unwrap();
        let mut stale = sample();
        stale.tokens.access_token = jwt(&json!({"exp": 1}));
        let (state, refreshed) = ensure_fresh(&settings, stale, true).unwrap();
        assert!(!refreshed);
        assert_eq!(state.tokens.access_token, fresh.tokens.access_token);
    }
}
