use std::borrow::Cow;
use std::fmt;
use std::path::PathBuf;

use routectl_core::{Error, Result};

/// A reference to a secret, resolved at use-time. Four sources, all
/// explicit-by-config -- the user picks per provider in TOML by writing
/// the appropriate URI scheme. Routectl never auto-discovers credentials.
#[derive(Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SecretRef {
    /// `env://VAR_NAME` -> process env var. Silent on every platform;
    /// the value is visible to anything that can read this process's
    /// environment (e.g. `/proc/<pid>/environ`).
    Env(String),
    /// `file:///absolute/path/to/key` -> file contents (trimmed). The
    /// file's permissions should restrict reads to the current user
    /// (mode 600 / 400). Compatible with sops, age, doppler-cli,
    /// vault-agent, or any tool that drops a token into a file.
    File(PathBuf),
    /// `literal:hunter2` -> inline plaintext. REJECTED at parse and at
    /// resolve: it is the one scheme that puts the plaintext key on argv
    /// (visible in `ps` and shell history) AND persists it inline in
    /// config, defeating the refs-only secret model. The variant is
    /// retained so a programmatically-constructed value still redacts via
    /// `Display`/`Debug`, but it can never be produced from a URI nor
    /// resolved to a value. Use `--api-key-stdin`, the hidden prompt, or
    /// `env://VAR` instead.
    Literal(String),
    /// `oauth://<provider>` -> token resolved from the routectl-managed
    /// OAuth credentials store. Provider must have been logged in via
    /// `routectl login <provider>` first. Resolution reads the token
    /// from `~/.config/routectl/credentials.json`; refresh and 401-retry
    /// are handled transparently by `OAuthStore`.
    ///
    /// An optional `#label` after the provider names a specific seat
    /// within that provider's credential pool (`oauth://anthropic#seat-b`).
    /// A bare `oauth://anthropic` carries `label: None` -- the default/pool
    /// seat -- and is byte-for-byte identical to today's semantics.
    OAuth {
        /// Provider id (the segment after `oauth://`).
        provider: String,
        /// Optional seat label (the segment after `#`); `None` selects the
        /// default/pool seat.
        label: Option<String>,
    },
}

impl SecretRef {
    /// Parse a secret URI into a [`SecretRef`]. Recognizes the `env://`,
    /// `file://`, and `oauth://` schemes; `literal:` is rejected. Returns
    /// an error without echoing the input value.
    pub fn parse(uri: &str) -> Result<Self> {
        if let Some(var) = uri.strip_prefix("env://") {
            if var.is_empty() {
                return Err(Error::Auth("env:// URI missing variable name".into()));
            }
            return Ok(Self::Env(var.to_string()));
        }
        if let Some(rest) = uri.strip_prefix("file://") {
            if rest.is_empty() {
                return Err(Error::Auth("file:// URI missing path".into()));
            }
            let path = PathBuf::from(rest);
            if !path.is_absolute() {
                return Err(Error::Auth(
                    "file:// URI must be an absolute path; use `file:///abs/path/to/key`".into(),
                ));
            }
            return Ok(Self::File(path));
        }
        if uri.strip_prefix("literal:").is_some() {
            // Rejected at parse so BOTH `--secret-ref literal:...` and a
            // hand-written `credential = "literal:..."` fail. The error
            // never echoes the value (it is secret material that reaches
            // operator-facing stdout via `config check`) -- it only names
            // the safe alternatives.
            return Err(literal_rejected());
        }
        if let Some(rest) = uri.strip_prefix("oauth://") {
            // Split on the FIRST `#`: text before is the provider, text
            // after is an optional seat label. A bare `oauth://anthropic`
            // (no `#`) is the default/pool seat -- `label: None`.
            let (prov, label) = match rest.split_once('#') {
                Some((p, l)) => (p, Some(l)),
                None => (rest, None),
            };
            if prov.is_empty() {
                return Err(Error::Auth("oauth:// URI missing provider name".into()));
            }
            if matches!(label, Some(l) if l.trim().is_empty()) {
                return Err(Error::Auth(
                    "oauth:// URI has an empty seat label after `#`".into(),
                ));
            }
            // Provider name validation is deferred to the OAuth store at
            // use-time -- mirroring env:// where existence of the var is
            // also a use-time check, not a parse-time one.
            return Ok(Self::OAuth {
                provider: prov.to_string(),
                label: label.map(str::to_string),
            });
        }
        // The fallthrough never renders any byte of `uri`: an unprefixed
        // or unknown-scheme value may be an API key pasted in by mistake,
        // and this error reaches operator-facing stdout via `config check`
        // -> shell history / CI logs.
        Err(Error::Auth(
            "unrecognized secret URI scheme (expected env://, file://, or oauth://)".into(),
        ))
    }
}

macro_rules! not_an_env_name {
    () => {
        "a value that is not an environment variable name"
    };
}

/// What routectl prints in place of the text after `env://` when that text
/// is not an environment variable name. Nothing of the text itself is
/// printed: a value that is not a name may be a key pasted in its place.
pub const NOT_AN_ENV_NAME: &str = not_an_env_name!();

/// [`NOT_AN_ENV_NAME`] as [`env_name_for_display`] renders it, in angle
/// brackets.
pub const NOT_AN_ENV_NAME_SHOWN: &str = concat!("<", not_an_env_name!(), ">");

/// `[A-Za-z_][A-Za-z0-9_]*`: the portable environment variable name.
pub fn is_env_name(var: &str) -> bool {
    let mut bytes = var.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// The text after `env://` as it may be printed or logged: the name itself
/// when it is an environment variable name, else [`NOT_AN_ENV_NAME_SHOWN`].
#[must_use]
pub fn env_name_for_display(var: &str) -> Cow<'_, str> {
    if is_env_name(var) {
        Cow::Borrowed(var)
    } else {
        Cow::Borrowed(NOT_AN_ENV_NAME_SHOWN)
    }
}

/// A secret URI as it may be printed: an `env://` reference goes through
/// [`env_name_for_display`]; any other text is returned unchanged.
#[must_use]
pub fn secret_uri_for_display(uri: &str) -> Cow<'_, str> {
    match uri.strip_prefix("env://") {
        Some(var) if !is_env_name(var) => Cow::Owned(format!("env://{NOT_AN_ENV_NAME_SHOWN}")),
        _ => Cow::Borrowed(uri),
    }
}

/// The secret-ref scheme allowlist every leak-safe label site renders from.
/// [`Self::classify`] returns `None` for anything off the list, and a label
/// site classifying raw ref text renders `None` as the fixed label
/// `unknown`; a site starting from a parsed [`SecretRef`] is always on the
/// list. No label carries a byte of the ref body, so a value pasted into a
/// ref field (which IS secret material) never reaches a label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SecretScheme {
    /// `env://VAR_NAME`.
    Env,
    /// `file:///absolute/path`.
    File,
    /// `oauth://<provider>[#label]`.
    OAuth,
    /// `literal:<value>` (rejected at parse; still a recognized scheme).
    Literal,
}

impl SecretScheme {
    /// Every scheme, in classification order.
    pub const ALL: &'static [Self] = &[Self::Env, Self::File, Self::OAuth, Self::Literal];

    /// The scheme whose prefix `uri` starts with, matched case-sensitively
    /// exactly as [`SecretRef::parse`] matches. `None` for anything else,
    /// including a bare value with no scheme.
    #[must_use]
    pub fn classify(uri: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|scheme| uri.starts_with(scheme.as_prefix()))
    }

    /// The URI prefix spelling: `env://`, `file://`, `oauth://`, `literal:`.
    #[must_use]
    pub const fn as_prefix(self) -> &'static str {
        match self {
            Self::Env => "env://",
            Self::File => "file://",
            Self::OAuth => "oauth://",
            Self::Literal => "literal:",
        }
    }

    /// The bare token spelling: `env`, `file`, `oauth`, `literal`.
    #[must_use]
    pub const fn as_token(self) -> &'static str {
        match self {
            Self::Env => "env",
            Self::File => "file",
            Self::OAuth => "oauth",
            Self::Literal => "literal",
        }
    }
}

impl From<&SecretRef> for SecretScheme {
    fn from(secret_ref: &SecretRef) -> Self {
        match secret_ref {
            SecretRef::Env(_) => Self::Env,
            SecretRef::File(_) => Self::File,
            SecretRef::OAuth { .. } => Self::OAuth,
            SecretRef::Literal(_) => Self::Literal,
        }
    }
}

/// The one string an operator writes as a provider's `credential`: a
/// [`SecretRef`], an AWS credential source, or the reserved `forwarded`.
/// Parse-only: resolving the AWS forms is the caller's job, so no
/// [`crate::SecretStore`] ever sees them.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CredentialRef {
    /// `env://`, `file://` or `oauth://<vendor>[#label]`.
    Secret(SecretRef),
    /// `aws://profile/<name>`: a named profile from the shared AWS config.
    AwsProfile(String),
    /// `aws://chain`: the AWS SDK default credential chain.
    AwsChain,
    /// `forwarded`: the client's own credential is passed through.
    Forwarded,
}

const AWS_PREFIX: &str = "aws://";
const AWS_PROFILE_PREFIX: &str = "aws://profile/";
const AWS_CHAIN: &str = "aws://chain";
const FORWARDED: &str = "forwarded";

impl CredentialRef {
    /// Every value [`Self::scheme_label`] can return.
    pub const SCHEME_LABELS: &'static [&'static str] = &[
        "env",
        "file",
        "oauth",
        "literal",
        "aws-profile",
        "aws-chain",
        "forwarded",
    ];

    /// Parse a `credential` string. The `aws://` forms and the exact word
    /// `forwarded` are matched first; anything else goes through
    /// [`SecretRef::parse`], so `literal:` stays refused. Errors never
    /// echo the input.
    pub fn parse(uri: &str) -> Result<Self> {
        if uri == FORWARDED {
            return Ok(Self::Forwarded);
        }
        if uri == AWS_CHAIN {
            return Ok(Self::AwsChain);
        }
        if let Some(name) = uri.strip_prefix(AWS_PROFILE_PREFIX) {
            if name.is_empty() || name.contains('/') {
                return Err(Error::Auth(
                    "aws://profile/ credential needs exactly one profile name segment".into(),
                ));
            }
            return Ok(Self::AwsProfile(name.to_string()));
        }
        if uri.starts_with(AWS_PREFIX) {
            return Err(Error::Auth(
                "aws:// credential must be aws://profile/<name> or aws://chain".into(),
            ));
        }
        if SecretScheme::classify(uri).is_none() {
            return Err(Error::Auth(
                "unrecognized credential (expected env://, file://, oauth://, \
                 aws://profile/<name>, aws://chain, or forwarded)"
                    .into(),
            ));
        }
        SecretRef::parse(uri).map(Self::Secret)
    }

    /// The closed-vocabulary label for this credential's scheme, one of
    /// [`Self::SCHEME_LABELS`]. Never carries a byte of the ref body.
    #[must_use]
    pub fn scheme_label(&self) -> &'static str {
        match self {
            Self::Secret(secret_ref) => SecretScheme::from(secret_ref).as_token(),
            Self::AwsProfile(_) => "aws-profile",
            Self::AwsChain => "aws-chain",
            Self::Forwarded => "forwarded",
        }
    }
}

impl fmt::Display for CredentialRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Secret(secret_ref) => fmt::Display::fmt(secret_ref, f),
            Self::AwsProfile(name) => write!(f, "{AWS_PROFILE_PREFIX}{name}"),
            Self::AwsChain => f.write_str(AWS_CHAIN),
            Self::Forwarded => f.write_str(FORWARDED),
        }
    }
}

/// The rejection error for a `literal:` secret ref, shared by parse and by
/// resolve so both boundaries speak with one voice. Names the safe
/// key-setting paths and NEVER echoes the key value.
pub fn literal_rejected() -> Error {
    Error::Auth(
        "literal: secret refs are not accepted -- an inline key lands on argv \
         (visible in `ps` and shell history) and is persisted in plaintext in \
         config. Set the key a safe way instead: pipe it with `--api-key-stdin`, \
         enter it at the hidden interactive prompt, or reference an environment \
         variable with `env://VAR`."
            .into(),
    )
}

impl fmt::Debug for SecretRef {
    /// Hand-rolled to redact the `Literal(_)` arm. The other arms are
    /// pointers (the secret is what they reference, not the URI), so
    /// they keep the derived-style `Variant(field)` shape. The
    /// `Literal` arm delegates to `Display`, which already redacts
    /// to `literal:[REDACTED]`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Env(v) => f
                .debug_tuple("Env")
                .field(&env_name_for_display(v))
                .finish(),
            Self::File(p) => f.debug_tuple("File").field(p).finish(),
            Self::OAuth { provider, label } => f
                .debug_struct("OAuth")
                .field("provider", provider)
                .field("label", label)
                .finish(),
            Self::Literal(_) => write!(f, "{self}"),
        }
    }
}

impl fmt::Display for SecretRef {
    /// Renders a SecretRef without revealing the underlying secret
    /// value. The `env://`, `file://`, and `oauth://` arms are pointers
    /// (the referenced material is the secret, not the URI), so they
    /// round-trip, except an `env://` value that is not a variable name,
    /// which prints per [`env_name_for_display`]. The `literal:` arm IS the secret material
    /// in-line, so we redact it here -- any caller that `format!`s
    /// or logs a SecretRef would otherwise leak the inline value.
    /// Resolution still happens normally via `SecretStore::get`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Env(var) => write!(f, "env://{}", env_name_for_display(var)),
            Self::File(path) => write!(f, "file://{}", path.display()),
            Self::Literal(val) if val.is_empty() => write!(f, "literal:"),
            Self::Literal(_) => write!(f, "literal:[REDACTED]"),
            Self::OAuth {
                provider,
                label: Some(label),
            } => write!(f, "oauth://{provider}#{label}"),
            Self::OAuth {
                provider,
                label: None,
            } => write!(f, "oauth://{provider}"),
        }
    }
}

#[cfg(test)]
#[path = "credential_ref_tests.rs"]
mod credential_ref_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_oauth_provider() {
        let sr = SecretRef::parse("oauth://anthropic").unwrap();
        assert_eq!(
            sr,
            SecretRef::OAuth {
                provider: "anthropic".into(),
                label: None,
            }
        );
    }

    #[test]
    fn parses_oauth_codex() {
        let sr = SecretRef::parse("oauth://codex").unwrap();
        assert_eq!(
            sr,
            SecretRef::OAuth {
                provider: "codex".into(),
                label: None,
            }
        );
    }

    #[test]
    fn rejects_oauth_empty_provider() {
        let err = SecretRef::parse("oauth://").unwrap_err();
        assert!(err.to_string().contains("missing provider"));
    }

    #[test]
    fn parses_oauth_unknown_provider_at_parse_time() {
        // Parse accepts unknown provider names; OAuthStore rejects them
        // at use-time with a more helpful "known providers: ..." error.
        let sr = SecretRef::parse("oauth://made-up").unwrap();
        assert_eq!(
            sr,
            SecretRef::OAuth {
                provider: "made-up".into(),
                label: None,
            }
        );
    }

    #[test]
    fn display_oauth_round_trips() {
        let sr = SecretRef::OAuth {
            provider: "anthropic".into(),
            label: None,
        };
        assert_eq!(format!("{sr}"), "oauth://anthropic");
        let parsed = SecretRef::parse(&format!("{sr}")).unwrap();
        assert_eq!(parsed, sr);
    }

    #[test]
    fn parses_oauth_provider_with_label() {
        // Arrange / Act
        let sr = SecretRef::parse("oauth://anthropic#seat-b").unwrap();

        // Assert
        assert_eq!(
            sr,
            SecretRef::OAuth {
                provider: "anthropic".into(),
                label: Some("seat-b".into()),
            }
        );
    }

    #[test]
    fn parses_bare_oauth_provider_has_no_label() {
        // Arrange / Act
        let sr = SecretRef::parse("oauth://anthropic").unwrap();

        // Assert
        assert_eq!(
            sr,
            SecretRef::OAuth {
                provider: "anthropic".into(),
                label: None,
            }
        );
    }

    #[test]
    fn display_labeled_oauth_round_trips() {
        // Arrange
        let labeled = SecretRef::OAuth {
            provider: "anthropic".into(),
            label: Some("seat-b".into()),
        };
        let unlabeled = SecretRef::OAuth {
            provider: "anthropic".into(),
            label: None,
        };

        // Act / Assert
        assert_eq!(labeled.to_string(), "oauth://anthropic#seat-b");
        assert_eq!(SecretRef::parse(&labeled.to_string()).unwrap(), labeled);
        assert_eq!(unlabeled.to_string(), "oauth://anthropic");
        assert_eq!(SecretRef::parse(&unlabeled.to_string()).unwrap(), unlabeled);
    }

    #[test]
    fn rejects_empty_label() {
        // Arrange / Act
        let err = SecretRef::parse("oauth://anthropic#").unwrap_err();

        // Assert
        let msg = err.to_string();
        assert!(
            msg.contains("label") && msg.contains("empty"),
            "error must name the empty label: {msg}"
        );
    }

    #[test]
    fn rejects_empty_provider_with_label() {
        // Arrange / Act
        let err = SecretRef::parse("oauth://#seat-b").unwrap_err();

        // Assert
        assert!(
            err.to_string().contains("missing provider"),
            "error must name the missing provider: {err}"
        );
    }

    #[test]
    fn literal_debug_does_not_contain_secret() {
        let s = SecretRef::Literal("hunter2".into());
        let dbg = format!("{s:?}");
        assert!(
            !dbg.contains("hunter2"),
            "Debug must not leak secret: {dbg}"
        );
        assert!(
            dbg.contains("[REDACTED]"),
            "Debug must show redacted marker: {dbg}"
        );
    }

    #[test]
    fn rejects_literal_naming_safe_paths() {
        // A `literal:` ref is rejected at parse. The error must name the
        // safe key-setting paths and must NOT echo the key value.
        let err = SecretRef::parse("literal:hunter2").unwrap_err();
        let msg = err.to_string();
        assert!(
            !msg.contains("hunter2"),
            "rejection must not echo the key value: {msg}"
        );
        assert!(
            msg.contains("--api-key-stdin") && msg.contains("prompt") && msg.contains("env://"),
            "rejection must name --api-key-stdin, the hidden prompt, and env://: {msg}"
        );
    }

    #[test]
    fn rejects_empty_literal_too() {
        // Even an empty `literal:` is rejected with the same steer, never
        // an "empty value" acceptance path.
        let err = SecretRef::parse("literal:").unwrap_err();
        assert!(
            err.to_string().contains("--api-key-stdin"),
            "empty literal must be rejected with the safe-path steer: {err}"
        );
    }

    #[test]
    fn unknown_scheme_error_lists_oauth() {
        let err = SecretRef::parse("vault://secret").unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("oauth://"),
            "error message must mention oauth: {msg}"
        );
    }

    #[test]
    fn bare_value_error_does_not_leak_secret() {
        // A bare, unprefixed value is itself secret material. The
        // unrecognized-scheme error must not echo it -- it reaches
        // operator-facing stdout via `config check`. Uses an obvious
        // fake value, never a real key.
        let fake = "test-unprefixed-secret-not-real";
        let err = SecretRef::parse(fake).unwrap_err();
        let msg = err.to_string();
        assert!(
            !msg.contains("unprefixed-secret"),
            "error must not leak secret material: {msg}"
        );
        assert!(
            !msg.contains(fake),
            "error must not echo the raw value: {msg}"
        );
        assert!(
            msg.contains("oauth://"),
            "error should still list expected schemes: {msg}"
        );
    }

    #[test]
    fn scheme_shaped_prefix_of_unknown_ref_is_not_echoed() {
        let err = SecretRef::parse("AKIAEXAMPLE:wJalrXUtnFEMI").unwrap_err();
        let msg = err.to_string();
        assert!(!msg.contains("AKIAEXAMPLE"), "prefix echoed: {msg}");
        assert!(!msg.contains("wJalr"), "body echoed: {msg}");
        assert!(
            msg.contains("oauth://"),
            "error should still list expected schemes: {msg}"
        );
    }

    #[test]
    fn secret_scheme_classifies_each_allowlisted_prefix_and_nothing_else() {
        for (uri, expected) in [
            ("env://VAR", Some(SecretScheme::Env)),
            ("file:///abs/key", Some(SecretScheme::File)),
            ("oauth://anthropic#seat-a", Some(SecretScheme::OAuth)),
            ("literal:value", Some(SecretScheme::Literal)),
            ("ENV://X", None),
            ("env:VAR", None),
            ("vault://secret", None),
            ("test-unprefixed-value-not-real", None),
            ("", None),
        ] {
            assert_eq!(SecretScheme::classify(uri), expected, "classify({uri:?})");
        }
    }

    #[test]
    fn secret_scheme_spells_prefix_and_token() {
        let spellings: Vec<_> = SecretScheme::ALL
            .iter()
            .map(|s| (s.as_prefix(), s.as_token()))
            .collect();
        assert_eq!(
            spellings,
            [
                ("env://", "env"),
                ("file://", "file"),
                ("oauth://", "oauth"),
                ("literal:", "literal"),
            ]
        );
    }

    /// A value built at runtime that is not an environment variable name.
    fn planted_non_name() -> String {
        format!("fake-not-a-name-{}", "SENTINEL0000")
    }

    #[test]
    fn env_name_for_display_shows_a_name_and_withholds_anything_else() {
        let planted = planted_non_name();
        let withheld = NOT_AN_ENV_NAME_SHOWN;
        let rows: [(&str, &str, &str); 9] = [
            (
                "upper name",
                "ROUTECTL_TEST_CONFORMING_NAME",
                "ROUTECTL_TEST_CONFORMING_NAME",
            ),
            (
                "lower name",
                "routectl_test_lowercase_name",
                "routectl_test_lowercase_name",
            ),
            ("leading underscore", "_K1", "_K1"),
            ("planted value", &planted, withheld),
            ("leading digit", "1KEY", withheld),
            ("space", "MY KEY", withheld),
            ("non-ascii", "CL\u{c9}", withheld),
            ("control char", "K\u{1b}[31m", withheld),
            ("empty", "", withheld),
        ];
        for (row, var, expected) in rows {
            assert_eq!(env_name_for_display(var), expected, "row `{row}`");
        }
    }

    #[test]
    fn secret_uri_for_display_rewrites_only_a_non_name_env_reference() {
        let planted = planted_non_name();
        let env_planted = format!("env://{planted}");
        let withheld = format!("env://{NOT_AN_ENV_NAME_SHOWN}");
        let rows: [(&str, &str, &str); 5] = [
            (
                "env name",
                "env://ROUTECTL_TEST_CONFORMING_NAME",
                "env://ROUTECTL_TEST_CONFORMING_NAME",
            ),
            (
                "env lowercase",
                "env://routectl_test_lowercase_name",
                "env://routectl_test_lowercase_name",
            ),
            ("env non-name", &env_planted, &withheld),
            ("file path", "file:///abs/key", "file:///abs/key"),
            ("oauth", "oauth://anthropic#a", "oauth://anthropic#a"),
        ];
        for (row, uri, expected) in rows {
            assert_eq!(secret_uri_for_display(uri), expected, "row `{row}`");
        }
    }

    #[test]
    fn env_ref_display_and_debug_never_carry_a_non_name() {
        let planted = planted_non_name();
        let sr = SecretRef::parse(&format!("env://{planted}")).expect("a non-name still parses");

        let shown = [sr.to_string(), format!("{sr:?}")];

        assert_eq!(sr, SecretRef::Env(planted.clone()), "parse keeps the value");
        for text in shown {
            assert!(!text.contains(&planted), "{text}");
            assert!(text.contains(NOT_AN_ENV_NAME), "{text}");
        }
    }

    #[test]
    fn env_ref_display_and_debug_show_a_name() {
        for name in [
            "ROUTECTL_TEST_CONFORMING_NAME",
            "routectl_test_lowercase_name",
        ] {
            let sr = SecretRef::Env(name.into());

            let shown = [sr.to_string(), format!("{sr:?}")];

            assert_eq!(shown[0], format!("env://{name}"));
            assert!(shown[1].contains(name), "{}", shown[1]);
        }
    }

    #[test]
    fn secret_scheme_from_secret_ref_covers_every_variant() {
        for (secret_ref, expected) in [
            (SecretRef::Env("VAR".into()), SecretScheme::Env),
            (SecretRef::File("/abs/key".into()), SecretScheme::File),
            (
                SecretRef::OAuth {
                    provider: "anthropic".into(),
                    label: Some("seat-a".into()),
                },
                SecretScheme::OAuth,
            ),
            (SecretRef::Literal("value".into()), SecretScheme::Literal),
        ] {
            assert_eq!(SecretScheme::from(&secret_ref), expected, "{secret_ref:?}");
        }
    }
}
