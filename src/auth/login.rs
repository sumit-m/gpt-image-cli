//! Login (device code), logout and status.

use std::time::{Duration, Instant, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::auth::oauth;
use crate::auth::store::{self, Store};
use crate::auth::tokens;
use crate::config::Settings;
use crate::errors::{Error, Result};

/// OpenAI's device codes last 15 minutes.
pub const WAIT_SECONDS: u64 = 15 * 60;

/// Device-code sign-in: prints the page and the code, waits for approval,
/// and stores the tokens. Works the same on a server, so no browser is opened.
pub fn do_login(settings: &Settings) -> Result<Value> {
    let client = tokens::auth_client(settings)?;
    let code = oauth::request_device_code(&client)?;
    eprintln!(
        "Sign in with ChatGPT (Plus or Pro):\n  1. Open {}\n  2. Enter the code {}\n\
         Waiting up to {} minutes...",
        oauth::DEVICE_PAGE,
        code.user_code,
        WAIT_SECONDS / 60
    );
    let deadline = Instant::now() + Duration::from_secs(WAIT_SECONDS);
    let grant = loop {
        if let Some(grant) = oauth::poll_device_code(&client, &code)? {
            break grant;
        }
        if Instant::now() >= deadline {
            return Err(
                Error::auth("The sign-in code expired before it was approved.")
                    .code("device_code_expired")
                    .hint("Run `gpt-image login` again."),
            );
        }
        std::thread::sleep(Duration::from_secs(code.interval));
    };
    let state = store::new_state(oauth::exchange_device_grant(&client, &grant)?);
    if state.account_id.is_empty() {
        return Err(Error::auth("The sign-in named no ChatGPT account.").code("no_account"));
    }
    Store::new(settings).save(&state)?;
    Ok(json!({
        "status": "ok",
        "account": {"email": state.email, "plan": state.plan},
        "home": settings.home.display().to_string(),
    }))
}

pub fn do_logout(settings: &Settings) -> Result<Value> {
    let removed = Store::new(settings).clear()?;
    Ok(json!({"status": "ok", "removed": removed}))
}

/// The sign-in state, without a network refresh. No account id: it would
/// end up in chat.
pub fn do_status(settings: &Settings) -> Result<Value> {
    let Some(state) = Store::new(settings).load()? else {
        return Ok(json!({"logged_in": false, "home": settings.home.display().to_string()}));
    };
    let mut result = json!({
        "logged_in": true,
        "home": settings.home.display().to_string(),
        "account": {"email": state.email, "plan": state.plan},
        "expiring": tokens::is_expiring(&state),
        "last_refresh": state.last_refresh,
    });
    if let Some(exp) = tokens::access_token_expiry(&state.tokens.access_token) {
        let at = UNIX_EPOCH + Duration::from_secs_f64(exp.max(0.0));
        result["expires_at"] = humantime::format_rfc3339_seconds(at).to_string().into();
        result["expires_in_seconds"] = ((exp - tokens::now_secs()).max(0.0) as u64).into();
    }
    if let Some(error) = &state.last_auth_error {
        result["last_auth_error"] = json!({
            "code": error.code, "message": error.message,
            "relogin_required": error.relogin_required, "at": error.at,
        });
    }
    Ok(result)
}
