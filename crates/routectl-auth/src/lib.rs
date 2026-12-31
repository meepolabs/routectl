//! Secret references and the stores that resolve them for routectl.
//!
//! A [`SecretRef`] names a credential by scheme (`env://`, `file://`,
//! `literal:`, or `oauth://`); a [`SecretStore`] resolves a reference to
//! its current value and mediates rotation on authentication failure.
//! [`MemoryStore`] serves the non-managed schemes, and
//! [`ManagedSecretStore`] captures operator-provided secrets into a
//! permission-restricted directory.
//!
//! With the `oauth` feature enabled, the [`oauth`] module adds
//! subscription-OAuth credentials: a login flow, an on-disk credential
//! store, and near-expiry token refresh behind a single-flight gate.
//! Disabling the feature reduces the crate to the `env://`, `file://`,
//! and `literal:` schemes with a leaner dependency tree.
#![deny(rustdoc::broken_intra_doc_links)]
#![warn(missing_docs)]

pub mod atomic_write;
mod memory_store;
#[cfg(feature = "oauth")]
pub mod oauth;
mod secret_capture;
mod secret_ref;
mod store;

pub use memory_store::{MemoryStore, SecretRefProblem};
pub use secret_capture::{
    ManagedSecretStore, SecretCaptureError, SecretCaptureResult, default_secret_dir, env_ref,
};
pub use secret_ref::{
    CredentialRef, NOT_AN_ENV_NAME, NOT_AN_ENV_NAME_SHOWN, SecretRef, SecretScheme,
    env_name_for_display, secret_uri_for_display,
};
pub use store::{CredentialProbeFailure, SecretStore, StoredLogin, UnreadableLogins};

#[cfg(feature = "oauth")]
pub use oauth::{
    ChangedLogins, DefinitiveCause, ForcedRefreshError, LocalProbe, LoginOptions, OAuthError,
    OAuthStore, OAuthStoreProjectCache, OpenOutcome, PeekedAccessToken, PeekedCredential,
    RefreshOutcome, RenewalFailure, RenewalFailureReason,
};
