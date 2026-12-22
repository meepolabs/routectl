//! Where a usage row's credential came from, decided from what the row itself
//! recorded and never from current configuration.

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ValueRef};
use serde::{Serialize, Serializer};

/// Whether one row recorded usage that has a price.
macro_rules! priceable_usage {
    () => {
        concat!(
            "(input_tokens <> 0 OR output_tokens <> 0 OR reasoning_tokens <> 0
            OR cache_read <> 0 OR ",
            cache_write_total_expr!(),
            " <> 0)"
        )
    };
}

/// One row's credential source, as a [`CredentialSource`] token or NULL.
///
/// The first branch that holds decides:
///
/// 1. No attempt, or no provider: nothing was served, so there is no source.
///    Usage recorded anyway is `unknown` rather than dropped.
/// 2. A recorded seat is a managed login. A row never has both a seat and the
///    forwarded marker, so testing the seat first spares those rows the read
///    of `extra`, which no index holds.
/// 3. The forwarded marker is the client's own credential. `json_extract`
///    fails the whole statement on one malformed value, hence `json_valid`.
/// 4. A recorded `operation` dates the row to a version that writes the marker
///    and the seat, so having neither means the provider's configured
///    credential.
/// 5. An older row says nothing either way.
macro_rules! credential_source_expr {
    () => {
        concat!(
            "CASE
        WHEN attempt_count = 0 OR provider IS NULL
            THEN CASE WHEN ",
            priceable_usage!(),
            " THEN 'unknown' END
        WHEN seat IS NOT NULL THEN 'managed_login'
        WHEN CASE WHEN json_valid(extra)
            THEN json_extract(extra, '$.credential_source') END = 'forwarded'
            THEN 'client_provided'
        WHEN operation IS NOT NULL THEN 'configured_credential'
        ELSE 'unknown' END"
        )
    };
}

/// The source of the credential a request was served with. It says nothing
/// about who paid for the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CredentialSource {
    /// A login routectl manages; the row recorded its seat.
    ManagedLogin,
    /// A credential from the provider's configuration, such as an API key or a
    /// cloud identity.
    ConfiguredCredential,
    /// The client's own credential, forwarded.
    ClientProvided,
    /// The row does not record enough to tell.
    Unknown,
}

impl CredentialSource {
    const ALL: [Self; 4] = [
        Self::ManagedLogin,
        Self::ConfiguredCredential,
        Self::ClientProvided,
        Self::Unknown,
    ];

    /// The token of this source, in the ledger reads and on the wire.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ManagedLogin => "managed_login",
            Self::ConfiguredCredential => "configured_credential",
            Self::ClientProvided => "client_provided",
            Self::Unknown => "unknown",
        }
    }
}

impl Serialize for CredentialSource {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl FromSql for CredentialSource {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let token = value.as_str()?;
        Self::ALL
            .into_iter()
            .find(|source| source.as_str() == token)
            .ok_or_else(|| FromSqlError::Other(format!("credential source {token:?}").into()))
    }
}

#[cfg(test)]
#[path = "credential_source_tests.rs"]
mod tests;
