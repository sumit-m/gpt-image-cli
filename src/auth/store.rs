//! The sign-in, kept in the `[login]` section of `config.ini` next to the
//! binary (never `~/.codex`: a Codex agent on the same account keeps its own
//! refresh token, so neither signs the other out). Only that section is
//! rewritten; `[settings]` and `[limits]` survive.

use std::time::SystemTime;

use crate::auth::oauth::{self, TokenBlock};
use crate::config::Settings;
use crate::errors::{Error, Result};
use crate::{fsutil, ini};

const SECTION: &str = "login";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AuthErrorRecord {
    pub code: String,
    pub message: String,
    pub relogin_required: bool,
    pub at: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AuthState {
    pub tokens: TokenBlock,
    pub account_id: String,
    pub email: String,
    pub plan: String,
    pub last_refresh: String,
    pub last_auth_error: Option<AuthErrorRecord>,
}

pub fn now_iso() -> String {
    humantime::format_rfc3339_seconds(SystemTime::now()).to_string()
}

pub fn new_state(tokens: TokenBlock) -> AuthState {
    let mut state = AuthState {
        tokens,
        last_refresh: now_iso(),
        ..AuthState::default()
    };
    state.adopt_identity();
    state
}

impl AuthState {
    /// Takes the account, email and plan from the tokens, keeping what they omit.
    pub fn adopt_identity(&mut self) {
        let identity = oauth::identity(&self.tokens);
        for (mine, found) in [
            (&mut self.account_id, identity.account_id),
            (&mut self.email, identity.email),
            (&mut self.plan, identity.plan),
        ] {
            if !found.is_empty() {
                *mine = found;
            }
        }
    }
}

fn to_fields(state: &AuthState) -> Vec<(&'static str, String)> {
    let mut fields = vec![
        ("access-token", state.tokens.access_token.clone()),
        ("refresh-token", state.tokens.refresh_token.clone()),
        ("id-token", state.tokens.id_token.clone()),
        ("account-id", state.account_id.clone()),
        ("email", state.email.clone()),
        ("plan", state.plan.clone()),
        ("last-refresh", state.last_refresh.clone()),
        ("updated-at", now_iso()),
    ];
    if let Some(error) = &state.last_auth_error {
        fields.extend([
            ("last-auth-error-code", error.code.clone()),
            (
                "last-auth-error-message",
                error.message.replace(['\r', '\n'], " "),
            ),
            (
                "last-auth-error-relogin-required",
                error.relogin_required.to_string(),
            ),
            ("last-auth-error-at", error.at.clone()),
        ]);
    }
    fields
}

fn from_fields(fields: &ini::Fields) -> AuthState {
    let get = |key: &str| ini::get(fields, key).unwrap_or_default().to_string();
    let last_auth_error = Some(get("last-auth-error-code"))
        .filter(|code| !code.is_empty())
        .map(|code| AuthErrorRecord {
            code,
            message: get("last-auth-error-message"),
            relogin_required: get("last-auth-error-relogin-required") == "true",
            at: get("last-auth-error-at"),
        });
    AuthState {
        tokens: TokenBlock {
            access_token: get("access-token"),
            refresh_token: get("refresh-token"),
            id_token: get("id-token"),
        },
        account_id: get("account-id"),
        email: get("email"),
        plan: get("plan"),
        last_refresh: get("last-refresh"),
        last_auth_error,
    }
}

pub struct Store<'a> {
    settings: &'a Settings,
}

impl<'a> Store<'a> {
    pub fn new(settings: &'a Settings) -> Self {
        Store { settings }
    }

    fn text(&self) -> String {
        std::fs::read_to_string(self.settings.config_path()).unwrap_or_default()
    }

    /// The stored state WITHOUT taking the lock (the caller holds it).
    pub fn read_unlocked(&self) -> Option<AuthState> {
        ini::section(&ini::parse(&self.text()), SECTION).map(from_fields)
    }

    pub fn write_unlocked(&self, state: &AuthState) -> Result<()> {
        self.write_section_unlocked(SECTION, Some(&to_fields(state)))
    }

    /// Replaces one section (None removes it); the caller holds the lock.
    pub fn write_section_unlocked(
        &self,
        name: &str,
        fields: Option<&[(&str, String)]>,
    ) -> Result<()> {
        let text = ini::replace_section(&self.text(), name, fields);
        let path = self.settings.config_path();
        if text.trim().is_empty() {
            return match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(Error::general(format!(
                    "Could not remove {}: {e}",
                    path.display()
                ))),
                _ => Ok(()),
            };
        }
        fsutil::atomic_write(&path, text.as_bytes())
    }

    pub fn section(&self, name: &str) -> Option<ini::Fields> {
        ini::section(&ini::parse(&self.text()), name).cloned()
    }

    pub fn lock(&self) -> Result<fsutil::FileLock> {
        fsutil::file_lock(&self.settings.lock_path())
    }

    pub fn load(&self) -> Result<Option<AuthState>> {
        let _lock = self.lock()?;
        Ok(self.read_unlocked())
    }

    pub fn save(&self, state: &AuthState) -> Result<()> {
        let _lock = self.lock()?;
        self.write_unlocked(state)
    }

    /// Removes the sign-in (logout); true when there was one.
    pub fn clear(&self) -> Result<bool> {
        let _lock = self.lock()?;
        if self.read_unlocked().is_none() {
            return Ok(false);
        }
        self.write_section_unlocked(SECTION, None)?;
        Ok(true)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::path::PathBuf;

    pub fn settings_in(name: &str) -> Settings {
        let home =
            std::env::temp_dir().join(format!("gpt-image-store-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let _ = std::fs::remove_file(home.join("config.ini"));
        crate::config::resolve(
            &Default::default(),
            &|_: &str| None,
            "",
            PathBuf::from(&home),
        )
    }

    pub fn sample() -> AuthState {
        AuthState {
            tokens: TokenBlock {
                access_token: "a1".into(),
                refresh_token: "r1".into(),
                id_token: "i1".into(),
            },
            account_id: "acc-1".into(),
            email: "ada@example.org".into(),
            plan: "plus".into(),
            last_refresh: "2026-12-01T00:00:00Z".into(),
            last_auth_error: Some(AuthErrorRecord {
                code: "grant_invalid".into(),
                message: "dead\ngrant".into(),
                relogin_required: true,
                at: "2026-12-01T00:00:00Z".into(),
            }),
        }
    }

    #[test]
    fn state_round_trips_and_other_sections_survive() {
        let settings = settings_in("roundtrip");
        std::fs::write(settings.config_path(), "[settings]\ntimeout=20\n").unwrap();
        let store = Store::new(&settings);
        let saved = sample();
        store.save(&saved).unwrap();
        let mut expected = saved.clone();
        expected.last_auth_error.as_mut().unwrap().message = "dead grant".into();
        assert_eq!(store.load().unwrap(), Some(expected));
        assert!(store.clear().unwrap());
        assert_eq!(
            std::fs::read_to_string(settings.config_path()).unwrap(),
            "[settings]\ntimeout=20\n"
        );
        assert!(!store.clear().unwrap());
    }
}
