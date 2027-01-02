//! `CompositeStore`: dispatch `SecretRef` schemes between routectl's
//! two `SecretStore` impls.
//!
//! `oauth://<provider>` -> `routectl_auth::OAuthStore` (reads the
//! routectl-managed credentials.json, refreshes per token lifecycle).
//! `env://`, `file://`, `literal:` -> `MemoryStore` (the default
//! resolver: process env, on-disk secret files, inline literals).
//!
//! All `SecretStore` impls in this crate go through `CompositeStore`
//! when the binary's `oauth` feature is on. The trait dispatch is
//! `match` on the `SecretRef` variant -- not a fallback chain --
//! so each scheme has exactly one resolver responsible for it.

use std::sync::Arc;

use async_trait::async_trait;
use routectl_auth::{
    CredentialProbeFailure, MemoryStore, OAuthStore, OpenOutcome, SecretRef, SecretStore,
    StoredLogin,
};
use routectl_core::{AuthRecovery, Result};

/// Composite resolver wired by `routectl serve` / `test` / `config`.
/// Cheap to clone (both inner stores are Arc-shared internally).
///
/// `oauth` is optional so that operators running configs that only use
/// `env://` / `file://` / `literal:` refs can still bring up routectl
/// in an environment where neither `HOME` nor `XDG_CONFIG_HOME` is set
/// (e.g. minimal CI containers, sandboxed test runners). When `oauth`
/// is `None`, attempts to resolve an `oauth://` ref return a clear
/// `Error::Auth` instead of the binary failing to start.
#[derive(Clone)]
pub struct CompositeStore {
    oauth: Option<OAuthStore>,
    fallback: MemoryStore,
}

impl CompositeStore {
    /// Build a CompositeStore at the default credentials path
    /// (`$XDG_CONFIG_HOME/routectl/credentials.json`). Start-and-degrade:
    /// a corrupt / wrong-schema / wrong-perms `credentials.json` does NOT
    /// fail startup and does NOT drop the OAuth arm -- the arm stays
    /// present but degraded (`OAuthStore::open_or_degraded`), so
    /// `oauth://` refs surface the true sanitized cause at request time
    /// and recover the moment the operator fixes the file (the file-watch
    /// reload clears the degrade marker; no restart). ONLY the genuine
    /// no-config-dir case (neither `XDG_CONFIG_HOME` nor the home folder,
    /// `HOME` or `USERPROFILE` on Windows, is an absolute path) drops the
    /// arm (`OpenOutcome::NoConfigDir`), with a `tracing::warn!`:
    /// configs that don't use `oauth://` refs continue to work; configs
    /// that do surface a clear `Error::Auth` at request time.
    pub async fn open_default() -> Result<Self> {
        match OAuthStore::open_default_degradable().await {
            Ok(OpenOutcome::Present(oauth)) => Ok(Self::with_oauth(MemoryStore::new(), oauth)),
            Ok(OpenOutcome::NoConfigDir) => {
                tracing::warn!(
                    "OAuth credentials store unavailable (no HOME/XDG); \
                     oauth:// refs will fail to resolve"
                );
                Ok(Self::without_oauth(MemoryStore::new()))
            }
            // `open_default_degradable` folds load failures into a degraded
            // Present store, so an Err here is an unexpected construction
            // failure (e.g. the HTTP client could not be built). Keep the
            // no-oauth fallback so serve still starts.
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "OAuth credentials store could not be constructed; \
                     oauth:// refs will fail to resolve"
                );
                Ok(Self::without_oauth(MemoryStore::new()))
            }
        }
    }

    /// Build a CompositeStore at an explicit path. Used by tests and
    /// by future "alternate credential profile" flags.
    pub async fn open_at(path: impl Into<std::path::PathBuf>) -> Result<Self> {
        let oauth = OAuthStore::open(path)
            .await
            .map_err(|e| routectl_core::Error::Auth(e.to_string()))?;
        Ok(Self::with_oauth(MemoryStore::new(), oauth))
    }

    /// Build a CompositeStore from an already-constructed memory store
    /// + OAuth store. The common construction path.
    pub(crate) const fn with_oauth(fallback: MemoryStore, oauth: OAuthStore) -> Self {
        Self {
            oauth: Some(oauth),
            fallback,
        }
    }

    /// Build a CompositeStore with only the MemoryStore arm. Used when
    /// the OAuth store cannot be opened (no HOME/XDG) but the operator's
    /// config might not need it.
    const fn without_oauth(fallback: MemoryStore) -> Self {
        Self {
            oauth: None,
            fallback,
        }
    }

    /// Direct access to the inner OAuth store. Used by `routectl
    /// login` / `whoami` / `logout` subcommands to read+write the
    /// credentials file without going through the trait surface.
    /// Returns `None` when the OAuth arm was dropped at construction
    /// because neither `HOME` nor `XDG_CONFIG_HOME` was set.
    pub const fn oauth(&self) -> Option<&OAuthStore> {
        self.oauth.as_ref()
    }

    /// [`OAuthStore::finish_renewals`] for a command that may have renewed a
    /// login.
    pub async fn finish_renewals(&self) -> Result<()> {
        match &self.oauth {
            Some(oauth) => oauth.finish_renewals().await.map_err(Into::into),
            None => Ok(()),
        }
    }

    /// Owned `Arc<OAuthStore>` handle for the inner OAuth store, if
    /// any. Used by the file-watch / SIGHUP coordinator so a reload
    /// task can call `OAuthStore::reload_from_disk()` without holding
    /// a borrow into the (possibly cloned) CompositeStore. Returns
    /// `None` when the OAuth arm was dropped at construction. The
    /// returned Arc shares the same `Inner` (and therefore the same
    /// in-memory cache + per-provider single-flight mutexes) as every
    /// other handle to this store -- a reload here is observable to
    /// all in-flight `get()` callers.
    pub fn oauth_store(&self) -> Option<Arc<OAuthStore>> {
        self.oauth.as_ref().map(|s| Arc::new(s.clone()))
    }
}

/// Build the `Error::StoredLogin` returned when an `oauth://` ref is resolved
/// against a CompositeStore whose OAuth arm was dropped at construction
/// (neither XDG_CONFIG_HOME nor the home folder is an absolute path).
/// Centralized so the error message stays consistent across `get` / `set` /
/// `delete` / `on_auth_failure`.
fn oauth_unavailable_err() -> routectl_core::Error {
    routectl_core::Error::StoredLogin(
        "OAuth store unavailable: neither XDG_CONFIG_HOME nor the home folder (HOME, or \
         USERPROFILE on Windows) is an absolute path, so routectl cannot locate \
         `credentials.json`. Use env:// / file:// / literal: refs, or set \
         XDG_CONFIG_HOME to an absolute path and re-run."
            .into(),
    )
}

#[async_trait]
impl SecretStore for CompositeStore {
    async fn get(&self, secret_ref: &SecretRef) -> Result<String> {
        match secret_ref {
            SecretRef::OAuth { .. } => match &self.oauth {
                Some(oauth) => oauth.get(secret_ref).await,
                None => Err(oauth_unavailable_err()),
            },
            _ => self.fallback.get(secret_ref).await,
        }
    }

    async fn set(&self, secret_ref: &SecretRef, value: &str) -> Result<()> {
        match secret_ref {
            SecretRef::OAuth { .. } => match &self.oauth {
                Some(oauth) => oauth.set(secret_ref, value).await,
                None => Err(oauth_unavailable_err()),
            },
            _ => self.fallback.set(secret_ref, value).await,
        }
    }

    async fn delete(&self, secret_ref: &SecretRef) -> Result<()> {
        match secret_ref {
            SecretRef::OAuth { .. } => match &self.oauth {
                Some(oauth) => oauth.delete(secret_ref).await,
                None => Err(oauth_unavailable_err()),
            },
            _ => self.fallback.delete(secret_ref).await,
        }
    }

    async fn on_auth_failure(&self, secret_ref: &SecretRef) -> Result<AuthRecovery> {
        match secret_ref {
            SecretRef::OAuth { .. } => match &self.oauth {
                Some(oauth) => oauth.on_auth_failure(secret_ref).await,
                None => Err(oauth_unavailable_err()),
            },
            // `MemoryStore::on_auth_failure` defaults to no-op via the
            // trait's provided method; explicit dispatch here keeps the
            // shape symmetric and audit-readable.
            _ => self.fallback.on_auth_failure(secret_ref).await,
        }
    }

    async fn on_credential_rejected(&self, secret_ref: &SecretRef) -> Result<AuthRecovery> {
        match secret_ref {
            SecretRef::OAuth { .. } => match &self.oauth {
                Some(oauth) => oauth.on_credential_rejected(secret_ref).await,
                None => Err(oauth_unavailable_err()),
            },
            _ => self.fallback.on_credential_rejected(secret_ref).await,
        }
    }

    async fn probe_credential(
        &self,
        secret_ref: &SecretRef,
    ) -> std::result::Result<(), CredentialProbeFailure> {
        match secret_ref {
            SecretRef::OAuth { .. } => match &self.oauth {
                Some(oauth) => oauth.probe_credential(secret_ref).await,
                None => Err(CredentialProbeFailure::Unreadable),
            },
            _ => self.fallback.probe_credential(secret_ref).await,
        }
    }

    async fn stored_login(&self, secret_ref: &SecretRef) -> Result<StoredLogin> {
        match secret_ref {
            SecretRef::OAuth { .. } => match &self.oauth {
                Some(oauth) => oauth.stored_login(secret_ref).await,
                None => Err(oauth_unavailable_err()),
            },
            _ => self.fallback.stored_login(secret_ref).await,
        }
    }

    async fn account_id(&self, secret_ref: &SecretRef) -> Result<Option<String>> {
        match secret_ref {
            // Route oauth:// account-id reads to the OAuth arm so the
            // openai-responses factory can derive the chatgpt account id
            // from a logged-in session. When the OAuth arm is absent
            // (no HOME/XDG) there is no record to read; return Ok(None)
            // so the factory falls through to its actionable
            // "run `routectl login`" guidance rather than failing here.
            SecretRef::OAuth { .. } => match &self.oauth {
                Some(oauth) => oauth.account_id(secret_ref).await,
                None => Ok(None),
            },
            // env:// / file:// / literal: carry no account metadata;
            // the MemoryStore default returns Ok(None).
            _ => self.fallback.account_id(secret_ref).await,
        }
    }

    async fn credential(&self, secret_ref: &SecretRef) -> Result<routectl_core::Credential> {
        match secret_ref {
            SecretRef::OAuth { .. } => match &self.oauth {
                Some(oauth) => oauth.credential(secret_ref).await,
                None => Err(oauth_unavailable_err()),
            },
            _ => self.fallback.credential(secret_ref).await,
        }
    }

    async fn list_seats(&self, secret_ref: &SecretRef) -> Result<Vec<SecretRef>> {
        match secret_ref {
            // Route oauth:// seat enumeration to the OAuth arm so the
            // factory can expand a bare pool ref into one ref per stored
            // seat. When the OAuth arm is absent (no HOME/XDG) there is
            // no credentials file to enumerate; fall back to the
            // single-ref default so the downstream resolve surfaces the
            // clear "OAuth store unavailable" error rather than an empty
            // pool here.
            SecretRef::OAuth { .. } => match &self.oauth {
                Some(oauth) => oauth.list_seats(secret_ref).await,
                None => Ok(vec![secret_ref.clone()]),
            },
            // env:// / file:// / literal: are single-credential refs;
            // the MemoryStore default echoes the input ref.
            _ => self.fallback.list_seats(secret_ref).await,
        }
    }

    async fn peek_session_id(&self, secret_ref: &SecretRef) -> Option<String> {
        match secret_ref {
            // Route oauth:// session-id reads to the OAuth arm so the
            // anthropic-api factory can stamp the Claude-Code session-id
            // header from a logged-in session. When the OAuth arm is
            // absent (no HOME/XDG) there is no record; return None.
            // Fully-qualified call: OAuthStore also has an inherent
            // `peek_session_id(&str)`, so plain method syntax would bind
            // the inherent method instead of the trait one.
            SecretRef::OAuth { .. } => match &self.oauth {
                Some(oauth) => SecretStore::peek_session_id(oauth, secret_ref).await,
                None => None,
            },
            _ => self.fallback.peek_session_id(secret_ref).await,
        }
    }

    async fn peek_cloud_project_id(&self, secret_ref: &SecretRef) -> Option<String> {
        match secret_ref {
            // Route oauth:// project-id reads to the OAuth arm so the
            // Gemini Cloud Code provider can skip the onboarding round
            // trip on warm restarts. Without this override the read falls
            // through to the trait no-op default and the cache always
            // misses. When the OAuth arm is absent (no HOME/XDG) there is
            // no record; return None. Fully-qualified call: OAuthStore
            // also has an inherent `peek_cloud_project_id(&str)`.
            SecretRef::OAuth { .. } => match &self.oauth {
                Some(oauth) => SecretStore::peek_cloud_project_id(oauth, secret_ref).await,
                None => None,
            },
            _ => self.fallback.peek_cloud_project_id(secret_ref).await,
        }
    }

    async fn set_cloud_project_id(&self, secret_ref: &SecretRef, project_id: &str) -> Result<()> {
        match secret_ref {
            // Route oauth:// project-id writes to the OAuth arm so a
            // resolved Cloud Code project id persists to the credentials
            // file. Mirrors the `set` write path: when the OAuth arm is
            // absent (no HOME/XDG) the write has no backing store and
            // surfaces the same clear "OAuth store unavailable" error.
            // Fully-qualified call: OAuthStore also has an inherent
            // `set_cloud_project_id(&str, &str)`.
            SecretRef::OAuth { .. } => match &self.oauth {
                Some(oauth) => {
                    SecretStore::set_cloud_project_id(oauth, secret_ref, project_id).await
                }
                None => Err(oauth_unavailable_err()),
            },
            _ => {
                self.fallback
                    .set_cloud_project_id(secret_ref, project_id)
                    .await
            }
        }
    }

    async fn clear_cloud_project_id_if_matches(
        &self,
        secret_ref: &SecretRef,
        expected: &str,
    ) -> Result<bool> {
        match secret_ref {
            // Route oauth:// project-id clears to the OAuth arm so a
            // stale/wrong persisted id can self-heal. A clear is
            // best-effort: when the OAuth arm is absent (no HOME/XDG)
            // there is nothing durable to clear, which is Ok(false), NOT
            // an error -- unlike the set path, a missing arm must not
            // abort a self-heal. Fully-qualified call: OAuthStore also
            // has an inherent `clear_cloud_project_id_if_matches(&str,
            // &str)`.
            SecretRef::OAuth { .. } => match &self.oauth {
                Some(oauth) => {
                    SecretStore::clear_cloud_project_id_if_matches(oauth, secret_ref, expected)
                        .await
                }
                None => Ok(false),
            },
            _ => {
                self.fallback
                    .clear_cloud_project_id_if_matches(secret_ref, expected)
                    .await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[serial_test::serial]
    async fn dispatches_env_to_memory_store() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("creds.json");
        let store = CompositeStore::open_at(&path).await.unwrap();

        // TODO: Audit that the environment access only happens in single-threaded code.
        unsafe { std::env::set_var("ROUTECTL_TEST_COMPOSITE_ENV", "value-via-env") };
        let v = store
            .get(&SecretRef::Env("ROUTECTL_TEST_COMPOSITE_ENV".into()))
            .await
            .unwrap();
        assert_eq!(v, "value-via-env");
        // TODO: Audit that the environment access only happens in single-threaded code.
        unsafe { std::env::remove_var("ROUTECTL_TEST_COMPOSITE_ENV") };
    }

    #[tokio::test]
    async fn rejects_literal_via_memory_store() {
        // A `literal:` ref routes to MemoryStore, which now refuses it with
        // the safe-path steer -- and never echoes the inline value.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("creds.json");
        let store = CompositeStore::open_at(&path).await.unwrap();
        let err = store
            .get(&SecretRef::Literal("inline-value".into()))
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            !msg.contains("inline-value"),
            "rejection must not echo the value: {msg}"
        );
        assert!(
            msg.contains("--api-key-stdin") && msg.contains("env://"),
            "rejection must name the safe paths: {msg}"
        );
    }

    #[tokio::test]
    async fn probe_credential_routes_oauth_to_the_oauth_arm() {
        // Arrange: an empty credentials file, so the oauth seat is logged
        // out; an unset env var on the fallback arm.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("creds.json");
        let store = CompositeStore::open_at(&path).await.unwrap();
        let oauth = SecretRef::OAuth {
            provider: "anthropic".into(),
            label: Some("seat-a".into()),
        };
        let env = SecretRef::Env("ROUTECTL_TEST_COMPOSITE_PROBE_UNSET".into());

        // Act / Assert
        assert_eq!(
            store.probe_credential(&oauth).await,
            Err(CredentialProbeFailure::NotLoggedIn)
        );
        assert_eq!(
            store.probe_credential(&env).await,
            Err(CredentialProbeFailure::Unreadable)
        );
    }

    #[tokio::test]
    async fn dispatches_oauth_to_oauth_store() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("creds.json");
        let store = CompositeStore::open_at(&path).await.unwrap();
        // No tokens -> NotLoggedIn from OAuthStore (proves dispatch).
        let err = store
            .get(&SecretRef::OAuth {
                provider: "anthropic".into(),
                label: None,
            })
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("no credentials"),
            "expected OAuthStore NotLoggedIn, got: {err}"
        );
    }

    /// Seed a credentials.json under `path` with one provider record.
    /// Mirrors the v1 `CredentialsFile` schema and applies the 0o600
    /// hygiene `OAuthStore::open` enforces on Unix. `expires_at_unix` is
    /// the caller's responsibility -- a future value avoids triggering a
    /// refresh roundtrip; a past value would force one (and a
    /// network-stub-less test must therefore use a future value).
    fn seed_credentials_file(
        path: &std::path::Path,
        provider: &str,
        access_token: &str,
        expires_at_unix: u64,
    ) {
        use std::time::{SystemTime, UNIX_EPOCH};
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let creds = serde_json::json!({
            "schema_version": 1,
            "providers": {
                provider: {
                    "access_token": access_token,
                    "refresh_token": format!("seeded-refresh-{provider}"),
                    "token_type": "Bearer",
                    "expires_at_unix": expires_at_unix,
                    "scopes": ["openid", "offline_access"],
                    "account": {
                        "email": null,
                        "account_id": format!("acct-{provider}")
                    },
                    "obtained_at_unix": now
                }
            }
        });
        std::fs::create_dir_all(path.parent().unwrap()).expect("mkdir creds parent");
        std::fs::write(
            path,
            serde_json::to_vec_pretty(&creds).expect("serialize creds"),
        )
        .expect("write creds");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                .expect("chmod 0600");
        }
    }

    /// `oauth://codex` resolves end-to-end through CompositeStore: a
    /// TokenRecord seeded on disk is returned through the OAuth arm
    /// without triggering a refresh roundtrip (expiry is 1h in the
    /// future, so it is not due). Pins the codex provider
    /// dispatch path -- a regression that loses the codex registry
    /// entry, drops the OAuth arm, or routes oauth:// to the
    /// MemoryStore would all fail this test.
    ///
    /// Single-flight coverage: the inner OAuthStore enforces a
    /// per-provider single-flight refresh mutex (see
    /// `routectl_auth::oauth::store::tests::concurrent_get_calls_collapse_to_single_refresh`).
    /// CompositeStore is a thin dispatcher with no extra concurrency
    /// state of its own, so concurrent oauth:// reads through the
    /// composite inherit that guarantee from the inner store; a
    /// duplicated single-flight assertion at the composite layer
    /// would only re-test the inner store.
    #[tokio::test]
    async fn dispatches_oauth_codex_resolves_seeded_token_via_composite() {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.json");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        seed_credentials_file(&path, "codex", "codex-seeded-access-token", now + 3600);
        let store = CompositeStore::open_at(&path).await.unwrap();

        // Act
        let token = store
            .get(&SecretRef::OAuth {
                provider: "codex".into(),
                label: None,
            })
            .await
            .expect("oauth://codex should resolve via composite");

        // Assert
        assert_eq!(token, "codex-seeded-access-token");
    }

    /// `file://` references must fall through to the MemoryStore arm,
    /// not the OAuth arm. Pins the dispatch table for the file://
    /// scheme (a regression that routes all non-oauth refs to the
    /// OAuth store would surface as "OAuthStore only handles oauth://
    /// refs" here).
    #[tokio::test]
    async fn dispatches_file_to_memory_store() {
        // Arrange: write a secret file under tempdir + 0o600 perms so
        // the MemoryStore's permission check accepts it on Unix.
        let dir = tempfile::tempdir().unwrap();
        let creds_path = dir.path().join("credentials.json");
        let secret_path = dir.path().join("secret-key");
        std::fs::write(&secret_path, "sk-from-file\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&secret_path, std::fs::Permissions::from_mode(0o600))
                .expect("chmod 0600");
        }
        let store = CompositeStore::open_at(&creds_path).await.unwrap();

        // Act
        let value = store
            .get(&SecretRef::File(secret_path))
            .await
            .expect("file:// should resolve via memory store");

        // Assert: trimmed contents match what MemoryStore would return
        // standalone -- the trailing newline is stripped.
        assert_eq!(value, "sk-from-file");
    }

    /// `oauth://<unknown-provider>` returns a clear, operator-actionable
    /// error -- not a panic, not a stringly-typed default, not a
    /// NotLoggedIn miss. The error must name the unknown provider so
    /// an operator can correlate the misconfigured TOML entry.
    #[tokio::test]
    async fn dispatches_oauth_unknown_provider_returns_clear_error() {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.json");
        let store = CompositeStore::open_at(&path).await.unwrap();

        // Act
        let err = store
            .get(&SecretRef::OAuth {
                provider: "made-up-provider".into(),
                label: None,
            })
            .await
            .expect_err("unknown oauth provider must error, not panic");

        // Assert: the error must mention the unknown-provider category
        // and include the offending name for operator correlation.
        let msg = err.to_string();
        assert!(
            msg.contains("unknown oauth provider"),
            "expected unknown-provider category in error, got: {msg}"
        );
        assert!(
            msg.contains("made-up-provider"),
            "expected provider name in error, got: {msg}"
        );
    }

    #[tokio::test]
    async fn on_auth_failure_no_op_for_non_oauth() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("creds.json");
        let store = CompositeStore::open_at(&path).await.unwrap();
        // env:// has the default no-op on_auth_failure.
        store
            .on_auth_failure(&SecretRef::Env("X".into()))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn composite_dispatches_oauth_on_auth_failure_to_oauth_store() {
        // Composite must route on_auth_failure for oauth:// refs to the
        // OAuthStore arm, not the MemoryStore default no-op. The
        // OAuthStore returns an error when refresh is unavailable; we
        // assert that signal reaches the caller -- proof that the
        // composite did NOT silently absorb it via the no-op fallback.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("creds.json");
        let store = CompositeStore::open_at(&path).await.unwrap();
        let err = store
            .on_auth_failure(&SecretRef::OAuth {
                provider: "anthropic".into(),
                label: None,
            })
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert_eq!(msg, "auth: no credentials for `anthropic`", "{msg}");
    }

    #[tokio::test]
    async fn a_rejected_credential_is_answered_by_the_arm_that_holds_it() {
        // Arrange: a stored login with no refresh token.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("creds.json");
        let doc = serde_json::json!({"schema_version": 1, "providers": {"test-loopback": {
            "access_token": "tok", "refresh_token": "",
            "expires_at_unix": 9_999_999_999_u64, "obtained_at_unix": 0
        }}});
        std::fs::write(&path, doc.to_string()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let store = CompositeStore::open_at(&path).await.unwrap();
        let login = SecretRef::OAuth {
            provider: "test-loopback".into(),
            label: None,
        };

        // Act
        let stored = store.on_credential_rejected(&login).await.unwrap();
        let env = store
            .on_credential_rejected(&SecretRef::Env("X".into()))
            .await
            .unwrap();

        // Assert
        assert_eq!(stored, AuthRecovery::NotRenewable);
        assert_eq!(env, AuthRecovery::Renewed);
    }

    use routectl_testkit::ScopedEnv;

    /// Pin: `routectl config check` and `routectl test` must not require
    /// `HOME` or `XDG_CONFIG_HOME` for configs that use only `env://`,
    /// `file://`, or `literal:` refs. Pre-fix, `OAuthStore::open_default`
    /// errored when neither env var was set, which propagated through
    /// `CompositeStore::open_default` and broke binary startup. After the
    /// fix, the OAuth arm is dropped (with a tracing warn) and resolving
    /// an `oauth://` ref returns a clear `Error::StoredLogin` instead.
    #[tokio::test]
    #[serial_test::serial]
    async fn open_default_succeeds_when_xdg_and_home_unset() {
        let _xdg = ScopedEnv::unset("XDG_CONFIG_HOME");
        let _home = ScopedEnv::unset("HOME");

        let store = CompositeStore::open_default()
            .await
            .expect("CompositeStore::open_default must tolerate missing HOME/XDG");

        // env:// refs still resolve through the MemoryStore arm.
        // TODO: Audit that the environment access only happens in single-threaded code.
        unsafe { std::env::set_var("ROUTECTL_TEST_COMPOSITE_NO_HOME", "value-via-env") };
        let v = store
            .get(&SecretRef::Env("ROUTECTL_TEST_COMPOSITE_NO_HOME".into()))
            .await
            .expect("env:// resolves with no HOME");
        assert_eq!(v, "value-via-env");
        // TODO: Audit that the environment access only happens in single-threaded code.
        unsafe { std::env::remove_var("ROUTECTL_TEST_COMPOSITE_NO_HOME") };

        // oauth:// refs return a clear Error::StoredLogin, not a panic.
        let err = store
            .get(&SecretRef::OAuth {
                provider: "anthropic".into(),
                label: None,
            })
            .await
            .expect_err("oauth:// must error when OAuth arm is unavailable");
        let msg = err.to_string();
        assert!(
            msg.contains("OAuth store unavailable"),
            "expected unavailable-OAuth message, got: {msg}"
        );
        assert!(err.is_stored_login_failure(), "{err:?}");
    }

    /// `list_seats` for an oauth:// ref must route through the OAuth arm
    /// (so a bare pool ref expands to one ref per stored seat), while a
    /// non-oauth ref falls through to the MemoryStore single-ref default.
    #[tokio::test]
    async fn composite_store_forwards_list_seats_to_oauth_arm() {
        // Arrange: seed two seats for one provider on disk.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.json");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let creds = serde_json::json!({
            "schema_version": 1,
            "providers": {
                "anthropic": {
                    "access_token": "tok-default",
                    "refresh_token": "rtok-default",
                    "token_type": "Bearer",
                    "expires_at_unix": now + 3600,
                    "scopes": ["user:inference"],
                    "obtained_at_unix": now
                },
                "anthropic#seat-b": {
                    "access_token": "tok-seat-b",
                    "refresh_token": "rtok-seat-b",
                    "token_type": "Bearer",
                    "expires_at_unix": now + 3600,
                    "scopes": ["user:inference"],
                    "obtained_at_unix": now
                }
            }
        });
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_vec_pretty(&creds).unwrap()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let store = CompositeStore::open_at(&path).await.unwrap();

        // Act: a bare oauth:// pool ref expands through the OAuth arm.
        let seats = store
            .list_seats(&SecretRef::OAuth {
                provider: "anthropic".into(),
                label: None,
            })
            .await
            .unwrap();

        // Assert: default seat first, labeled seat second.
        assert_eq!(
            seats,
            vec![
                SecretRef::OAuth {
                    provider: "anthropic".into(),
                    label: None,
                },
                SecretRef::OAuth {
                    provider: "anthropic".into(),
                    label: Some("seat-b".into()),
                },
            ]
        );

        // A non-oauth ref falls through to the single-ref default.
        let env_ref = SecretRef::Env("FOO".into());
        let env_seats = store.list_seats(&env_ref).await.unwrap();
        assert_eq!(env_seats, vec![env_ref]);
    }

    /// The Cloud Code project-id cache round-trips through the REAL
    /// composite -> OAuth seam: `set_cloud_project_id` then
    /// `peek_cloud_project_id` on the same oauth:// ref returns the stored
    /// value. Pre-fix the composite did not override these methods, so
    /// they fell through to the trait no-op defaults -- the write was
    /// silently dropped and every read missed, forcing the Cloud Code
    /// onboarding round trip to re-run on every request. This test drives
    /// the composite (not a raw OAuthStore) precisely because that seam
    /// was the one that was untested.
    #[tokio::test]
    async fn composite_forwards_cloud_project_id_round_trip_to_oauth_arm() {
        // Arrange: seed a record so the OAuth arm has a writable seat
        // (set_cloud_project_id writes back to an existing record).
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.json");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        seed_credentials_file(&path, "anthropic", "seed-access-token", now + 3600);
        let store = CompositeStore::open_at(&path).await.unwrap();
        let secret_ref = SecretRef::OAuth {
            provider: "anthropic".into(),
            label: None,
        };

        // Act: write then read the project id THROUGH the composite.
        store
            .set_cloud_project_id(&secret_ref, "projects/round-trip")
            .await
            .expect("set_cloud_project_id must persist via the OAuth arm");
        let got = store.peek_cloud_project_id(&secret_ref).await;

        // Assert: the value persisted and reads back via the composite.
        assert_eq!(got.as_deref(), Some("projects/round-trip"));
    }

    /// The compare-and-clear self-heal path must reach the persistent
    /// OAuth arm through the composite, not inherit the trait no-op
    /// default. Drives the composite (not a raw OAuthStore) because that
    /// seam is the one that silently no-ops if the override is missing.
    #[tokio::test]
    async fn composite_clear_if_matches_reaches_oauth_arm() {
        // Arrange: seed a record and cache a project id through the composite.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.json");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        seed_credentials_file(&path, "anthropic", "seed-access-token", now + 3600);
        let store = CompositeStore::open_at(&path).await.unwrap();
        let secret_ref = SecretRef::OAuth {
            provider: "anthropic".into(),
            label: None,
        };
        store
            .set_cloud_project_id(&secret_ref, "projects/heal-me")
            .await
            .expect("set_cloud_project_id must persist via the OAuth arm");

        // Act: compare-and-clear the matching id THROUGH the composite.
        let cleared = store
            .clear_cloud_project_id_if_matches(&secret_ref, "projects/heal-me")
            .await
            .expect("clear must route to the OAuth arm");

        // Assert: cleared, and a subsequent read (routed to the OAuth arm)
        // sees nothing -- proving the clear reached the persistent arm and
        // did not inherit the no-op default.
        assert!(cleared, "clear must report the id was cleared");
        assert!(
            store.peek_cloud_project_id(&secret_ref).await.is_none(),
            "the cleared id must not read back through the composite"
        );
    }

    /// Start-and-degrade at the composite seam: a corrupt `credentials.json`
    /// under `$XDG_CONFIG_HOME` must NOT drop the oauth arm. `open_default`
    /// succeeds with the arm PRESENT-but-degraded, so `file://` refs keep
    /// resolving through the memory arm while `oauth://` refs surface the
    /// TRUE sanitized cause (corrupt), not the no-config-dir HOME/XDG string
    /// and not "OAuth store unavailable". Pins the `OpenOutcome::Present`
    /// mapping and the request-time taxonomy through the real composite.
    #[tokio::test]
    #[serial_test::serial]
    async fn degraded_composite_serves_file_but_oauth_carries_true_cause() {
        // Arrange: XDG points at a temp dir whose credentials.json is
        // corrupt; a file:// secret lives alongside.
        let dir = tempfile::tempdir().unwrap();
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path().as_os_str());
        let creds = dir.path().join("routectl").join("credentials.json");
        std::fs::create_dir_all(creds.parent().unwrap()).unwrap();
        std::fs::write(&creds, b"<<corrupt-json>>").unwrap();
        let secret_path = dir.path().join("secret-key");
        std::fs::write(&secret_path, "sk-from-file\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&creds, std::fs::Permissions::from_mode(0o600)).unwrap();
            std::fs::set_permissions(&secret_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }

        // Act: the serve start-and-degrade path must SUCCEED on a broken
        // credentials file.
        let store = CompositeStore::open_default()
            .await
            .expect("serve must start on a broken credentials file");

        // Assert: file:// still resolves through the memory arm.
        let file_val = store
            .get(&SecretRef::File(secret_path))
            .await
            .expect("file:// must still serve while the oauth arm is degraded");
        assert_eq!(file_val, "sk-from-file");

        // oauth:// carries the TRUE cause -- present-but-degraded, not
        // dropped, not the no-config-dir string.
        let msg = store
            .get(&SecretRef::OAuth {
                provider: "anthropic".into(),
                label: None,
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(
            msg.contains("corrupted"),
            "expected the corrupt class, got: {msg}"
        );
        assert!(
            !msg.contains("HOME") && !msg.contains("XDG"),
            "must not surface the no-config-dir string: {msg}"
        );
        assert!(
            !msg.contains("OAuth store unavailable"),
            "the arm must be present-but-degraded, not dropped: {msg}"
        );
        assert!(
            msg.contains("reloads without restart"),
            "expected the recovery hint, got: {msg}"
        );
    }
}
