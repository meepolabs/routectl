//! Seat bookkeeping + SecretStore adapter.

use async_trait::async_trait;

use routectl_core::{AuthRecovery, Error, Result};

use crate::oauth::types::{seat_key, unix_now};
use crate::oauth::{OAuthError, file_io, providers};
use crate::{CredentialProbeFailure, SecretRef, SecretStore, StoredLogin};

use super::{OAuthStore, REFRESH_LEAD_SECS, sanitize_open_error};

impl OAuthStore {
    /// The stored record `secret_ref` names, refreshed first when its access
    /// token is near expiry. Token and identity are read from this one
    /// record: the cache read, the refresh's re-read under its seat lock and
    /// the record a refresh commits (or finds superseded) each hand back a
    /// whole record, never fields read at different times.
    async fn current_record(
        &self,
        secret_ref: &SecretRef,
    ) -> Result<crate::oauth::types::TokenRecord> {
        let (provider, label) = match secret_ref {
            SecretRef::OAuth { provider, label } => (provider, label),
            other => {
                return Err(Error::Auth(format!(
                    "OAuthStore only handles oauth:// refs, got {other}",
                )));
            }
        };
        // Validate provider is known. The lookup also gives operators
        // the authoritative "unknown oauth provider" message rather
        // than a silent miss. Validation keys on the provider id (the
        // flow registry is per-provider), independent of the seat.
        providers::lookup(provider).map_err(Error::from)?;

        // Resolve the credentials-map record by SEAT KEY: a bare ref
        // (label None) keys as the unlabeled provider record exactly as
        // before; a labeled ref keys this seat's record.
        let seat = seat_key(provider, label.as_deref());
        let rec = self
            .read_record(&seat)
            .await
            .map_err(|err| resolve_error(err, provider, label.is_none()))?;

        if rec.near_expiry(REFRESH_LEAD_SECS, unix_now()) {
            tracing::debug!(
                provider = %provider,
                seat = %seat,
                expires_at_unix = rec.expires_at_unix,
                "oauth access token near expiry; entering refresh single-flight"
            );
            return self
                .refresh_under_lock(provider, &seat, &rec, false, false)
                .await;
        }
        Ok(rec)
    }

    /// Take `seat`'s record from the credentials file into the cache when it
    /// carries another access token than the cached one, returning whether
    /// the cache now holds a record taken this way. That stays true until the
    /// next reload, so with a record that has no refresh token every rejected
    /// request gets its retry until then.
    ///
    /// Taking a record that can be refreshed holds back that refresh for
    /// `COOLDOWN_CAP_SECS`, the limit a cooldown has for the same thing.
    /// Until then a rejection the upstream types as an invalid credential is
    /// answered as renewed with no call to the token endpoint: the store is
    /// not told which token was rejected, and a late answer about the
    /// replaced one must not refresh the login that replaced it. Only a
    /// record with yet another access token starts the time again.
    ///
    /// The limits: a rejection of the taken token itself is not refreshed
    /// while the hold lasts. The hold ends at the cap or at a reload,
    /// whichever comes first, and an answer about the replaced token that
    /// arrives after either refreshes the new login as the ordinary path
    /// does.
    ///
    /// The cache write guard is held across the read, in the order
    /// `reload_from_disk` takes it. A file that cannot be read offers no
    /// newer record.
    async fn adopt_stored_record(&self, seat: &str) -> bool {
        let mut cache = self.inner.file.write().await;
        let stored = match file_io::load(&self.inner.path).await {
            Ok(file) => file.get(seat).cloned(),
            Err(err) => {
                tracing::warn!(
                    cause = %sanitize_open_error(&err),
                    "could not re-read the credentials file after a rejected login"
                );
                None
            }
        };
        let newer = stored.filter(|stored| {
            cache
                .get(seat)
                .is_some_and(|cached| cached.access_token != stored.access_token)
        });
        let mut adopted = self
            .inner
            .adopted_seats
            .lock()
            .expect("adopted_seats mutex poisoned");
        if let Some(newer) = newer {
            cache.upsert(seat, newer);
            adopted.insert(seat.to_string(), self.now());
        }
        adopted.contains_key(seat)
    }

    /// Whether `seat`'s record was taken from the file less than
    /// `COOLDOWN_CAP_SECS` ago. A clock set back to before that moment ends
    /// the hold rather than extending it.
    fn adoption_holds_refresh(&self, seat: &str) -> bool {
        let adopted = self
            .inner
            .adopted_seats
            .lock()
            .expect("adopted_seats mutex poisoned");
        // Read under the lock, as an adoption reads it: a time read before
        // waiting for one would make that adoption look like a clock set back.
        let now = self.now();
        adopted
            .get(seat)
            .and_then(|adopted_at| now.checked_sub(*adopted_at))
            .is_some_and(|held_for| held_for < Self::COOLDOWN_CAP_SECS)
    }
}

#[async_trait]
impl SecretStore for OAuthStore {
    async fn get(&self, secret_ref: &SecretRef) -> Result<String> {
        self.current_record(secret_ref)
            .await
            .map(|rec| rec.access_token.expose().to_string())
    }

    async fn credential(&self, secret_ref: &SecretRef) -> Result<routectl_core::Credential> {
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
        if self.get(secret_ref).await.is_ok() {
            return Ok(());
        }
        let SecretRef::OAuth { provider, label } = secret_ref else {
            return Err(CredentialProbeFailure::Unreadable);
        };
        if providers::lookup(provider).is_err() {
            return Err(CredentialProbeFailure::Unreadable);
        }
        match self
            .read_record(&seat_key(provider, label.as_deref()))
            .await
        {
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
            Err(_) => Ok(StoredLogin::Unreadable),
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

    async fn on_auth_failure(&self, secret_ref: &SecretRef) -> Result<()> {
        // The router calls this after an upstream 401 against a
        // credential resolved from this store. Force a refresh -- the
        // upstream said the access token is dead regardless of what
        // `expires_at_unix` claims (clock skew, server-side rotation,
        // revocation). The single-flight gate inside `force_refresh_seat`
        // collapses a 401 storm into one POST. Targets only the named
        // seat: a 401 on a labeled seat force-refreshes that seat's
        // record and leaves sibling seats untouched.
        let (provider, label) = match secret_ref {
            SecretRef::OAuth { provider, label } => (provider, label),
            other => {
                return Err(Error::Auth(format!(
                    "OAuthStore only handles oauth:// refs, got {other}",
                )));
            }
        };
        self.force_refresh_seat(provider, &seat_key(provider, label.as_deref()), false)
            .await
            .map(|_| ())
    }

    async fn on_credential_rejected(&self, secret_ref: &SecretRef) -> Result<AuthRecovery> {
        if let SecretRef::OAuth { provider, label } = secret_ref {
            let seat = seat_key(provider, label.as_deref());
            if let Ok(record) = self.read_record(&seat).await {
                let is_held = self.adoption_holds_refresh(&seat);
                if is_held || !record.has_refresh_token() {
                    let has_newer = self.adopt_stored_record(&seat).await;
                    return Ok(if is_held || has_newer {
                        AuthRecovery::Renewed
                    } else {
                        AuthRecovery::NotRenewable
                    });
                }
            }
        }
        self.on_auth_failure(secret_ref)
            .await
            .map(|()| AuthRecovery::Renewed)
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
            .map_err(|err| resolve_error(err, provider, label.is_none()))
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
        .map_err(Error::from)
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
