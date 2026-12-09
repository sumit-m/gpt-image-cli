//! ChatGPT sign-in on Codex's public OAuth client: the device-code flow
//! Codex's `codex login --device-auth` uses, and the refresh grant. The
//! endpoints are Codex's (read from its 0.172 binary). Refresh tokens are
//! single-use: each refresh returns a new one, and spending an old one again
//! fails with `refresh_token_reused`.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde_json::{json, Map, Value};

use crate::errors::{Error, ExitCode, Result};
use crate::transport::{Headers, HttpClient};

pub const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
pub const DEVICE_PAGE: &str = "https://auth.openai.com/codex/device";
const USER_CODE_URL: &str = "https://auth.openai.com/api/accounts/deviceauth/usercode";
const DEVICE_TOKEN_URL: &str = "https://auth.openai.com/api/accounts/deviceauth/token";
const DEVICE_REDIRECT_URI: &str = "https://auth.openai.com/deviceauth/callback";
pub const TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
/// The claim namespace holding the ChatGPT account and plan.
const AUTH_CLAIM: &str = "https://api.openai.com/auth";
const PROFILE_CLAIM: &str = "https://api.openai.com/profile";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TokenBlock {
    pub access_token: String,
    pub refresh_token: String,
    pub id_token: String,
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).expect("the system random source failed");
    bytes
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn quote(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

pub fn urlencode(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", quote(k), quote(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// A JWT's payload claims, decoded without verifying; empty on failure.
pub fn decode_jwt_claims(token: &str) -> Map<String, Value> {
    token
        .split('.')
        .nth(1)
        .filter(|_| token.matches('.').count() >= 2)
        .and_then(|part| URL_SAFE_NO_PAD.decode(part.trim_end_matches('=')).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|value| match value {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .unwrap_or_default()
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Identity {
    pub account_id: String,
    pub plan: String,
    pub email: String,
}

/// The ChatGPT account, plan and email from the id token, else the access token.
pub fn identity(tokens: &TokenBlock) -> Identity {
    let from = |token: &str| {
        let claims = decode_jwt_claims(token);
        let auth = claims.get(AUTH_CLAIM).cloned().unwrap_or(Value::Null);
        let text = |value: &Value, key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let email = claims
            .get("email")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| claims.get(PROFILE_CLAIM).map(|p| text(p, "email")))
            .unwrap_or_default();
        Identity {
            account_id: text(&auth, "chatgpt_account_id"),
            plan: text(&auth, "chatgpt_plan_type"),
            email,
        }
    };
    let mut found = from(&tokens.id_token);
    let fallback = from(&tokens.access_token);
    for (mine, other) in [
        (&mut found.account_id, fallback.account_id),
        (&mut found.plan, fallback.plan),
        (&mut found.email, fallback.email),
    ] {
        if mine.is_empty() {
            *mine = other;
        }
    }
    found
}

fn json_headers() -> Headers {
    vec![
        ("Content-Type".into(), "application/json".into()),
        ("Accept".into(), "application/json".into()),
    ]
}

fn text(payload: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| match payload.get(*key) {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeviceCode {
    pub device_auth_id: String,
    pub user_code: String,
    pub interval: u64,
}

pub fn request_device_code(client: &HttpClient) -> Result<DeviceCode> {
    let body = json!({ "client_id": CLIENT_ID }).to_string();
    let response = client
        .request(
            "POST",
            USER_CODE_URL,
            &json_headers(),
            Some(body.as_bytes()),
        )
        .map_err(|e| {
            Error::auth(format!("Could not start the device sign-in: {}", e.message))
                .code("device_code_failed")
                .status(e.status_code)
        })?;
    let payload = response.json()?;
    match (
        text(&payload, &["device_auth_id"]),
        text(&payload, &["user_code", "usercode"]),
    ) {
        (Some(device_auth_id), Some(user_code)) => Ok(DeviceCode {
            device_auth_id,
            user_code,
            interval: text(&payload, &["interval"])
                .and_then(|v| v.parse().ok())
                .unwrap_or(5)
                .clamp(1, 30),
        }),
        _ => Err(Error::auth("The device sign-in reply had no code.").code("device_code_failed")),
    }
}

/// Codex's device grant: an authorization code plus the PKCE pair the server
/// made for it.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceGrant {
    pub authorization_code: String,
    pub code_verifier: String,
}

/// One poll: None while the user hasn't approved yet (403/404).
pub fn poll_device_code(client: &HttpClient, code: &DeviceCode) -> Result<Option<DeviceGrant>> {
    let body =
        json!({ "device_auth_id": code.device_auth_id, "user_code": code.user_code }).to_string();
    match client.request(
        "POST",
        DEVICE_TOKEN_URL,
        &json_headers(),
        Some(body.as_bytes()),
    ) {
        Ok(response) => {
            let payload = response.json()?;
            match (
                text(&payload, &["authorization_code"]),
                text(&payload, &["code_verifier"]),
            ) {
                (Some(authorization_code), Some(code_verifier)) => Ok(Some(DeviceGrant {
                    authorization_code,
                    code_verifier,
                })),
                _ => Err(
                    Error::auth("The device sign-in reply had no authorization code.")
                        .code("device_code_failed"),
                ),
            }
        }
        Err(e) if matches!(e.status_code, Some(403 | 404)) => Ok(None),
        Err(e) => Err(e),
    }
}

fn token_error(error: Error, action: &str) -> Error {
    if error.exit_code != ExitCode::Auth && error.status_code.is_none() {
        return error;
    }
    let lowered = error.message.to_ascii_lowercase();
    let dead = matches!(error.status_code, Some(400 | 401))
        || [
            "invalid_grant",
            "refresh_token_reused",
            "expired",
            "revoked",
        ]
        .iter()
        .any(|w| lowered.contains(w));
    let mapped = Error::auth(format!("ChatGPT {action} failed: {}", error.message))
        .code("grant_invalid")
        .status(error.status_code);
    if dead {
        mapped.relogin()
    } else {
        mapped
    }
}

fn require_tokens(payload: &Value, action: &str) -> Result<TokenBlock> {
    let block = TokenBlock {
        access_token: text(payload, &["access_token"]).unwrap_or_default(),
        refresh_token: text(payload, &["refresh_token"]).unwrap_or_default(),
        id_token: text(payload, &["id_token"]).unwrap_or_default(),
    };
    if block.access_token.is_empty() {
        return Err(
            Error::auth(format!("ChatGPT {action} returned no access token."))
                .code("token_invalid"),
        );
    }
    Ok(block)
}

pub fn exchange_device_grant(client: &HttpClient, grant: &DeviceGrant) -> Result<TokenBlock> {
    let headers = vec![
        (
            "Content-Type".to_string(),
            "application/x-www-form-urlencoded".to_string(),
        ),
        ("Accept".to_string(), "application/json".to_string()),
    ];
    let form = urlencode(&[
        ("grant_type", "authorization_code"),
        ("code", &grant.authorization_code),
        ("redirect_uri", DEVICE_REDIRECT_URI),
        ("client_id", CLIENT_ID),
        ("code_verifier", &grant.code_verifier),
    ]);
    let response = client
        .request("POST", TOKEN_URL, &headers, Some(form.as_bytes()))
        .map_err(|e| token_error(e, "token exchange"))?;
    let block = require_tokens(&response.json()?, "token exchange")?;
    if block.refresh_token.is_empty() {
        return Err(Error::auth("ChatGPT sign-in returned no refresh token.").code("token_invalid"));
    }
    Ok(block)
}

/// A refresh, as Codex sends it (JSON). The reply's refresh and id tokens
/// replace the old ones; when it omits them the old ones stay.
pub fn refresh(client: &HttpClient, token_url: &str, previous: &TokenBlock) -> Result<TokenBlock> {
    if previous.refresh_token.is_empty() {
        return Err(Error::auth("The sign-in has no refresh token.")
            .code("refresh_missing")
            .relogin());
    }
    let body = json!({
        "client_id": CLIENT_ID,
        "grant_type": "refresh_token",
        "refresh_token": previous.refresh_token,
    })
    .to_string();
    let response = client
        .request("POST", token_url, &json_headers(), Some(body.as_bytes()))
        .map_err(|e| token_error(e, "token refresh"))?;
    let mut block = require_tokens(&response.json()?, "token refresh")?;
    if block.refresh_token.is_empty() {
        block.refresh_token = previous.refresh_token.clone();
    }
    if block.id_token.is_empty() {
        block.id_token = previous.id_token.clone();
    }
    Ok(block)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn jwt(claims: &Value) -> String {
        format!("h.{}.s", URL_SAFE_NO_PAD.encode(claims.to_string()))
    }

    #[test]
    fn the_account_comes_from_the_id_token_then_the_access_token() {
        let block = TokenBlock {
            id_token: jwt(&json!({"email": "ada@example.org",
                AUTH_CLAIM: {"chatgpt_account_id": "acc-1"}})),
            access_token: jwt(
                &json!({AUTH_CLAIM: {"chatgpt_plan_type": "plus", "chatgpt_account_id": "other"},
                PROFILE_CLAIM: {"email": "x@example.org"}}),
            ),
            refresh_token: String::new(),
        };
        assert_eq!(
            identity(&block),
            Identity {
                account_id: "acc-1".into(),
                plan: "plus".into(),
                email: "ada@example.org".into()
            }
        );
        assert!(decode_jwt_claims("a.b").is_empty());
    }

    #[test]
    fn dead_grants_ask_for_a_new_sign_in() {
        let reused = Error::auth("refresh_token_reused").status(Some(401));
        assert!(token_error(reused, "token refresh").relogin_required);
        let outage = Error::api("busy", Some(503));
        let mapped = token_error(outage, "token refresh");
        assert!(!mapped.relogin_required && mapped.is_auth());
        let offline = Error::network("down");
        assert_eq!(token_error(offline, "x").exit_code, ExitCode::Network);
        assert_eq!(urlencode(&[("a b", "c/d")]), "a%20b=c%2Fd");
    }
}
