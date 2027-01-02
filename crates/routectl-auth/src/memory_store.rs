//! Default `SecretStore` impl. Resolves `env://` and `file://` secret
//! references at read-time. `literal:` refs are rejected here as well as
//! at parse -- defense in depth for a programmatically-constructed
//! `SecretRef::Literal`, which can never come from a URI. There is no
//! in-memory key/value back end any more -- the name is preserved for
//! backwards-compat with existing callers and tests.
//!
//! Routectl never auto-discovers credentials from third-party tools;
//! every secret source is explicit-by-config in the user's TOML.

use std::path::Path;

use async_trait::async_trait;
use routectl_core::{Error, Result};

use crate::{SecretRef, SecretStore};

/// Default [`SecretStore`] that resolves `env://` and `file://`
/// references at read-time and rejects `literal:` references.
#[derive(Clone, Default)]
pub struct MemoryStore;

impl MemoryStore {
    /// Construct a new store.
    pub const fn new() -> Self {
        Self
    }

    /// Check that `secret_ref` resolves the way [`SecretStore::get`] would,
    /// to a value that is not empty or all whitespace, without returning
    /// the value and without logging. The same acceptance, permission and
    /// size rules apply; the failure carries no name, path or OS error.
    pub async fn validate(
        &self,
        secret_ref: &SecretRef,
    ) -> std::result::Result<(), SecretRefProblem> {
        match self.resolve(secret_ref, Failures::Quiet).await {
            Ok(value) if value.trim().is_empty() => Err(SecretRefProblem::Empty),
            Ok(_) => Ok(()),
            Err(_) => Err(SecretRefProblem::Unresolved),
        }
    }

    async fn resolve(&self, secret_ref: &SecretRef, failures: Failures) -> Result<String> {
        let log = failures == Failures::Warn;
        match secret_ref {
            SecretRef::Env(var) => std::env::var(var).map_err(|_| {
                let shown = crate::env_name_for_display(var);
                if log {
                    tracing::warn!(
                        scheme = "env://",
                        var = %shown,
                        reason = "not set",
                        "secret resolution failed",
                    );
                }
                Error::Auth(format!("env var {shown} not set"))
            }),
            SecretRef::Literal(_) => Err(crate::secret_ref::literal_rejected()),
            SecretRef::File(path) => read_secret_file(path, failures).await,
            SecretRef::OAuth { provider, .. } => {
                // MemoryStore does not own the OAuth store. The
                // composite store in routectl-cli (CompositeStore)
                // routes oauth:// refs to OAuthStore before they reach
                // here. If a caller wires only a MemoryStore (e.g.
                // tests, downstream embedders), oauth:// is a hard
                // error -- not a silent miss.
                if log {
                    tracing::warn!(
                        scheme = "oauth://",
                        provider = %provider,
                        reason = "MemoryStore does not handle oauth:// refs",
                        "secret resolution failed",
                    );
                }
                Err(Error::Auth(format!(
                    "oauth://{provider} cannot be resolved by MemoryStore; \
                     wire a CompositeStore that includes OAuthStore (or run \
                     `routectl login {provider}` from the CLI binary)",
                )))
            }
        }
    }
}

/// Whether a failed resolution logs its `secret resolution failed` line.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Failures {
    Warn,
    Quiet,
}

/// Why [`MemoryStore::validate`] refused a reference. Carries no text from
/// the reference or its source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SecretRefProblem {
    /// The reference names no usable source: unset, unreadable, refused by
    /// a permission, type or size rule, or a scheme this store does not
    /// resolve.
    Unresolved,
    /// The source resolved to an empty or all-whitespace value.
    Empty,
}

impl std::fmt::Display for SecretRefProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unresolved => "secret reference did not resolve",
            Self::Empty => "secret reference resolved to an empty value",
        })
    }
}

impl std::error::Error for SecretRefProblem {}

#[async_trait]
impl SecretStore for MemoryStore {
    async fn get(&self, secret_ref: &SecretRef) -> Result<String> {
        self.resolve(secret_ref, Failures::Warn).await
    }

    async fn set(&self, _secret_ref: &SecretRef, _value: &str) -> Result<()> {
        // All sources are read-only via routectl. Users manage env vars,
        // files, and OAuth tokens through their own tooling -- routectl
        // just resolves them at request time (OAuth tokens flow through
        // `routectl login`, not `set`).
        Err(Error::Auth(
            "secrets are read-only via routectl; manage env vars / files outside the binary".into(),
        ))
    }

    async fn delete(&self, _secret_ref: &SecretRef) -> Result<()> {
        Err(Error::Auth(
            "secrets are read-only via routectl; manage env vars / files outside the binary".into(),
        ))
    }
}

/// Read a secret from a file. Trims trailing whitespace (handles the
/// common case where the file has a trailing newline).
///
/// TOCTOU-safe on Unix: opens the file ONCE, then `fstat`s the open
/// file descriptor (not the path) before reading bytes. This means
/// the permission check, the symlink/special-file check, and the read
/// all observe the same inode -- a `mv` or symlink swap between the
/// open and the stat cannot trick the check.
///
/// Refuses files that are not regular files (catches symlinks pointing
/// at devices/fifos/etc.), and refuses any file with `0o077`-readable
/// permissions (group or other has any bit set). `chmod 600` or `400`
/// is the recommended pattern.
async fn read_secret_file(path: &Path, failures: Failures) -> Result<String> {
    let log = failures == Failures::Warn;
    let path_owned = path.to_path_buf();
    let display = path_owned.display().to_string();

    tokio::task::spawn_blocking(move || -> Result<String> {
        use std::io::Read;

        // Defense in depth: `SecretRef::parse()` rejects relative
        // `file://` URIs, but `SecretRef::File` is publicly
        // constructible -- programmatic callers (tests, downstream
        // crates) could pass a relative path that would otherwise be
        // resolved against the process CWD. Refuse here so the
        // "absolute path" invariant holds at every entry point.
        if !path_owned.is_absolute() {
            if log {
                tracing::warn!(
                    scheme = "file://",
                    path = %path_owned.display(),
                    reason = "relative path",
                    "secret resolution failed",
                );
            }
            return Err(Error::Auth(format!(
                "secret file `{}` must be an absolute path; relative paths are refused (CWD-relative resolution is unsafe)",
                path_owned.display()
            )));
        }

        let file = open_secret_file(&path_owned).map_err(|e| {
            if log {
                tracing::warn!(
                    scheme = "file://",
                    path = %path_owned.display(),
                    reason = "open failed",
                    error = %e,
                    "secret resolution failed",
                );
            }
            Error::Auth(format!(
                "failed to open secret file `{}`: {e}",
                path_owned.display()
            ))
        })?;

        let meta = file.metadata().map_err(|e| {
            if log {
                tracing::warn!(
                    scheme = "file://",
                    path = %path_owned.display(),
                    reason = "stat failed",
                    error = %e,
                    "secret resolution failed",
                );
            }
            Error::Auth(format!(
                "failed to stat secret file `{}`: {e}",
                path_owned.display()
            ))
        })?;

        if !meta.is_file() {
            if log {
                tracing::warn!(
                    scheme = "file://",
                    path = %path_owned.display(),
                    reason = "not a regular file",
                    "secret resolution failed",
                );
            }
            return Err(Error::Auth(format!(
                "secret file `{}` is not a regular file (refusing symlink to special file or directory)",
                path_owned.display()
            )));
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = meta.permissions().mode();
            if mode & 0o077 != 0 {
                if log {
                    tracing::warn!(
                        scheme = "file://",
                        path = %path_owned.display(),
                        mode = format!("{:o}", mode & 0o7777),
                        reason = "group/other readable; chmod 600 or 400",
                        "secret resolution failed",
                    );
                }
                return Err(Error::Auth(format!(
                    "secret file `{}` has permissions {:o}; use chmod 600 or 400 to restrict reads to the owner",
                    path_owned.display(),
                    mode & 0o7777
                )));
            }
        }

        // Cap the read at 1 MiB. Real secrets are bytes-to-kilobytes; a
        // misconfigured `file://` URI pointing at /var/log/syslog (or worse,
        // /dev/zero through a symlink that got past the regular-file check
        // via TOCTOU) would otherwise drive the process toward OOM.
        const MAX_SECRET_FILE_BYTES: u64 = 1 << 20;
        let len = meta.len();
        if len > MAX_SECRET_FILE_BYTES {
            return Err(Error::Auth(format!(
                "secret file `{}` is {} bytes; refusing to load (cap is {} bytes)",
                path_owned.display(),
                len,
                MAX_SECRET_FILE_BYTES
            )));
        }

        let mut buf = Vec::with_capacity(len as usize);
        file.take(MAX_SECRET_FILE_BYTES).read_to_end(&mut buf).map_err(|e| {
            Error::Auth(format!(
                "failed to read secret file `{}`: {e}",
                path_owned.display()
            ))
        })?;

        let s = String::from_utf8(buf).map_err(|e| {
            if log {
                tracing::warn!(
                    scheme = "file://",
                    path = %path_owned.display(),
                    reason = "not utf8",
                    "secret resolution failed",
                );
            }
            Error::Auth(format!(
                "secret file `{}` is not valid UTF-8: {e}",
                path_owned.display()
            ))
        })?;
        Ok(s.trim_end().to_string())
    })
    .await
    .map_err(|e| {
        let kind = if e.is_panic() { "panicked" } else { "was cancelled" };
        Error::Auth(format!("secret file read for `{display}` {kind}: {e}"))
    })?
}

/// Open `path` read-only for [`read_secret_file`]. On Unix the open is
/// non-blocking, so every file type opens at once and is validated by the
/// regular-file check on the same descriptor; a regular file reads as
/// usual.
fn open_secret_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    options.open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn default_list_seats_returns_single_ref() {
        // MemoryStore inherits the trait's default `list_seats`: any ref
        // is a single credential, so enumeration echoes the input ref.
        let store = MemoryStore::new();
        for sr in [
            SecretRef::Env("FOO".into()),
            SecretRef::Literal("bar".into()),
            SecretRef::OAuth {
                provider: "anthropic".into(),
                label: None,
            },
        ] {
            let seats = store.list_seats(&sr).await.unwrap();
            assert_eq!(seats, vec![sr]);
        }
    }

    #[tokio::test]
    async fn default_clear_cloud_project_id_if_matches_returns_false() {
        // MemoryStore inherits the trait default: a non-oauth ref has no
        // writable backing store, so a compare-and-clear is a no-op that
        // reports "nothing cleared".
        let store = MemoryStore::new();
        let cleared = store
            .clear_cloud_project_id_if_matches(&SecretRef::Env("FOO".into()), "projects/anything")
            .await
            .unwrap();
        assert!(!cleared);
    }
}
