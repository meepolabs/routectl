//! Seat bookkeeping + SecretStore adapter.

use async_trait::async_trait;

use routectl_core::{AuthRecovery, Error, Result};

use crate::oauth::token_scope::SeenToken;
use crate::oauth::types::{TokenRecord, seat_key, unix_now};
use crate::oauth::{OAuthError, providers, token_scope};
use crate::{CredentialProbeFailure, SecretRef, SecretStore, StoredLogin, UnreadableLogins};

use super::refresh::RefreshFailure;
use super::renewal_failure::RenewalFailureReason;
use super::{Login, OAuthStore};

impl OAuthStore {
    /// The stored record `secret_ref` names, refreshed first when its access
    /// token is due for renewal, or was rejected and the one that replaces it
    /// waits to be saved. When that fails for a reason that may pass,
    /// the record the seat holds then is used while its token can still be
    /// sent. Token and identity are read from this one record: the cache
    /// read, the refresh's re-read under its seat lock, the record a refresh
    /// commits (or finds superseded) and the one held after a failure each
    /// hand back a whole record, never fields read at different times. The
    /// calling request's record notes which token it was given.
    async fn current_record(&self, secret_ref: &SecretRef) -> Result<TokenRecord> {
        let (provider, label) = login_ref(secret_ref)?;
        // Validate provider is known. The lookup also gives operators
        // the authoritative "unknown oauth provider" message rather
        // than a silent miss. Validation keys on the provider id (the
        // flow registry is per-provider), independent of the seat.
        providers::lookup(provider).map_err(Error::from)?;

        // Resolve the credentials-map record by SEAT KEY: a bare ref
        // (label None) keys as the unlabeled provider record exactly as
        // before; a labeled ref keys this seat's record.
        let seat = seat_key(provider, label);
        let (mut record, mut token) = self
            .read_login(&seat)
            .await
            .map_err(|err| resolve_error(err, provider, label.is_none()))?;

        let is_due = record.is_due(unix_now());
        if is_due
            || self
                .refresh_of(&seat)
                .is_successor_of_rejected_waiting(&token)
        {
            // A failed renewal is about this token.
            token_scope::note_given(&seat, &token);
            tracing::debug!(
                provider = %provider,
                seat = %seat,
                expires_at_unix = record.expiry(),
                is_due,
                "oauth access token due or rejected; entering refresh single-flight"
            );
            (record, token) = match self
                .renew_due(provider, &seat, &SeenToken::now(&token))
                .await
            {
                Ok(login) => login,
                Err(failure) => self
                    .usable_after(&failure, &seat)
                    .await
                    .ok_or_else(|| failure.into_request_error(provider, &seat))?,
            };
        }
        token_scope::note_given(&seat, &token);
        self.start_save(&seat);
        Ok(record)
    }

    /// The login `seat` holds now that its renewal ended in `failure`, if that
    /// may pass and a request can still go out with its token.
    async fn usable_after(&self, failure: &RefreshFailure, seat: &str) -> Option<Login> {
        if failure.relogin_cause().is_some() {
            return None;
        }
        let held = self.read_login(seat).await.ok()?;
        held.0.outlives_a_send(unix_now()).then_some(held)
    }

    /// Answer an upstream's rejection of the token `secret_ref` resolved to.
    /// `is_named` says whether the rejection names the credential as its
    /// cause.
    async fn recover(&self, secret_ref: &SecretRef, is_named: bool) -> Result<AuthRecovery> {
        let (provider, label) = login_ref(secret_ref)?;
        let seat = seat_key(provider, label);
        self.recover_rejected(provider, &seat, is_named)
            .await
            .map_err(|failure| failure.into_request_error(provider, &seat))
    }

    #[cfg(not(any(test, feature = "test-utils")))]
    #[inline]
    const fn assert_request_record(&self) {}
}

#[async_trait]
impl SecretStore for OAuthStore {
    async fn get(&self, secret_ref: &SecretRef) -> Result<String> {
        self.assert_request_record();
        self.current_record(secret_ref)
            .await
            .map(|rec| rec.access_token.expose().to_string())
    }

    async fn credential(&self, secret_ref: &SecretRef) -> Result<routectl_core::Credential> {
        self.assert_request_record();
        let rec = self.current_record(secret_ref).await?;
        Ok(routectl_core::Credential {
            token: rec.access_token.expose().to_string(),
            identity: Some(routectl_core::CredentialIdentity {
                account_id: rec.account.account_id,
                session_id: rec.session_id,
            }),
        })
    }

    async fn probe_credential(
        &self,
        secret_ref: &SecretRef,
    ) -> std::result::Result<(), CredentialProbeFailure> {
        let resolved = self.current_record(secret_ref).await;
        let is_stopping = self.is_stopping();
        if resolved.is_ok() && !is_stopping {
            return Ok(());
        }
        let SecretRef::OAuth { provider, label } = secret_ref else {
            return Err(CredentialProbeFailure::Unreadable);
        };
        if providers::lookup(provider).is_err() {
            return Err(CredentialProbeFailure::Unreadable);
        }
        let seat = seat_key(provider, label.as_deref());
        // A renewal that is held back is no news about the login: a final
        // refusal noted before stands, and without a failure the login may
        // still be renewed. This look makes no token call, but it can wait for
        // a request's renewal, so what is stored and noted is read after it.
        if is_stopping {
            let is_sendable = self.current_record(secret_ref).await.is_ok();
            let failure = self.renewal_failures().get(&seat).map(|f| f.reason);
            let stored = self.read_record(&seat).await;
            let is_refused = failure == Some(RenewalFailureReason::Refused)
                && stored.as_ref().is_ok_and(|login| login.is_due(unix_now()));
            let is_renewable = stored.is_ok_and(|login| login.has_refresh_token());
            if !is_refused && (is_sendable || failure.is_none() && is_renewable) {
                return Ok(());
            }
        }
        match self.read_record(&seat).await {
            Err(OAuthError::NotLoggedIn(_)) => Err(CredentialProbeFailure::NotLoggedIn),
            _ => Err(CredentialProbeFailure::Unreadable),
        }
    }

    async fn stored_login(&self, secret_ref: &SecretRef) -> Result<StoredLogin> {
        let SecretRef::OAuth { provider, label } = secret_ref else {
            return Err(Error::Auth(format!(
                "OAuthStore only handles oauth:// refs, got {secret_ref}",
            )));
        };
        match self
            .read_record(&seat_key(provider, label.as_deref()))
            .await
        {
            Ok(_) => Ok(StoredLogin::Present),
            Err(OAuthError::NotLoggedIn(_)) => Ok(StoredLogin::Missing),
            Err(_) => Ok(StoredLogin::Unreadable(
                self.unreadable_logins()
                    .unwrap_or(UnreadableLogins::Damaged),
            )),
        }
    }

    async fn set(&self, _secret_ref: &SecretRef, _value: &str) -> Result<()> {
        // OAuth tokens are minted by `routectl login`, not by manual
        // assignment. Refuse loudly so a typo (e.g. config builder
        // calling `set` with a static string) does not silently
        // overwrite real credentials.
        Err(Error::Auth(
            "oauth tokens are managed via `routectl login <provider>`; \
             direct `set` is not supported"
                .into(),
        ))
    }

    async fn delete(&self, secret_ref: &SecretRef) -> Result<()> {
        let (provider, label) = match secret_ref {
            SecretRef::OAuth { provider, label } => (provider, label),
            other => {
                return Err(Error::Auth(format!(
                    "OAuthStore only handles oauth:// refs, got {other}",
                )));
            }
        };
        // Delete targets only the named seat: a labeled ref removes that
        // seat's record and leaves sibling seats untouched; a bare ref
        // removes the unlabeled record exactly as before.
        self.remove_provider(&seat_key(provider, label.as_deref()))
            .await
            .map(|_| ())
            .map_err(Error::from)
    }

    async fn on_auth_failure(&self, secret_ref: &SecretRef) -> Result<AuthRecovery> {
        self.assert_request_record();
        self.recover(secret_ref, false).await
    }

    async fn on_credential_rejected(&self, secret_ref: &SecretRef) -> Result<AuthRecovery> {
        self.assert_request_record();
        self.recover(secret_ref, true).await
    }

    async fn account_id(&self, secret_ref: &SecretRef) -> Result<Option<String>> {
        let (provider, label) = match secret_ref {
            SecretRef::OAuth { provider, label } => (provider, label),
            other => {
                return Err(Error::Auth(format!(
                    "OAuthStore only handles oauth:// refs, got {other}",
                )));
            }
        };
        Ok(self
            .peek_account_id(&seat_key(provider, label.as_deref()))
            .await)
    }

    async fn peek_session_id(&self, secret_ref: &SecretRef) -> Option<String> {
        // Non-oauth refs carry no session metadata. Unlike `account_id`,
        // the trait signature returns `Option` (not `Result`), so a
        // non-oauth ref maps to `None` rather than an error -- the
        // caller treats "no session id" identically to "not an oauth
        // ref".
        let (provider, label) = match secret_ref {
            SecretRef::OAuth { provider, label } => (provider, label),
            _ => return None,
        };
        Self::peek_session_id(self, &seat_key(provider, label.as_deref())).await
    }

    async fn peek_cloud_project_id(&self, secret_ref: &SecretRef) -> Option<String> {
        // Non-oauth refs carry no project-id metadata; map to None
        // rather than an error (same pattern as peek_session_id).
        let (provider, label) = match secret_ref {
            SecretRef::OAuth { provider, label } => (provider, label),
            _ => return None,
        };
        Self::peek_cloud_project_id(self, &seat_key(provider, label.as_deref())).await
    }

    async fn set_cloud_project_id(&self, secret_ref: &SecretRef, project_id: &str) -> Result<()> {
        let (provider, label) = match secret_ref {
            SecretRef::OAuth { provider, label } => (provider, label),
            _ => return Ok(()),
        };
        Self::set_cloud_project_id(self, &seat_key(provider, label.as_deref()), project_id)
            .await
            .map_err(|err| {
                let err = err.for_request(OAuthError::ProjectIdNotUpdated);
                resolve_error(err, provider, label.is_none())
            })
    }

    async fn clear_cloud_project_id_if_matches(
        &self,
        secret_ref: &SecretRef,
        expected: &str,
    ) -> Result<bool> {
        let (provider, label) = match secret_ref {
            SecretRef::OAuth { provider, label } => (provider, label),
            _ => return Ok(false),
        };
        Self::clear_cloud_project_id_if_matches(
            self,
            &seat_key(provider, label.as_deref()),
            expected,
        )
        .await
        .map_err(|err| Error::from(err.for_request(OAuthError::ProjectIdNotUpdated)))
    }

    async fn list_seats(&self, secret_ref: &SecretRef) -> Result<Vec<SecretRef>> {
        let (provider, label) = match secret_ref {
            SecretRef::OAuth { provider, label } => (provider, label),
            // Non-oauth refs are single-ref by definition; mirror the
            // trait default rather than erroring (the composite store
            // only routes oauth:// refs here, but a direct caller that
            // hands a non-oauth ref to OAuthStore should still get the
            // single-ref answer, not a hard failure).
            other => return Ok(vec![other.clone()]),
        };
        // A labeled ref pins one seat: the operator already selected it,
        // so enumeration returns just that ref.
        if label.is_some() {
            return Ok(vec![secret_ref.clone()]);
        }
        // A bare pool ref expands to one ref per stored seat (default
        // first, then sorted labels). Each seat key is parsed back into
        // a provider + optional label so the returned refs round-trip
        // through `Display`/`parse`.
        let seat_keys = {
            let guard = self.inner.file.read().await;
            guard.seats_for_provider(provider)
        };
        // No stored seats yet (not logged in): fall back to the single
        // bare ref so the caller's downstream "not logged in" guidance
        // fires instead of an empty pool that silently resolves to
        // nothing.
        if seat_keys.is_empty() {
            return Ok(vec![secret_ref.clone()]);
        }
        Ok(seat_keys
            .into_iter()
            .map(|key| seat_ref_from_key(provider, &key))
            .collect())
    }
}

/// The provider and label of a stored login's reference.
fn login_ref(secret_ref: &SecretRef) -> Result<(&str, Option<&str>)> {
    match secret_ref {
        SecretRef::OAuth { provider, label } => Ok((provider, label.as_deref())),
        other => Err(Error::Auth(format!(
            "OAuthStore only handles oauth:// refs, got {other}",
        ))),
    }
}

/// Reconstruct a `SecretRef::OAuth` from a credentials-map seat key.
/// The unlabeled/default seat keys as the bare provider (label None);
/// a labeled seat keys as `provider#label` (the text after the first
/// `#` is the label). Inverse of `seat_key`.
fn seat_ref_from_key(provider: &str, seat_key: &str) -> SecretRef {
    let label = seat_key
        .strip_prefix(provider)
        .and_then(|rest| rest.strip_prefix('#'))
        .map(str::to_string);
    SecretRef::OAuth {
        provider: provider.to_string(),
        label,
    }
}

/// The error resolving or updating a seat surfaces. A missing default seat
/// keeps its login hint: the bare `routectl login <provider>` logs in
/// exactly that seat, and `provider` passed the registry lookup, so it
/// prints as written. A labeled seat gets no command, since only the
/// caller can print one that carries the label exactly.
fn resolve_error(err: OAuthError, provider: &str, is_default_seat: bool) -> Error {
    match err {
        OAuthError::NotLoggedIn(_) if is_default_seat => {
            Error::StoredLogin(format!("{err}; run `routectl login {provider}` first"))
        }
        err => Error::from(err),
    }
}

#[cfg(test)]
#[path = "seat_tests.rs"]
mod seat_tests;
