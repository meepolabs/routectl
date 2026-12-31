use async_trait::async_trait;
use routectl_core::{AuthRecovery, Result};

use crate::SecretRef;

/// Why [`SecretStore::probe_credential`] found no usable credential, chosen
/// by the failure's variant. Carries no error text: the store's message can
/// name a credentials-file path or an account id.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialProbeFailure {
    /// No stored login exists for the reference's seat.
    NotLoggedIn,
    /// Any other failure: the source could not be read, parsed or refreshed.
    Unreadable,
}

/// Why the file with the stored logins (`credentials.json`) cannot be read.
/// Never an error text or a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnreadableLogins {
    /// Its content cannot be used, or it cannot be read for a reason no other
    /// variant names.
    Damaged,
    /// Opening it was denied, or it is open to other users.
    NotPermitted,
    /// It has the schema version of another routectl.
    OtherVersion,
}

impl UnreadableLogins {
    /// What the operator does about it, and what removing the file costs.
    #[must_use]
    pub fn advice(self) -> String {
        self.advice_for(cfg!(unix), "")
    }

    /// [`Self::advice`] from a running routectl that has not read the file since
    /// it started. A change of the permissions alone starts no reload.
    #[must_use]
    pub fn advice_since_start(self) -> String {
        let then = match self {
            Self::NotPermitted => ", then restart routectl",
            Self::Damaged | Self::OtherVersion => "",
        };
        self.advice_for(cfg!(unix), then)
    }

    /// [`Self::advice`] for a start that was refused.
    #[must_use]
    pub fn advice_at_start(self) -> String {
        self.advice_for(cfg!(unix), ", then start routectl again")
    }

    /// What makes the file readable again, as the start of a sentence.
    #[must_use]
    pub const fn repair(self) -> &'static str {
        self.repair_for(cfg!(unix))
    }

    const fn repair_for(self, has_modes: bool) -> &'static str {
        match self {
            Self::Damaged => "repair credentials.json",
            Self::NotPermitted if has_modes => {
                "make credentials.json readable for the user routectl runs as and no one else \
                 (mode 0600)"
            }
            Self::NotPermitted => {
                "make credentials.json readable for the user routectl runs as and no one else"
            }
            Self::OtherVersion => "upgrade routectl",
        }
    }

    fn advice_for(self, has_modes: bool, then: &str) -> String {
        let repair = self.repair_for(has_modes);
        let file = match self {
            Self::Damaged | Self::NotPermitted => "it",
            Self::OtherVersion => "credentials.json",
        };
        format!(
            "{repair}{then}; if you remove {file} instead, every stored login is gone and each \
             needs a new `routectl login`"
        )
    }
}

/// What [`SecretStore::stored_login`] finds under a login reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoredLogin {
    /// A record is stored, whatever its expiry.
    Present,
    /// No record is stored for the reference's seat.
    Missing,
    /// The store was opened over a file it could not read.
    Unreadable(UnreadableLogins),
}

/// Resolves [`SecretRef`] values to their current secret and mediates
/// rotation. Implementations back the individual reference schemes.
#[async_trait]
pub trait SecretStore: Send + Sync {
    /// Resolve a reference to its current secret value.
    async fn get(&self, secret_ref: &SecretRef) -> Result<String>;
    /// Store a value for a reference whose backing store is writable.
    async fn set(&self, secret_ref: &SecretRef, value: &str) -> Result<()>;
    /// Remove a stored value for a reference whose backing store is
    /// writable.
    async fn delete(&self, secret_ref: &SecretRef) -> Result<()>;

    /// Whether `secret_ref` resolves to a credential right now, and if not,
    /// why. Default: resolve through [`Self::get`] and report any failure as
    /// [`CredentialProbeFailure::Unreadable`]. A store that can tell a
    /// missing login apart (the OAuth store) overrides this.
    async fn probe_credential(
        &self,
        secret_ref: &SecretRef,
    ) -> std::result::Result<(), CredentialProbeFailure> {
        self.get(secret_ref)
            .await
            .map(|_| ())
            .map_err(|_| CredentialProbeFailure::Unreadable)
    }

    /// Whether a login record is stored for `secret_ref`, read without
    /// refreshing a token or dialing anything: unlike
    /// [`Self::probe_credential`], an expired login is `Present`. Default:
    /// `Present`, since a store that keeps no login records can report none
    /// missing. `Err` when there is no login store to read at all.
    async fn stored_login(&self, _secret_ref: &SecretRef) -> Result<StoredLogin> {
        Ok(StoredLogin::Present)
    }

    /// Hook invoked by the router when an upstream returns 401 against
    /// a credential resolved from this store. Default no-op: env://,
    /// file://, and literal: cannot self-heal -- the operator has to
    /// rotate the underlying secret manually. The OAuth store overrides
    /// this. The router retries the original request on
    /// [`AuthRecovery::Renewed`].
    async fn on_auth_failure(&self, _secret_ref: &SecretRef) -> Result<AuthRecovery> {
        Ok(AuthRecovery::Renewed)
    }

    /// Hook invoked by the router when an upstream names a credential
    /// resolved from this store invalid. Default: [`Self::on_auth_failure`].
    /// The OAuth store overrides this: a login with no refresh token is never
    /// sent to the token endpoint. It is `Renewed` when a record with another
    /// access token has been stored meanwhile, else
    /// [`AuthRecovery::NotRenewable`].
    async fn on_credential_rejected(&self, secret_ref: &SecretRef) -> Result<AuthRecovery> {
        self.on_auth_failure(secret_ref).await
    }

    /// Best-effort read of a stable account identifier associated with
    /// a credential, without exposing the secret itself. Returns
    /// `Ok(None)` by default: env://, file://, and literal: refs carry
    /// no account metadata. The OAuth store overrides this to return
    /// the `chatgpt_account_id` recorded at login (stable across token
    /// rotations), so the openai-responses factory can derive the
    /// account id from a logged-in `oauth://codex` session instead of
    /// requiring the operator to repeat it in TOML. Reading a provider
    /// with no stored record yields `Ok(None)` (treated by the caller
    /// as "not derivable -- run `routectl login`"), not an error.
    async fn account_id(&self, _secret_ref: &SecretRef) -> Result<Option<String>> {
        Ok(None)
    }

    /// Resolve a reference to its current secret together with the login
    /// identity stored with it, as one generation. Default: [`Self::get`]
    /// with no identity: `env://`, `file://` and `literal:` refs keep no
    /// login record. The OAuth store overrides this to return the token,
    /// account id and session id of one stored record, the record a
    /// refresh committed included.
    async fn credential(&self, secret_ref: &SecretRef) -> Result<routectl_core::Credential> {
        Ok(routectl_core::Credential {
            token: self.get(secret_ref).await?,
            identity: None,
        })
    }

    /// Enumerate the concrete seat refs a (possibly pooled) credential
    /// reference resolves to. Default: a single-element vec echoing the
    /// input ref -- `env://`, `file://`, `literal:`, and an already-pinned
    /// or single-seat `oauth://` ref are all one credential, so the
    /// router sees exactly one target. The OAuth store overrides this so
    /// a bare `oauth://<provider>` pool ref expands to one ref per stored
    /// seat (default seat first, then sorted labels), letting the factory
    /// build a multi-seat credential pool from one TOML entry. A ref that
    /// pins a specific seat (`oauth://<provider>#<label>`) returns just
    /// that seat -- the operator already selected it.
    async fn list_seats(&self, secret_ref: &SecretRef) -> Result<Vec<SecretRef>> {
        Ok(vec![secret_ref.clone()])
    }

    /// Best-effort read of the per-credential `session_id` recorded at
    /// login, without exposing the secret itself. Returns `None` by
    /// default: `env://`, `file://`, and `literal:` refs carry no
    /// session metadata. The OAuth store overrides this to return the
    /// `session_id` of the named seat's record, so the anthropic-api
    /// factory can stamp the Claude-Code session-id header from a
    /// logged-in `oauth://anthropic` session. A non-oauth ref or a
    /// missing record yields `None`.
    async fn peek_session_id(&self, _secret_ref: &SecretRef) -> Option<String> {
        None
    }

    /// Best-effort read of the Cloud Code project id persisted for a
    /// credential. Returns `None` by default: `env://`, `file://`, and
    /// `literal:` refs carry no project-id metadata. The OAuth store
    /// overrides this to return the `cloud_project_id` of the named
    /// seat's record, so the Gemini provider can skip the project-id
    /// resolution round trip on warm restarts. A non-oauth ref or a
    /// missing or un-onboarded record yields `None`.
    async fn peek_cloud_project_id(&self, _secret_ref: &SecretRef) -> Option<String> {
        None
    }

    /// Persist a resolved Cloud Code project id for the credential
    /// named by `secret_ref`. Default no-op for `env://`, `file://`,
    /// and `literal:` refs (they have no writable backing store). The
    /// OAuth store overrides this to write back to the credentials file
    /// atomically. Errors propagate (e.g. disk write failures).
    async fn set_cloud_project_id(&self, _secret_ref: &SecretRef, _project_id: &str) -> Result<()> {
        Ok(())
    }

    /// Compare-and-clear a persisted Cloud Code project id for the
    /// credential named by `secret_ref`. Clears only when the stored id
    /// equals `expected`; returns `Ok(true)` when it matched and was
    /// cleared, `Ok(false)` when it did not match (value retained).
    /// Default no-op returning `Ok(false)` for `env://`, `file://`, and
    /// `literal:` refs (they have no writable backing store). The OAuth
    /// store overrides this to clear the field in the credentials file
    /// atomically. The equality guard keeps a late stale-id failure from
    /// wiping a fresh id a concurrent request already re-resolved.
    async fn clear_cloud_project_id_if_matches(
        &self,
        _secret_ref: &SecretRef,
        _expected: &str,
    ) -> Result<bool> {
        Ok(false)
    }
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
