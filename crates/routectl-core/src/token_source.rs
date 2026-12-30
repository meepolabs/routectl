//! Source for an authentication token (bearer string, API key, etc.).
//!
//! Providers that need a credential per request hold an `Arc<dyn
//! TokenSource>` rather than a baked-in `String`. The default impl
//! (`StaticToken`) caches a value resolved once at construction --
//! semantically equivalent to the pre-v0.7 `api_key: String` field.
//! Providers that route through routectl-managed OAuth can be given
//! a different impl (constructed in `routectl-router`'s factory)
//! that re-resolves through `SecretStore::get` per request, so token
//! rotation in the credentials store is picked up live without
//! restart.
//!
//! The trait lives in `routectl-core` -- not `routectl-auth` -- so
//! `routectl-providers` can depend on it without inheriting the
//! `SecretRef`/`SecretStore` surface (which is auth-policy, not
//! provider concern). The bedrock module already maintains this
//! separation; OAuth follows the same pattern.

use async_trait::async_trait;

use crate::Result;

/// Provides the current bearer/API-key token for a provider's
/// outbound HTTP requests. Implementations may cache, refresh, or
/// re-read on every call -- the contract is "give me the token to
/// send right now".
#[async_trait]
pub trait TokenSource: Send + Sync + std::fmt::Debug {
    /// Return the current token. Called once per upstream request,
    /// so an OAuth-managed source can re-read from disk + refresh
    /// here without ingress contamination.
    async fn token(&self) -> Result<String>;

    /// Notify the source that a token it minted just got rejected by
    /// the upstream (typically a 401). Refreshable sources should
    /// rotate; static sources should no-op (they have no rotation
    /// path -- the operator must intervene). The router calls this
    /// before it retries the same provider. On an error it does not retry,
    /// and the variant says what follows. [`crate::Error::StoredLogin`] is a
    /// failure that may pass: the login stays in service and the next target
    /// of the chain is tried. [`crate::Error::Credential`] with
    /// [`crate::UpstreamReason::CredentialInvalid`] means the refresh token
    /// itself was refused: the login is set aside, unless it was replaced
    /// meanwhile, and the next target is tried. Every other error ends the
    /// request. The router waits no longer than an attempt may take, so
    /// dropping the call must not lose a renewal under way.
    /// [`AuthRecovery::Renewed`] allows the retry with whatever the source
    /// resolves then, which for a static source is the same value;
    /// [`AuthRecovery::NotRenewable`] asks for none. The default does nothing
    /// and allows it, so non-refreshable sources don't have to implement this.
    async fn on_auth_failure(&self) -> Result<AuthRecovery> {
        Ok(AuthRecovery::Renewed)
    }

    /// Notify the source that the upstream named its credential invalid, and
    /// learn whether a retry can carry another one. A source whose stored
    /// login may hold no refresh token overrides this to answer
    /// [`AuthRecovery::NotRenewable`] instead of attempting a refresh that
    /// cannot succeed. Default: [`Self::on_auth_failure`].
    async fn on_credential_rejected(&self) -> Result<AuthRecovery> {
        self.on_auth_failure().await
    }

    /// The current token together with the login identity stored with it,
    /// read as one generation. Default: [`Self::token`] with no identity,
    /// for a source that has no stored login behind it. A managed-login
    /// source overrides this so a caller never pairs a new token with
    /// identity read from an earlier login.
    async fn credential(&self) -> Result<Credential> {
        Ok(Credential {
            token: self.token().await?,
            identity: None,
        })
    }
}

/// What a credential source did about a credential the upstream rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthRecovery {
    /// The next request may carry another credential, so one retry is worth
    /// making.
    Renewed,
    /// The stored login is still the rejected one, and it is not renewed: it
    /// holds nothing to renew it with, or its token was itself obtained
    /// because of a rejection and has served nothing since. No refresh was
    /// attempted; the rejection stands.
    NotRenewable,
}

/// One credential generation: the token to send and, for a managed login,
/// the identity recorded in the same stored record.
#[derive(Clone)]
pub struct Credential {
    /// The bearer or API key to send.
    pub token: String,
    /// The stored login's identity, or `None` when the source keeps no
    /// login record (a static key).
    pub identity: Option<CredentialIdentity>,
}

/// The identity fields of one stored login, read with its token.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct CredentialIdentity {
    /// The account id the login recorded, if any.
    pub account_id: Option<String>,
    /// The per-login session id, if any.
    pub session_id: Option<String>,
}

impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credential")
            .field("token", &"[REDACTED]")
            .field("identity", &self.identity)
            .finish()
    }
}

impl std::fmt::Debug for CredentialIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CredentialIdentity")
            .field("account_id", &self.account_id.is_some())
            .field("session_id", &self.session_id.is_some())
            .finish()
    }
}

/// Cached-string token. Used for `env://`, `file://`, and `literal:`
/// secret refs (resolved once at provider construction time, never
/// re-read). Cheap to clone; cheap to hold under `Arc`.
pub struct StaticToken {
    value: String,
}

impl StaticToken {
    /// Wrap an already-resolved token string.
    pub fn new(value: impl Into<String>) -> Self {
        Self {
            value: value.into(),
        }
    }
}

impl std::fmt::Debug for StaticToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never expose the token in Debug output. The provider's
        // own redaction is the second line of defense, but a
        // well-behaved TokenSource never lets the value escape.
        f.debug_struct("StaticToken")
            .field("value", &"[REDACTED]")
            .finish()
    }
}

#[async_trait]
impl TokenSource for StaticToken {
    async fn token(&self) -> Result<String> {
        Ok(self.value.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[tokio::test]
    async fn static_token_returns_value() {
        let s: Arc<dyn TokenSource> = Arc::new(StaticToken::new("sk-foo"));
        assert_eq!(s.token().await.unwrap(), "sk-foo");
    }

    #[test]
    fn static_token_debug_redacts() {
        let s = StaticToken::new("sk-secret-123");
        let dbg = format!("{s:?}");
        assert!(!dbg.contains("sk-secret-123"));
        assert!(dbg.contains("REDACTED"));
    }

    #[tokio::test]
    async fn a_static_token_credential_carries_the_token_and_no_identity() {
        let s: Arc<dyn TokenSource> = Arc::new(StaticToken::new("sk-foo"));
        let credential = s.credential().await.unwrap();
        assert_eq!(credential.token, "sk-foo");
        assert!(credential.identity.is_none());
    }

    #[test]
    fn credential_debug_shows_no_value() {
        let credential = Credential {
            token: "sk-secret-123".into(),
            identity: Some(CredentialIdentity {
                account_id: Some("acct-secret-456".into()),
                session_id: Some("sess-secret-789".into()),
            }),
        };
        let dbg = format!("{credential:?}");
        for value in ["sk-secret-123", "acct-secret-456", "sess-secret-789"] {
            assert!(!dbg.contains(value), "Debug renders a credential value");
        }
    }

    #[tokio::test]
    async fn static_token_can_be_cloned_through_arc() {
        let s: Arc<dyn TokenSource> = Arc::new(StaticToken::new("k"));
        let s2 = s.clone();
        assert_eq!(s.token().await.unwrap(), s2.token().await.unwrap());
    }
}
