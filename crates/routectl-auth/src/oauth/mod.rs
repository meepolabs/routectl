//! OAuth-managed credentials for routectl.
//!
//! This module implements the routectl-side of an OAuth 2.0 PKCE flow
//! (RFC 7636) for upstream LLM providers that gate API access behind a
//! subscription-OAuth surface (Anthropic claude.ai; OpenAI Codex
//! (chatgpt.com)).
//!
//! Operators run `routectl login <provider>` once; routectl spawns a
//! local callback server, drives the browser flow, exchanges the
//! authorization code for tokens, and stores them in
//! `~/.config/routectl/credentials.json`. routectl reads tokens via
//! `OAuthStore`, refreshes near expiry, and retries on 401.
//!
//! Module layout:
//! - `types.rs`: `TokenRecord`, `CredentialsFile`, `AccountInfo`,
//!   `SecretToken`, `SCHEMA_VERSION`, `unix_now`.
//! - `file_io.rs`: atomic load/save of credentials.json (tempfile +
//!   rename), `chmod 0600` enforcement on Unix.
//! - `pkce.rs`: code verifier, code challenge (SHA-256, base64url-no-pad),
//!   CSRF state token. `SysRng`-sourced; never logged.
//! - `store.rs`: `OAuthStore` -- the `SecretStore` impl that owns the
//!   in-memory cache and the refresh single-flight gate.
//! - `login.rs`: callback `axum` sub-app + `webbrowser` launch + flow
//!   driver.
//! - `providers/`: per-upstream `OAuthFlow` impls (claude.ai and
//!   chatgpt.com).

pub(crate) mod file_io;
pub(crate) mod login;
#[cfg(any(test, feature = "test-utils"))]
mod network_fence;
pub(crate) mod pkce;
pub(crate) mod project_cache;
pub(crate) mod providers;
pub(crate) mod rate_limit;
pub(crate) mod store;
pub mod token_scope;
pub mod types;

pub use login::{LoginOptions, run as run_login};
pub use project_cache::OAuthStoreProjectCache;
pub use providers::{is_known_provider, known_provider_ids};
pub use store::{
    ChangedLogins, DefinitiveCause, ForcedRefreshError, LocalProbe, OAuthStore, OpenOutcome,
    PeekedAccessToken, PeekedCredential, RefreshOutcome, RenewalFailure, RenewalFailureReason,
};

/// Where the credentials store lives by default
/// (`$XDG_CONFIG_HOME/routectl/credentials.json`, falling back to
/// `$HOME/.config`). Exposed so a caller that opens the store at an
/// explicit path -- and so stays hermetic in tests -- can still resolve
/// the production path, instead of reaching for `open_default` and losing
/// that seam.
///
/// # Errors
///
/// Fails when neither `XDG_CONFIG_HOME` nor `HOME` is an absolute path.
pub fn credentials_default_path() -> OAuthResult<std::path::PathBuf> {
    file_io::default_path()
}
pub use types::{
    AccountInfo, CredentialsFile, SCHEMA_VERSION, SecretToken, TokenRecord, seat_key, unix_now,
};

/// Test-only entry points into the OAuth provider surface. Not part of
/// the supported public API -- the symbols here exist solely so the
/// integration tests under `tests/` can drive private trace-emission
/// helpers without spawning a full callback server, and (with the
/// `test-utils` feature) so a dependent crate's tests can script token
/// refresh results. Hidden from rustdoc
/// to keep this out of the published surface contract.
#[doc(hidden)]
pub mod testing {
    #[cfg(any(test, feature = "test-utils"))]
    pub use super::file_io::held_lock;
    #[cfg(any(test, feature = "test-utils"))]
    pub use super::network_fence::{fence, refused_hosts};
    pub use super::providers::testing::*;
    #[cfg(any(test, feature = "test-utils"))]
    pub use super::store::scripted::{ScriptedRefresh, ScriptedRefreshFlow, TokenEndpoint};
}

use crate::UnreadableLogins;
use thiserror::Error;

/// Errors specific to the OAuth subsystem. Bubbles up through
/// `routectl_core::Error::StoredLogin` at API boundaries, but exposed here
/// for callers that need to dispatch on cause (e.g. login command
/// distinguishing "browser failed to open" from "user closed tab").
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum OAuthError {
    /// The named provider is not in the registry.
    #[error("unknown oauth provider `{0}` (known: {known})", known = crate::oauth::known_provider_ids().join(", "))]
    UnknownProvider(String),

    /// No stored credentials exist for the seat key. Names no rerun: only
    /// the caller knows the command that logs that seat in.
    #[error("no credentials for {}", crate::oauth::types::seat_description(.0))]
    NotLoggedIn(String),

    /// The on-disk credentials store uses a schema version this binary
    /// does not support.
    #[error(
        "credentials store at {path}: schema is v{found}; this binary expects v{expected}; {}",
        UnreadableLogins::OtherVersion.advice()
    )]
    SchemaMismatch {
        /// Schema version found on disk.
        found: u32,
        /// Schema version this binary expects.
        expected: u32,
        /// Path to the credentials file.
        path: String,
    },

    /// The credentials file could not be parsed.
    #[error(
        "oauth credentials file at {path} is corrupted: {detail}; {}",
        UnreadableLogins::Damaged.advice()
    )]
    CorruptedFile {
        /// Path to the credentials file.
        path: String,
        /// Sanitized cause of the parse failure.
        detail: String,
    },

    /// A `serve`-owned store opened over a credentials file that failed to
    /// load is kept PRESENT but degraded: every request and every write
    /// surfaces this pre-sanitized cause (path-free, value-free, built at
    /// open time by `store::LoadError`) instead of resolving or
    /// overwriting the unreadable file. `Display` is the cause verbatim so
    /// the operator sees the true failure class plus the
    /// reloads-without-restart hint. Cleared when the file is fixed and
    /// `reload_from_disk` succeeds. Start-and-degrade is a deliberate
    /// runtime contract -- see `oauth::store`.
    #[error("{0}")]
    Degraded(String),

    /// The OAuth flow did not complete before its deadline. Names no
    /// rerun: only the caller knows the flags the flow was started with.
    #[error("oauth flow for `{0}` timed out")]
    LoginTimeout(String),

    /// The callback CSRF state token did not match. Names no rerun, for
    /// the same reason as [`Self::LoginTimeout`].
    #[error("oauth state mismatch for `{0}` (CSRF token did not match)")]
    StateMismatch(String),

    /// The token endpoint returned an error response.
    #[error("token endpoint returned an error: {0}")]
    TokenEndpoint(String),

    /// The refresh token is expired or revoked; re-login is required.
    /// Holds the provider id where a token endpoint raises it and the seat
    /// key once the store reports it. Names no rerun: only the caller knows
    /// the command that logs that seat in again.
    #[error(
        "refresh token for {} expired or revoked",
        crate::oauth::types::seat_description(.0)
    )]
    RefreshExpired(String),

    /// Another process kept the credentials file locked for as long as an
    /// update waits. Nothing was written.
    #[error("the credentials file is locked by another routectl process")]
    Locked,

    /// A finished sign-in could not be stored, so its tokens are gone.
    #[error("the login was not saved: {0}")]
    LoginNotSaved(#[source] Box<Self>),

    /// The login was renewed in a process that does not go on, and the renewed
    /// login could not be saved. The one in the file may not work any more.
    #[error("the renewed login could not be saved")]
    RenewalNotSaved,

    /// The Cloud Code project id stored with a login could not be set or
    /// cleared.
    #[error("the stored Cloud Code project id could not be updated")]
    ProjectIdNotUpdated,

    /// A network error occurred during the flow.
    #[error("network error during oauth flow: {0}")]
    Network(String),

    /// Opening the credentials file was denied, or other users can read it.
    #[error("io error: {0}; {advice}", advice = UnreadableLogins::NotPermitted.advice())]
    NotPermitted(String),

    /// An I/O error occurred.
    #[error("io error: {0}")]
    Io(String),

    /// An unexpected internal error occurred.
    #[error("internal: {0}")]
    Internal(String),
}

impl OAuthError {
    /// Why the credentials file cannot be read, for a store that failed to
    /// open with this error.
    #[must_use]
    pub const fn unreadable_logins(&self) -> UnreadableLogins {
        match self {
            Self::NotPermitted(_) => UnreadableLogins::NotPermitted,
            Self::SchemaMismatch { .. } => UnreadableLogins::OtherVersion,
            _ => UnreadableLogins::Damaged,
        }
    }

    /// This error for a request: `instead` in place of a failure of the
    /// credentials file, any other error as it is.
    pub(crate) fn for_request(self, instead: Self) -> Self {
        match self {
            Self::Io(_)
            | Self::NotPermitted(_)
            | Self::CorruptedFile { .. }
            | Self::SchemaMismatch { .. } => instead,
            err => err,
        }
    }

    /// The class of the failure of a store that failed to open with this
    /// error, with no path and no value. The error's own text names the file's
    /// location or its permission bits, so every variant with no words here
    /// gets those of the last arm.
    #[must_use]
    pub fn store_open_class(&self) -> String {
        match self {
            Self::SchemaMismatch {
                found, expected, ..
            } => format!("credentials store schema is v{found}; this binary expects v{expected}"),
            Self::CorruptedFile { .. } => {
                "oauth credentials file (credentials.json) is corrupted".to_string()
            }
            Self::Io(_) | Self::NotPermitted(_) => {
                "oauth credentials file (credentials.json) could not be read".to_string()
            }
            _ => "oauth credentials store (credentials.json) could not be opened".to_string(),
        }
    }
}

impl From<OAuthError> for routectl_core::Error {
    fn from(e: OAuthError) -> Self {
        Self::StoredLogin(e.to_string())
    }
}

impl From<std::io::Error> for OAuthError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

impl From<serde_json::Error> for OAuthError {
    fn from(e: serde_json::Error) -> Self {
        Self::CorruptedFile {
            path: "<unknown>".into(),
            detail: serde_error_summary(&e),
        }
    }
}

/// Value-free description of a JSON parse failure: the error class plus
/// its line and column. serde's own `Display` quotes the offending value,
/// which in credential and token JSON can be a secret, so no
/// operator-visible error may carry it.
pub(crate) fn serde_error_summary(e: &serde_json::Error) -> String {
    let kind = match e.classify() {
        serde_json::error::Category::Io => "io",
        serde_json::error::Category::Syntax => "syntax",
        serde_json::error::Category::Data => "data",
        serde_json::error::Category::Eof => "eof",
    };
    format!("{kind} error at line {} column {}", e.line(), e.column())
}

/// `OAuthError`-flavored Result alias for use within this module.
pub type OAuthResult<T> = std::result::Result<T, OAuthError>;

#[cfg(test)]
pub(crate) mod parse_error_fixture {
    //! A credentials file whose `schema_version` holds a string marker
    //! where a number belongs, so serde's raw message quotes the marker.

    use std::path::Path;

    pub fn sentinel() -> String {
        ["SENTINEL", "7f3a"].join("-")
    }

    pub fn credentials_bytes() -> Vec<u8> {
        format!(r#"{{"schema_version":"{}","providers":{{}}}}"#, sentinel()).into_bytes()
    }

    /// Writes the fixture owner-only so the loader reaches the parse step.
    pub fn write_credentials(path: &Path) {
        std::fs::write(path, credentials_bytes()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    /// The raw serde message for the fixture carries the marker; without
    /// this the value-free assertions below would hold vacuously.
    pub fn assert_raw_serde_quotes_sentinel() {
        let raw =
            serde_json::from_slice::<crate::oauth::types::CredentialsFile>(&credentials_bytes())
                .unwrap_err()
                .to_string();
        assert!(raw.contains(&sentinel()), "fixture control: {raw}");
    }

    pub fn assert_value_free_with_position(msg: &str) {
        assert!(!msg.contains(&sentinel()), "value leaked: {msg}");
        assert!(msg.contains("line 1"), "position missing: {msg}");
    }
}

#[cfg(test)]
mod tests {
    use super::parse_error_fixture::{
        assert_raw_serde_quotes_sentinel, assert_value_free_with_position, credentials_bytes,
    };
    use super::{OAuthError, known_provider_ids};

    #[test]
    fn from_serde_error_reports_class_and_position_without_the_value() {
        assert_raw_serde_quotes_sentinel();
        let e = serde_json::from_slice::<super::types::CredentialsFile>(&credentials_bytes())
            .unwrap_err();

        let err = OAuthError::from(e);

        assert!(matches!(err, OAuthError::CorruptedFile { .. }), "{err:?}");
        let msg = err.to_string();
        assert_value_free_with_position(&msg);
        assert!(msg.contains("data error at line 1 column"), "{msg}");
    }

    /// The errors that end in a fresh login name the seat and the cause,
    /// never a command: only the caller knows the flags that would log the
    /// same seat in again.
    #[test]
    fn a_must_relogin_error_names_its_seat_and_no_command() {
        let rows = [
            (
                "refresh expired",
                OAuthError::RefreshExpired("anthropic#work".into()),
                "refresh token for `anthropic#work` expired or revoked",
            ),
            (
                "refresh expired, unprintable label",
                OAuthError::RefreshExpired("anthropic#\u{1b}[2Jwork".into()),
                "refresh token for the seat for `anthropic` whose label holds characters \
                 that cannot be printed expired or revoked",
            ),
            (
                "not logged in, default seat",
                OAuthError::NotLoggedIn("anthropic".into()),
                "no credentials for `anthropic`",
            ),
            (
                "not logged in, labeled seat",
                OAuthError::NotLoggedIn("anthropic#work".into()),
                "no credentials for `anthropic#work`",
            ),
            (
                "not logged in, unprintable label",
                OAuthError::NotLoggedIn("anthropic#\u{1b}[2Jwork".into()),
                "no credentials for the seat for `anthropic` whose label holds characters \
                 that cannot be printed",
            ),
            (
                "login timeout",
                OAuthError::LoginTimeout("anthropic".into()),
                "oauth flow for `anthropic` timed out",
            ),
        ];
        for (row, err, expected) in rows {
            assert_eq!(err.to_string(), expected, "row `{row}`");
        }
    }

    /// The `UnknownProvider` operator message must enumerate the live
    /// registry, not a stale hardcoded literal. Pins that the newly
    /// registered `antigravity` provider appears in the "known: ..." list
    /// so an operator correcting a typo sees every valid choice.
    #[test]
    fn unknown_provider_message_lists_all_known_ids() {
        let msg = OAuthError::UnknownProvider("made-up".into()).to_string();
        assert!(msg.contains("made-up"), "must echo the offending id: {msg}");
        assert!(
            msg.contains("antigravity"),
            "known list must include antigravity: {msg}"
        );
        for id in known_provider_ids() {
            assert!(msg.contains(id), "known list must include {id}: {msg}");
        }
    }
}
