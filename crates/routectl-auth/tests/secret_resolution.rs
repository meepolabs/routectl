use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use routectl_auth::{MemoryStore, SecretRef, SecretRefProblem, SecretStore};
use routectl_testkit::{CapturedEvent, block_on_with_capture};
use tempfile::NamedTempFile;

// Note on env-mutating tests below: each test uses a UNIQUE
// `ROUTECTL_TEST_*` key name so no two tests race on the same
// value. The libc `setenv` / `unsetenv` functions are not
// thread-safe at the C level (Rust 1.81 marked the wrappers
// `unsafe` for this reason), but as long as the keys are
// disjoint AND no other code in this process reads/writes the
// same keys, the parallel test runner is safe in practice.
// Adding a `Mutex<()>` here ran into a `clippy::await_holding_lock`
// warning because the surrounding tests are async; dropping the
// guard before `.await` reintroduces the race window. The
// `unique-key` invariant is what makes the current tests correct.
// If a future test needs to share a key, switch to
// `#[serial_test::serial]` + dropping `tokio::test`.

// --- SecretRef::parse ---

#[test]
fn parse_env_valid() {
    let r = SecretRef::parse("env://MY_VAR").unwrap();
    assert_eq!(r, SecretRef::Env("MY_VAR".into()));
}

#[test]
fn parse_env_empty_var_is_error() {
    let err = SecretRef::parse("env://").unwrap_err();
    assert!(err.to_string().contains("missing variable name"));
}

#[test]
fn parse_file_valid_absolute_path() {
    let r = SecretRef::parse("file:///etc/secrets/openrouter").unwrap();
    assert_eq!(r, SecretRef::File("/etc/secrets/openrouter".into()));
}

#[test]
fn parse_file_empty_path_is_error() {
    let err = SecretRef::parse("file://").unwrap_err();
    assert!(err.to_string().contains("missing path"));
}

#[test]
fn parse_file_relative_path_is_error() {
    let err = SecretRef::parse("file://relative/key").unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("absolute"), "got: {msg}");
    assert!(msg.contains("file:///abs/path"), "got: {msg}");
}

#[test]
fn parse_file_dot_relative_path_is_error() {
    let err = SecretRef::parse("file://./key").unwrap_err();
    assert!(err.to_string().contains("absolute"));
}

#[test]
fn parse_literal_is_rejected_with_safe_path_steer() {
    // `literal:` is rejected at parse: it is the one scheme that puts the
    // plaintext key on argv and persists it inline in config. The error
    // must steer to the safe paths and must not echo the key value.
    let err = SecretRef::parse("literal:hello-world").unwrap_err();
    let msg = err.to_string();
    assert!(
        !msg.contains("hello-world"),
        "rejection must not echo the key value: {msg}"
    );
    assert!(
        msg.contains("--api-key-stdin") && msg.contains("prompt") && msg.contains("env://"),
        "rejection must name the safe paths: {msg}"
    );
}

#[test]
fn parse_literal_empty_value_is_rejected() {
    // An empty `literal:` is rejected too -- same steer, no separate
    // "empty value" acceptance path.
    let err = SecretRef::parse("literal:").unwrap_err();
    assert!(
        err.to_string().contains("--api-key-stdin"),
        "empty literal must be rejected with the safe-path steer: {err}"
    );
}

#[test]
fn parse_unknown_scheme_is_error() {
    let err = SecretRef::parse("http://example.com").unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("unrecognized secret URI scheme"));
    assert!(
        msg.contains("env://"),
        "error should hint at env:// : {msg}"
    );
    assert!(
        msg.contains("file://"),
        "error should hint at file:// : {msg}"
    );
}

// --- Display for SecretRef ---

#[test]
fn display_env() {
    assert_eq!(SecretRef::Env("FOO".into()).to_string(), "env://FOO");
}

#[test]
fn display_file() {
    assert_eq!(
        SecretRef::File("/tmp/key".into()).to_string(),
        "file:///tmp/key"
    );
}

#[test]
fn display_literal_redacts_value() {
    // SecretRef::Literal is the secret material in-line; Display
    // must NOT echo the value. Any caller that `format!`s a
    // SecretRef would otherwise leak the literal payload into
    // logs / shell history / CI output.
    assert_eq!(
        SecretRef::Literal("hunter2".into()).to_string(),
        "literal:[REDACTED]"
    );
}

#[test]
fn display_literal_empty_distinguishable() {
    // An empty literal stays distinguishable from a redacted one
    // so operators can spot a placeholder (literal:) vs a real
    // secret in error/check output without guessing.
    assert_eq!(SecretRef::Literal(String::new()).to_string(), "literal:");
}

// --- MemoryStore: env path ---

#[tokio::test]
async fn env_get_resolves_via_process_env() {
    // TODO: Audit that the environment access only happens in single-threaded code.
    unsafe { std::env::set_var("ROUTECTL_TEST_VAR_RESOLVE", "env-value") };
    let store = MemoryStore::new();
    let r = SecretRef::Env("ROUTECTL_TEST_VAR_RESOLVE".into());
    let got = store.get(&r).await.unwrap();
    assert_eq!(got, "env-value");
    // TODO: Audit that the environment access only happens in single-threaded code.
    unsafe { std::env::remove_var("ROUTECTL_TEST_VAR_RESOLVE") };
}

#[tokio::test]
async fn env_get_missing_is_error() {
    // TODO: Audit that the environment access only happens in single-threaded code.
    unsafe { std::env::remove_var("ROUTECTL_TEST_VAR_MISSING") };
    let store = MemoryStore::new();
    let r = SecretRef::Env("ROUTECTL_TEST_VAR_MISSING".into());
    let err = store.get(&r).await.unwrap_err();
    assert!(err.to_string().contains("not set"));
}

/// A value built at runtime that is not an environment variable name.
fn planted_non_name() -> String {
    format!("fake-not-a-name-{}", "SENTINEL0000")
}

/// Resolve `env://<var>` (never set) and return the error text plus every
/// captured log line.
async fn unresolved_env_output(var: &str) -> (String, Vec<String>) {
    let store = MemoryStore::new();
    let r = SecretRef::Env(var.to_string());
    let (result, lines) = routectl_testkit::capture_lines(store.get(&r)).await;
    (result.unwrap_err().to_string(), lines)
}

#[tokio::test]
async fn env_get_failure_never_prints_or_logs_a_non_name() {
    let planted = planted_non_name();

    let (msg, lines) = unresolved_env_output(&planted).await;

    let warn = lines
        .iter()
        .find(|l| l.contains("secret resolution failed"))
        .unwrap_or_else(|| panic!("no WARN line captured: {lines:?}"));
    assert!(!msg.contains(&planted), "error echoes the value: {msg}");
    assert!(msg.contains(routectl_auth::NOT_AN_ENV_NAME), "{msg}");
    assert!(
        lines.iter().all(|l| !l.contains(&planted)),
        "log echoes the value: {lines:?}"
    );
    assert!(warn.contains(routectl_auth::NOT_AN_ENV_NAME), "{warn}");
}

#[tokio::test]
async fn env_get_failure_names_a_conforming_variable() {
    for name in [
        "ROUTECTL_TEST_CONFORMING_NAME_UNSET",
        "routectl_test_lowercase_name_unset",
    ] {
        let (msg, lines) = unresolved_env_output(name).await;

        let warn = lines
            .iter()
            .find(|l| l.contains("secret resolution failed"))
            .unwrap_or_else(|| panic!("{name}: no WARN line captured: {lines:?}"));
        assert!(msg.contains(name) && msg.contains("not set"), "{msg}");
        assert!(warn.contains(name), "{warn}");
        assert!(!msg.contains(routectl_auth::NOT_AN_ENV_NAME), "{msg}");
    }
}

// --- MemoryStore: literal path is refused ---

#[tokio::test]
async fn literal_get_is_rejected() {
    // Defense in depth: even a programmatically-constructed
    // `SecretRef::Literal` (parse can never produce one) is refused at
    // resolve, with the same safe-path steer and no value echo.
    let store = MemoryStore::new();
    let r = SecretRef::Literal("my-secret".into());
    let err = store.get(&r).await.unwrap_err();
    let msg = err.to_string();
    assert!(
        !msg.contains("my-secret"),
        "rejection must not echo the key value: {msg}"
    );
    assert!(
        msg.contains("--api-key-stdin") && msg.contains("env://"),
        "rejection must name the safe paths: {msg}"
    );
}

#[tokio::test]
async fn literal_empty_is_rejected() {
    let store = MemoryStore::new();
    let r = SecretRef::Literal(String::new());
    let err = store.get(&r).await.unwrap_err();
    assert!(
        err.to_string().contains("--api-key-stdin"),
        "empty literal must be refused at resolve: {err}"
    );
}

// --- MemoryStore: file path ---
//
// File-permission enforcement is Unix-only (POSIX mode bits via
// PermissionsExt); the tests below that depend on it are gated with
// `#[cfg(unix)]` so the suite still compiles + runs cleanly on
// Windows.

#[cfg(unix)]
fn write_secret_file(contents: &str, mode: u32) -> NamedTempFile {
    let mut f = NamedTempFile::new().expect("tempfile");
    f.write_all(contents.as_bytes()).expect("write");
    let mut perms = f.as_file().metadata().expect("meta").permissions();
    perms.set_mode(mode);
    f.as_file().set_permissions(perms).expect("chmod");
    f
}

#[cfg(not(unix))]
fn write_secret_file(contents: &str, _mode: u32) -> NamedTempFile {
    let mut f = NamedTempFile::new().expect("tempfile");
    f.write_all(contents.as_bytes()).expect("write");
    f
}

#[tokio::test]
async fn file_get_returns_trimmed_contents() {
    let file = write_secret_file("sk-abc-12345\n", 0o600);
    let store = MemoryStore::new();
    let r = SecretRef::File(file.path().to_path_buf());
    let got = store.get(&r).await.unwrap();
    assert_eq!(got, "sk-abc-12345");
}

#[tokio::test]
async fn file_get_handles_no_trailing_newline() {
    let file = write_secret_file("sk-no-newline", 0o400);
    let store = MemoryStore::new();
    let r = SecretRef::File(file.path().to_path_buf());
    assert_eq!(store.get(&r).await.unwrap(), "sk-no-newline");
}

#[tokio::test]
async fn file_get_oversized_is_refused() {
    // 1 MiB + 1 byte. Real secrets are bytes-to-kilobytes; a misconfigured
    // path (e.g. /var/log/syslog) must not drive the loader toward OOM.
    let oversized = "a".repeat((1 << 20) + 1);
    let file = write_secret_file(&oversized, 0o600);
    let store = MemoryStore::new();
    let r = SecretRef::File(file.path().to_path_buf());
    let err = store.get(&r).await.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("refusing to load"), "got: {msg}");
    assert!(msg.contains("cap is"), "got: {msg}");
}

#[tokio::test]
async fn file_get_at_cap_size_succeeds() {
    // Exactly 1 MiB must succeed. Boundary check on the cap.
    let at_cap = "b".repeat(1 << 20);
    let file = write_secret_file(&at_cap, 0o600);
    let store = MemoryStore::new();
    let r = SecretRef::File(file.path().to_path_buf());
    let got = store.get(&r).await.unwrap();
    assert_eq!(got.len(), 1 << 20);
}

#[tokio::test]
async fn file_get_missing_is_error() {
    let store = MemoryStore::new();
    let r = SecretRef::File("/nonexistent/path/to/key".into());
    let err = store.get(&r).await.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("failed to open secret file"), "got: {msg}");
}

#[cfg(unix)]
#[tokio::test]
async fn file_get_world_readable_is_refused() {
    let file = write_secret_file("leaky-secret", 0o644);
    let store = MemoryStore::new();
    let r = SecretRef::File(file.path().to_path_buf());
    let err = store.get(&r).await.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("permissions"), "got: {msg}");
    assert!(msg.contains("chmod 600 or 400"), "got: {msg}");
}

#[cfg(unix)]
#[tokio::test]
async fn file_get_group_readable_is_refused() {
    let file = write_secret_file("leaky-group-secret", 0o640);
    let store = MemoryStore::new();
    let r = SecretRef::File(file.path().to_path_buf());
    let err = store.get(&r).await.unwrap_err();
    assert!(err.to_string().contains("permissions"));
}

#[tokio::test]
async fn file_get_relative_path_is_refused() {
    // Defense in depth: parse() rejects relative `file://` URIs, but
    // the SecretRef::File variant is publicly constructible. Calling
    // `read_secret_file` with a relative path must still refuse it
    // rather than resolving against process CWD.
    let store = MemoryStore::new();
    let r = SecretRef::File("relative/path/to/key".into());
    let err = store.get(&r).await.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("absolute"), "got: {msg}");
}

#[tokio::test]
async fn file_get_dot_relative_path_is_refused() {
    let store = MemoryStore::new();
    let r = SecretRef::File("./key".into());
    let err = store.get(&r).await.unwrap_err();
    assert!(err.to_string().contains("absolute"));
}

#[tokio::test]
async fn file_get_directory_path_is_refused() {
    // A path pointing at a directory must be refused as "not a
    // regular file" (catches symlink-to-directory swaps).
    let dir = tempfile::tempdir().expect("tempdir");
    let store = MemoryStore::new();
    let r = SecretRef::File(dir.path().to_path_buf());
    let err = store.get(&r).await.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("not a regular file"), "got: {msg}");
}

// --- MemoryStore: set/delete are read-only ---

#[tokio::test]
async fn set_is_read_only_error() {
    let store = MemoryStore::new();
    let r = SecretRef::Env("ANY".into());
    let err = store.set(&r, "v").await.unwrap_err();
    assert!(err.to_string().contains("read-only"));
}

#[tokio::test]
async fn delete_is_read_only_error() {
    let store = MemoryStore::new();
    let r = SecretRef::Literal("x".into());
    let err = store.delete(&r).await.unwrap_err();
    assert!(err.to_string().contains("read-only"));
}

// --- MemoryStore: oauth:// refs are explicitly refused ---

#[tokio::test]
async fn memory_store_get_rejects_oauth_with_composite_hint() {
    // Out-of-band callers that wire only a MemoryStore (tests,
    // downstream embedders) MUST get a loud error when an oauth://
    // reference reaches it -- not a silent miss. The error must point
    // them at CompositeStore so the fix is discoverable.
    let store = MemoryStore::new();
    let r = SecretRef::OAuth {
        provider: "anthropic".into(),
        label: None,
    };
    let err = store.get(&r).await.unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("CompositeStore") || msg.contains("OAuthStore"),
        "expected CompositeStore/OAuthStore guidance, got: {msg}"
    );
    assert!(
        msg.contains("anthropic"),
        "provider name should appear in the error: {msg}"
    );
}

// --- OAuthStore: oauth://codex end-to-end resolution ---
//
// Mirrors `routectl_auth::oauth::store::tests::get_returns_token_when_fresh`
// (which exercises the same path for `anthropic` via the in-crate
// `cfg(test)` refresh-flow seam) at the public crate surface for the
// codex provider: seed credentials.json on disk, open `OAuthStore`
// through the public constructor, resolve `oauth://codex` via the
// `SecretStore` trait, and assert the seeded access token comes back
// via the production `providers::lookup` registry. Expiry is set 1h
// in the future so no refresh POST fires -- the test never touches
// the network.

#[cfg(feature = "oauth")]
fn seed_credentials_file(
    path: &std::path::Path,
    provider: &str,
    access_token: &str,
    expires_at_unix: u64,
) {
    use std::time::{SystemTime, UNIX_EPOCH};
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let creds = serde_json::json!({
        "schema_version": 1,
        "providers": {
            provider: {
                "access_token": access_token,
                "refresh_token": format!("seeded-refresh-{provider}"),
                "token_type": "Bearer",
                "expires_at_unix": expires_at_unix,
                "scopes": ["openid", "offline_access"],
                "account": {
                    "email": "dev@example.com",
                    "account_id": format!("acct-{provider}")
                },
                "obtained_at_unix": now
            }
        }
    });
    std::fs::create_dir_all(path.parent().unwrap()).expect("mkdir creds parent");
    std::fs::write(
        path,
        serde_json::to_vec_pretty(&creds).expect("serialize creds"),
    )
    .expect("write creds");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).expect("chmod 0600");
    }
}

#[cfg(feature = "oauth")]
fn unix_now_secs() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

#[cfg(feature = "oauth")]
#[tokio::test]
async fn oauth_store_resolves_oauth_codex_to_seeded_access_token() {
    use routectl_auth::OAuthStore;

    // Arrange: seed credentials.json with a future-expiry codex record.
    // The 1h-future expiry skips the near-expiry branch so the
    // resolution path stays in-memory (no network).
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("credentials.json");
    seed_credentials_file(
        &path,
        "codex",
        "codex-seeded-jwt-token",
        unix_now_secs() + 3600,
    );
    let store = OAuthStore::open(&path).await.expect("open store");

    // Act: ask for oauth://codex through the public SecretStore trait.
    let token = store
        .get(&SecretRef::OAuth {
            provider: "codex".into(),
            label: None,
        })
        .await
        .expect("resolve oauth://codex");

    // Assert: the on-disk access token is returned verbatim. A
    // regression that forgets to register codex in `providers::lookup`,
    // routes oauth:// to the wrong arm, or short-circuits the read
    // would all surface here.
    assert_eq!(token, "codex-seeded-jwt-token");
}

#[cfg(feature = "oauth")]
#[tokio::test]
async fn oauth_store_codex_account_id_is_readable_from_seeded_record() {
    use routectl_auth::OAuthStore;
    use routectl_auth::SecretStore as _;

    // Arrange: same seed shape, but the assertion is against the
    // openai-responses factory's read path -- `account_id()` returns
    // the stable chatgpt account id without exposing the access token.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("credentials.json");
    seed_credentials_file(&path, "codex", "codex-jwt-2", unix_now_secs() + 3600);
    let store = OAuthStore::open(&path).await.expect("open store");

    // Act
    let acct = store
        .account_id(&SecretRef::OAuth {
            provider: "codex".into(),
            label: None,
        })
        .await
        .expect("read codex account_id");

    // Assert: the seeded "acct-codex" string round-trips through the
    // SecretStore::account_id surface that the openai-responses
    // factory reads at build time.
    assert_eq!(acct.as_deref(), Some("acct-codex"));
}

#[cfg(feature = "oauth")]
#[tokio::test]
async fn oauth_store_returns_unknown_provider_error_for_typo_codex_id() {
    use routectl_auth::OAuthStore;

    // Arrange: an empty store with no credentials -- the provider
    // typo must be caught at the registry-lookup step regardless of
    // disk state.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("credentials.json");
    let store = OAuthStore::open(&path).await.expect("open store");

    // Act
    let err = store
        .get(&SecretRef::OAuth {
            provider: "codeex-typo".into(),
            label: None,
        })
        .await
        .expect_err("unknown oauth provider must error");

    // Assert: the registry's "unknown oauth provider" message must
    // surface, not a NotLoggedIn miss. The provider name is included
    // so an operator can map the error to the misconfigured TOML.
    let msg = err.to_string();
    assert!(
        msg.contains("unknown oauth provider"),
        "expected unknown-provider message: {msg}"
    );
    assert!(
        msg.contains("codeex-typo"),
        "expected provider name in error: {msg}"
    );
}

// --- MemoryStore::validate: the same rules as get, no value, no log ---

/// A variable cargo sets for every test process it runs, so the valid
/// `env://` row needs no change to this process's environment.
const SET_BY_CARGO: &str = "CARGO_PKG_NAME";
const UNSET_VAR: &str = "ROUTECTL_TEST_VALIDATE_CANARY_UNSET";
const LITERAL_VALUE: &str = "validate-literal-canary";

fn secret_file_ref(dir: &std::path::Path, name: &str, contents: &[u8], mode: u32) -> SecretRef {
    let path = dir.join(name);
    std::fs::write(&path, contents).expect("write secret file");
    #[cfg(unix)]
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    #[cfg(not(unix))]
    let _ = mode;
    SecretRef::File(path)
}

/// The text that would name a reference's source: the variable, the path,
/// the literal value or the provider.
fn source_text(r: &SecretRef) -> String {
    match r {
        SecretRef::Env(var) => var.clone(),
        SecretRef::File(path) => path.display().to_string(),
        SecretRef::Literal(value) => value.clone(),
        SecretRef::OAuth { provider, .. } => provider.clone(),
        other => panic!("no source text for {other:?}"),
    }
}

/// (row, reference, what validate returns, whether get logs a warning)
type ValidateRow = (&'static str, SecretRef, Result<(), SecretRefProblem>, bool);

fn validate_rows(dir: &std::path::Path) -> Vec<ValidateRow> {
    use SecretRefProblem::{Empty, Unresolved};
    let file = |name: &str, contents: &[u8], mode: u32| secret_file_ref(dir, name, contents, mode);
    vec![
        (
            "valid env",
            SecretRef::Env(SET_BY_CARGO.into()),
            Ok(()),
            false,
        ),
        (
            "valid file 0600",
            file("ok600", b"tok\n", 0o600),
            Ok(()),
            false,
        ),
        (
            "valid file 0400",
            file("ok400", b"tok", 0o400),
            Ok(()),
            false,
        ),
        (
            "file at the size cap",
            file("cap", &vec![b'c'; 1 << 20], 0o600),
            Ok(()),
            false,
        ),
        (
            "unset env",
            SecretRef::Env(UNSET_VAR.into()),
            Err(Unresolved),
            true,
        ),
        ("empty file", file("empty", b"", 0o600), Err(Empty), false),
        (
            "blank file",
            file("blank", b" \t\n", 0o600),
            Err(Empty),
            false,
        ),
        (
            "unicode blank file",
            file("nbsp", "\u{00a0}\u{3000}\n".as_bytes(), 0o600),
            Err(Empty),
            false,
        ),
        (
            "missing file",
            SecretRef::File(dir.join("absent-validate-canary")),
            Err(Unresolved),
            true,
        ),
        (
            "directory",
            SecretRef::File(dir.to_path_buf()),
            Err(Unresolved),
            true,
        ),
        (
            "relative path",
            SecretRef::File("relative/validate-canary".into()),
            Err(Unresolved),
            true,
        ),
        (
            "over the size cap",
            file("big", &vec![b'b'; (1 << 20) + 1], 0o600),
            Err(Unresolved),
            false,
        ),
        (
            "not utf8",
            file("binary", &[0xff, 0xfe, 0x41], 0o600),
            Err(Unresolved),
            true,
        ),
        (
            "literal",
            SecretRef::Literal(LITERAL_VALUE.into()),
            Err(Unresolved),
            false,
        ),
        (
            "oauth",
            SecretRef::OAuth {
                provider: "anthropic".into(),
                label: None,
            },
            Err(Unresolved),
            true,
        ),
        #[cfg(unix)]
        (
            "world-readable file",
            file("world", b"tok", 0o644),
            Err(Unresolved),
            true,
        ),
        #[cfg(unix)]
        (
            "group-readable file",
            file("group", b"tok", 0o640),
            Err(Unresolved),
            true,
        ),
    ]
}

fn validate_captured(r: &SecretRef) -> (Result<(), SecretRefProblem>, Vec<CapturedEvent>) {
    block_on_with_capture(MemoryStore::new().validate(r))
}

fn get_captured(r: &SecretRef) -> (routectl_core::Result<String>, Vec<CapturedEvent>) {
    block_on_with_capture(MemoryStore::new().get(r))
}

#[test]
fn validate_accepts_exactly_the_refs_get_resolves_to_a_non_blank_value() {
    let dir = tempfile::tempdir().expect("tempdir");
    for (row, r, want, _) in validate_rows(dir.path()) {
        let (got, _) = validate_captured(&r);
        let (value, _) = get_captured(&r);

        assert_eq!(got, want, "{row}");
        let usable = value.as_ref().is_ok_and(|v| !v.trim().is_empty());
        assert_eq!(got.is_ok(), usable, "{row}: validate and get disagree");
        assert_eq!(
            got == Err(SecretRefProblem::Empty),
            value.is_ok() && !usable,
            "{row}: Empty is exactly a source get reads as blank"
        );
    }
}

#[test]
fn validate_logs_nothing_and_its_failure_names_no_source() {
    let dir = tempfile::tempdir().expect("tempdir");
    for (row, r, want, get_warns) in validate_rows(dir.path()) {
        if want.is_ok() {
            continue;
        }
        let source = source_text(&r);

        let (got, events) = validate_captured(&r);
        let (_, get_events) = get_captured(&r);

        assert!(events.is_empty(), "{row}: validate logged {events:?}");
        let problem = got.expect_err(row);
        for text in [format!("{problem:?}"), problem.to_string()] {
            assert!(!text.contains(&source), "{row}: names its source: {text}");
            assert!(!text.contains("os error"), "{row}: carries OS text: {text}");
        }
        if get_warns {
            let control = get_events
                .iter()
                .any(|e| e.message == "secret resolution failed");
            assert!(
                control,
                "{row}: control, get's warning is captured: {get_events:?}"
            );
        }
    }
}

/// A refusal is a standard error with no cause chain, so a caller walking
/// `source()` finds nothing from the reference or the OS beneath it.
#[test]
fn validate_problem_is_an_error_without_a_source() {
    for problem in [SecretRefProblem::Unresolved, SecretRefProblem::Empty] {
        let err: &dyn std::error::Error = &problem;

        assert!(err.source().is_none(), "{problem:?} has a source");
    }
}

#[test]
fn get_keeps_its_warning_for_a_file_refused_inside_the_blocking_read() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("absent-get-canary");
    let r = SecretRef::File(missing.clone());
    let os_error = std::fs::File::open(&missing)
        .expect_err("absent")
        .to_string();

    let (_, events) = get_captured(&r);

    let warns: Vec<_> = events
        .iter()
        .filter(|e| e.message == "secret resolution failed")
        .collect();
    assert_eq!(warns.len(), 1, "{events:?}");
    let warn = warns[0];
    assert_eq!(warn.level, tracing::Level::WARN);
    assert_eq!(warn.target, "routectl_auth::memory_store");
    let expected = [
        ("scheme", "file://".to_string()),
        ("path", missing.display().to_string()),
        ("reason", "open failed".to_string()),
        ("error", os_error),
    ];
    let fields: Vec<(&str, String)> = warn
        .fields
        .iter()
        .map(|(k, v)| (k.as_str(), v.clone()))
        .collect();
    assert_eq!(fields, expected);
}

// --- file:// naming a FIFO: refused as not a regular file ---

/// How long one resolution may take before the test calls it hung.
#[cfg(unix)]
const RESOLVE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

/// Run `f` on its own thread; the receiver yields its result. A resolution
/// that hangs leaves only that thread behind, so the test fails at its
/// deadline instead of holding the suite.
#[cfg(unix)]
fn spawn_resolution<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> std::sync::mpsc::Receiver<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx
}

#[cfg(unix)]
type GetOutcome = (routectl_core::Result<String>, Vec<CapturedEvent>);
#[cfg(unix)]
type ValidateOutcome = (Result<(), SecretRefProblem>, Vec<CapturedEvent>);

/// `get` and `validate` on `r`, run side by side under one deadline.
#[cfg(unix)]
fn get_and_validate_within_deadline(row: &str, r: &SecretRef) -> (GetOutcome, ValidateOutcome) {
    let deadline = std::time::Instant::now() + RESOLVE_DEADLINE;
    let (get_ref, validate_ref) = (r.clone(), r.clone());
    let get_rx = spawn_resolution(move || get_captured(&get_ref));
    let validate_rx = spawn_resolution(move || validate_captured(&validate_ref));
    let left = || deadline.saturating_duration_since(std::time::Instant::now());
    let got = get_rx.recv_timeout(left());
    let validated = validate_rx.recv_timeout(left());
    match (got, validated) {
        (Ok(got), Ok(validated)) => (got, validated),
        (got, validated) => panic!(
            "{row}: still blocked after {RESOLVE_DEADLINE:?}: get {}, validate {}",
            got.is_err(),
            validated.is_err()
        ),
    }
}

#[cfg(unix)]
fn make_fifo(path: &std::path::Path) {
    use std::os::unix::ffi::OsStrExt;

    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).expect("no NUL in path");
    // SAFETY: `c_path` is a valid NUL-terminated string that outlives the call.
    let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
    assert_eq!(rc, 0, "mkfifo: {}", std::io::Error::last_os_error());
}

/// A FIFO with no writer, named directly or through a symlink, is refused
/// as not a regular file: `get` warns and `validate` stays quiet, and
/// neither waits for a writer.
#[cfg(unix)]
#[test]
fn file_ref_to_a_fifo_is_refused_without_waiting_for_a_writer() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fifo = dir.path().join("fifo-canary");
    make_fifo(&fifo);
    let linked = dir.path().join("link-to-fifo-canary");
    std::os::unix::fs::symlink(&fifo, &linked).expect("symlink");

    for (row, path) in [("fifo", fifo), ("symlink to a fifo", linked)] {
        let r = SecretRef::File(path);

        let ((value, get_events), (problem, events)) = get_and_validate_within_deadline(row, &r);

        assert!(value.is_err(), "{row}: get resolved a FIFO");
        let refused = get_events.iter().any(|e| {
            e.message == "secret resolution failed"
                && e.fields
                    .contains(&("reason".to_string(), "not a regular file".to_string()))
        });
        assert!(refused, "{row}: get's refusal: {get_events:?}");
        assert_eq!(problem, Err(SecretRefProblem::Unresolved), "{row}");
        assert!(events.is_empty(), "{row}: validate logged {events:?}");
    }
}

/// The non-blocking open keeps a regular file, named directly or through a
/// symlink, readable as before.
#[cfg(unix)]
#[test]
fn file_ref_to_a_regular_file_resolves_directly_and_through_a_symlink() {
    let dir = tempfile::tempdir().expect("tempdir");
    let SecretRef::File(target) = secret_file_ref(dir.path(), "target", b"tok-canary\n", 0o600)
    else {
        unreachable!("secret_file_ref builds a file ref")
    };
    let linked = dir.path().join("link-to-target");
    std::os::unix::fs::symlink(&target, &linked).expect("symlink");

    for (row, path) in [
        ("regular file", target),
        ("symlink to a regular file", linked),
    ] {
        let r = SecretRef::File(path);

        let ((value, _), (problem, events)) = get_and_validate_within_deadline(row, &r);

        assert_eq!(value.expect(row), "tok-canary", "{row}");
        assert_eq!(problem, Ok(()), "{row}");
        assert!(events.is_empty(), "{row}: validate logged {events:?}");
    }
}
