//! Why a configured model has no provider after a build.
//!
//! The cause is chosen where the build fails and carried beside the error,
//! never read back from its text. Nothing here holds error text, a path, an
//! address or a credential value: a model and its provider entry are named by
//! their config keys, a login by its provider id and label, and an
//! environment variable only when its text has the shape of a name.

use std::collections::BTreeSet;

use routectl_auth::{NOT_AN_ENV_NAME_SHOWN, SecretRef, env_name_for_display};
use routectl_core::Error;

/// One configured model the build left out, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelLoadFailure {
    /// The `[models]` table key.
    pub model: String,
    /// The model's `provider` value.
    pub provider_entry: String,
    /// What the build could not get.
    pub cause: LoadFailureCause,
}

/// What a provider build could not get.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadFailureCause {
    /// No login is stored for this provider and label.
    LoginNotStored {
        /// The OAuth provider id.
        provider: String,
        /// The seat label; `None` for the default login.
        label: Option<String>,
    },
    /// The credentials store was opened over a file it could not read.
    LoginsUnreadable,
    /// The login is stored without a ChatGPT account id.
    NoAccountId {
        /// The OAuth provider id.
        provider: String,
        /// The seat label; `None` for the default login.
        label: Option<String>,
    },
    /// An `env://` reference did not resolve.
    EnvNotSet {
        /// The variable, or `None` when the text after `env://` is not an
        /// environment variable name.
        name: Option<String>,
    },
    /// A `file://` reference did not resolve.
    SecretFileUnreadable,
    /// The AWS profile or credential chain gave no credentials.
    AwsCredentialsUnavailable,
    /// Anything else; the log line of the build has the detail.
    Other,
}

impl LoadFailureCause {
    /// The cause of a failed read of `secret_ref`, a reference resolved once
    /// at build.
    pub(crate) fn unresolved(secret_ref: &SecretRef) -> Self {
        match secret_ref {
            SecretRef::Env(var) => {
                let shown = env_name_for_display(var);
                Self::EnvNotSet {
                    name: (shown != NOT_AN_ENV_NAME_SHOWN).then(|| shown.into_owned()),
                }
            }
            SecretRef::File(_) => Self::SecretFileUnreadable,
            _ => Self::Other,
        }
    }

    /// Whether a completed reload of the stored logins, which changed the
    /// records of `changed_seats`, may have ended this failure.
    pub(crate) fn may_end_with(&self, changed_seats: &BTreeSet<String>) -> bool {
        match self {
            Self::LoginNotStored { provider, label } | Self::NoAccountId { provider, label } => {
                changed_seats.contains(&routectl_auth::oauth::seat_key(provider, label.as_deref()))
            }
            Self::LoginsUnreadable => true,
            Self::EnvNotSet { .. }
            | Self::SecretFileUnreadable
            | Self::AwsCredentialsUnavailable
            | Self::Other => false,
        }
    }
}

/// A provider build error with its typed cause. An error with no cause of its
/// own converts to [`LoadFailureCause::Other`].
#[derive(Debug)]
pub struct BuildFailure(Box<(Error, LoadFailureCause)>);

pub type BuildResult<T> = std::result::Result<T, BuildFailure>;

impl BuildFailure {
    pub(crate) fn new(error: Error, cause: LoadFailureCause) -> Self {
        Self(Box::new((error, cause)))
    }

    pub(crate) const fn error(&self) -> &Error {
        &self.0.0
    }

    pub(crate) const fn cause(&self) -> &LoadFailureCause {
        &self.0.1
    }
}

impl From<Error> for BuildFailure {
    fn from(error: Error) -> Self {
        Self::new(error, LoadFailureCause::Other)
    }
}

impl From<BuildFailure> for Error {
    fn from(failure: BuildFailure) -> Self {
        failure.0.0
    }
}
