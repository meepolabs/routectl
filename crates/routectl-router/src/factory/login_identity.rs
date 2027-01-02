//! Request identity of an openai-responses provider whose bearer is a stored
//! login: the ChatGPT account id and the session id it sends are read with
//! the bearer, from the same stored record, on every request.
//!
//! The account id keeps the precedence the factory resolves it with. With no
//! `account_id_ref`, or one naming the bearer's own seat, it is the bearer
//! record's own account id. With a ref to another seat or a static source it
//! is the value resolved at build time, unchanged by the bearer's record.

use std::sync::Arc;

use routectl_auth::SecretRef;
use routectl_core::{AuthRecovery, Credential, CredentialIdentity, Result, TokenSource};

use super::build::{BuildContext, missing_account_id};
use crate::seat_pool::account_id_is_bearers_own;

/// Where a request's ChatGPT account id comes from.
#[derive(Debug, Clone)]
enum AccountSource {
    /// The bearer record's own account id, read with the bearer.
    BearerRecord,
    /// A value resolved at build time from another source.
    Fixed(Option<String>),
}

/// A bearer source that also answers the identity to send with it.
struct LoginIdentityToken {
    inner: Arc<dyn TokenSource>,
    account: AccountSource,
    name: String,
    provider: String,
    label: Option<String>,
    is_explicit: bool,
}

impl std::fmt::Debug for LoginIdentityToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoginIdentityToken")
            .field("inner", &self.inner)
            .field(
                "account",
                &matches!(self.account, AccountSource::BearerRecord),
            )
            .finish_non_exhaustive()
    }
}

#[async_trait::async_trait]
impl TokenSource for LoginIdentityToken {
    async fn token(&self) -> Result<String> {
        self.inner.token().await
    }

    async fn on_auth_failure(&self) -> Result<AuthRecovery> {
        self.inner.on_auth_failure().await
    }

    async fn on_credential_rejected(&self) -> Result<AuthRecovery> {
        self.inner.on_credential_rejected().await
    }

    async fn credential(&self) -> Result<Credential> {
        let credential = self.inner.credential().await?;
        let stored = credential.identity.unwrap_or_default();
        let account_id = match &self.account {
            AccountSource::Fixed(value) => value.clone(),
            AccountSource::BearerRecord => match stored.account_id {
                Some(id) => Some(id),
                None => {
                    return Err(missing_account_id(
                        &self.name,
                        &self.provider,
                        self.label.as_deref(),
                        self.is_explicit,
                    ));
                }
            },
        };
        Ok(Credential {
            token: credential.token,
            identity: Some(CredentialIdentity {
                account_id,
                session_id: stored.session_id,
            }),
        })
    }
}

/// `auth` for the provider `ctx` builds, answering per request the identity
/// to send with each bearer. `built_account_id` is the account id the
/// factory resolved at build time. A bearer that is not a stored login is
/// returned unchanged: the config's build-time values stand.
pub(super) fn with_login_identity(
    ctx: &BuildContext<'_>,
    auth: Arc<dyn TokenSource>,
    built_account_id: Option<String>,
) -> Result<Arc<dyn TokenSource>> {
    let Some(bearer @ SecretRef::OAuth { provider, label }) = ctx.plan.secret_ref() else {
        return Ok(auth);
    };
    let explicit = ctx
        .entry
        .account_id_ref
        .as_deref()
        .map(SecretRef::parse)
        .transpose()?;
    let account = if account_id_is_bearers_own(bearer, explicit.as_ref()) {
        AccountSource::BearerRecord
    } else {
        AccountSource::Fixed(built_account_id)
    };
    Ok(Arc::new(LoginIdentityToken {
        inner: auth,
        account,
        name: ctx.name.to_string(),
        provider: provider.clone(),
        label: label.clone(),
        is_explicit: explicit.is_some(),
    }))
}
