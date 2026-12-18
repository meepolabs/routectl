//! Cloudflare-cookie persistence for the openai-responses provider.
//!
//! ChatGPT's `chatgpt.com/backend-api/codex` surface sits behind
//! Cloudflare and pins a small set of cookies (`__cf_bm`, `_cfuvid`,
//! `cf_clearance`, ...) on first contact. Without a cookie store the
//! reqwest client tosses every Set-Cookie response, forcing the next
//! request through Cloudflare's challenge cycle each time -- which on
//! a long-lived routectl process burns repeated 5xx / waiting-room
//! shapes from the upstream.
//!
//! This module provides:
//!
//!   - [`build_jar`] -- a fresh in-memory `CookieStoreMutex` ready to
//!     plug into `reqwest::ClientBuilder::cookie_provider`.
//!   - [`load_jar`]  -- hydrate the jar from a JSON file on disk
//!     (returns an empty jar if the file is missing or malformed; the
//!     provider must keep working even on a fresh install).
//!   - [`save_jar`] -- persist the jar to a JSON file with `0600`
//!     permissions on Unix (so other local users cannot lift the
//!     Cloudflare bypass cookies out of the running operator's home).
//!   - [`default_cookie_path`] -- resolve the on-disk path. Honors
//!     `ROUTECTL_COOKIE_FILE` so tests can isolate; otherwise defaults
//!     to `cookies/chatgpt.json` under the routectl config folder
//!     (`$XDG_CONFIG_HOME/routectl`, else `$HOME/.config/routectl`).
//!
//! Codex CLI parity reference:
//! `codex-rs/codex-client/src/chatgpt_cloudflare_cookies.rs`. Codex
//! pins an allowlist of Cloudflare cookie NAMES so the jar never
//! holds chatgpt account / session secrets even if the upstream
//! Set-Cookies them. Routectl follows the same allowlist on save AND
//! load so a stale on-disk file from a previous routectl version
//! cannot smuggle non-allowlisted cookies into the live jar.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use reqwest_cookie_store::CookieStoreMutex;
use routectl_auth::atomic_write::{FsyncPolicy, write_0600_atomic_with_policy};

/// Allowlisted Cloudflare cookie names. Mirrors the codex CLI's
/// `is_allowed_cloudflare_cookie_name` (commit pin documented in
/// `docs/PROVIDER-QUIRKS.md`). Keep in lockstep with codex when they
/// extend the list.
const CLOUDFLARE_COOKIE_NAMES: &[&str] = &[
    "__cf_bm",
    "__cflb",
    "__cfruid",
    "__cfseq",
    "__cfwaitingroom",
    "_cfuvid",
    "cf_clearance",
    "cf_ob_info",
    "cf_use_ob",
];

/// True if `name` is a Cloudflare service cookie routectl is willing
/// to persist. Mirrors codex's allowlist (exact-match list above plus
/// the `cf_chl_` challenge-cookie prefix).
fn is_allowed_cloudflare_cookie_name(name: &str) -> bool {
    CLOUDFLARE_COOKIE_NAMES.contains(&name) || name.starts_with("cf_chl_")
}

/// Default on-disk path for the persisted Cloudflare cookie jar: a
/// non-empty `ROUTECTL_COOKIE_FILE`, else `cookies/chatgpt.json` under the
/// routectl config folder. Returns `None` only when neither that override
/// nor `XDG_CONFIG_HOME` nor `HOME` is set non-empty, in which case the
/// provider runs without persistence.
pub fn default_cookie_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("ROUTECTL_COOKIE_FILE")
        && !p.is_empty()
    {
        return Some(PathBuf::from(p));
    }
    Some(
        routectl_core::config_dir::config_dir()?
            .join("cookies")
            .join("chatgpt.json"),
    )
}

/// Build a fresh empty jar. Caller plugs the Arc into
/// `ClientBuilder::cookie_provider`; the jar implements
/// `reqwest::cookie::CookieStore` so reqwest reads / writes cookies
/// through it on each request.
pub fn build_jar() -> Arc<CookieStoreMutex> {
    Arc::new(CookieStoreMutex::default())
}

/// Hydrate a jar from a JSON file written by a previous [`save_jar`]
/// call. A missing or malformed file returns an empty jar -- this is
/// a soft-fail by design: a fresh install, a corrupted persistence
/// file, or a routectl version mismatch must not crash the provider.
/// Filtered to allowlisted Cloudflare names so a stale file cannot
/// smuggle non-allowlisted cookies into the live jar.
pub fn load_jar(path: &Path) -> Arc<CookieStoreMutex> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return build_jar(),
        Err(e) => {
            tracing::debug!(
                path = %path.display(),
                error = %e,
                "openai-responses: cookie jar read failed; starting empty"
            );
            return build_jar();
        }
    };
    let filtered = match filter_persisted_json(&bytes) {
        Ok(j) => j,
        Err(e) => {
            tracing::debug!(
                path = %path.display(),
                error = %e,
                "openai-responses: cookie jar decode failed; starting empty"
            );
            return build_jar();
        }
    };
    let store = match cookie_store::serde::json::load(filtered.as_slice()) {
        Ok(s) => s,
        Err(e) => {
            tracing::debug!(
                path = %path.display(),
                error = %e,
                "openai-responses: cookie jar decode failed; starting empty"
            );
            return build_jar();
        }
    };
    Arc::new(CookieStoreMutex::new(store))
}

/// Strip non-allowlisted entries from a `cookie_store::serde::json`
/// dump. The on-disk format is a single JSON array of cookie records,
/// each carrying a `raw_cookie` field (`"name=value; ..."`); we keep
/// records whose extracted name is on the allowlist and drop the rest.
/// A non-array root, malformed entry, or missing `raw_cookie` field
/// drops to "no cookies" rather than blowing up -- defense-in-depth on
/// a corrupted persistence file.
fn filter_persisted_json(bytes: &[u8]) -> std::io::Result<Vec<u8>> {
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    let parsed: serde_json::Value = serde_json::from_slice(bytes).map_err(std::io::Error::other)?;
    let serde_json::Value::Array(entries) = parsed else {
        return Ok(b"[]\n".to_vec());
    };
    let kept: Vec<serde_json::Value> = entries
        .into_iter()
        .filter(
            |entry| match entry.get("raw_cookie").and_then(|r| r.as_str()) {
                Some(raw) => raw
                    .split_once('=')
                    .is_some_and(|(n, _)| is_allowed_cloudflare_cookie_name(n.trim())),
                None => false,
            },
        )
        .collect();
    let mut out = serde_json::to_vec_pretty(&serde_json::Value::Array(kept))
        .map_err(std::io::Error::other)?;
    out.push(b'\n');
    Ok(out)
}

/// Persist the jar to `path` as JSON with mode `0600` on Unix. Creates
/// missing parent directories. The on-disk dump is post-filtered so
/// only allowlisted Cloudflare names land in the file even if the
/// in-memory jar somehow accumulated more (defense-in-depth on the
/// write path).
pub fn save_jar(jar: &CookieStoreMutex, path: &Path) -> std::io::Result<usize> {
    let store = jar
        .lock()
        .map_err(|_| std::io::Error::other("cookie jar mutex poisoned"))?;
    let mut buf: Vec<u8> = Vec::new();
    cookie_store::serde::json::save(&store, &mut buf)
        .map_err(|e| std::io::Error::other(format!("cookie jar serialize: {e}")))?;
    drop(store);

    let filtered = filter_persisted_json(&buf)?;
    // The jar is a soft-fail reachability cache, not a secret store, so a
    // parent-directory fsync failure is tolerable: BestEffort keeps the
    // temp-file fsync + atomic rename while swallowing the weaker
    // dir-fsync guarantee. Strict is reserved for the OAuth credentials
    // writer this primitive is shared with.
    write_0600_atomic_with_policy(path, &filtered, FsyncPolicy::BestEffort)
        .map_err(std::io::Error::other)?;
    Ok(filtered.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::cookie::CookieStore;
    use reqwest::header::HeaderValue;

    fn touch_jar_with(jar: &CookieStoreMutex, name: &str, value: &str) {
        let url = reqwest::Url::parse("https://chatgpt.com/backend-api/codex/responses").unwrap();
        // Use an absolute `Expires` (rather than `Max-Age`) so the
        // cookie is persistent and survives the session-cookie drop in
        // `cookie_store::serde::json::save`. Real Cloudflare cookies
        // always carry an explicit lifetime.
        let header = HeaderValue::from_str(&format!(
            "{name}={value}; Domain=chatgpt.com; Path=/; \
             Expires=Tue, 19 Jan 2038 03:14:07 GMT; Secure; HttpOnly"
        ))
        .unwrap();
        jar.set_cookies(&mut std::iter::once(&header), &url);
    }

    fn jar_cookie_value(jar: &CookieStoreMutex, name: &str) -> Option<String> {
        let url = reqwest::Url::parse("https://chatgpt.com/backend-api/codex/responses").unwrap();
        let header = jar.cookies(&url)?;
        let header = header.to_str().ok()?.to_string();
        for entry in header.split(';') {
            let entry = entry.trim();
            let (n, v) = entry.split_once('=')?;
            if n == name {
                return Some(v.to_string());
            }
        }
        None
    }

    #[test]
    fn save_then_load_round_trips_cloudflare_cookie() {
        // Arrange: a jar holding both an allowlisted Cloudflare cookie
        // and a non-allowlisted one (which the save+load filter must
        // drop).
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("chatgpt.json");
        let jar = build_jar();
        touch_jar_with(&jar, "cf_clearance", "clearance-token");
        touch_jar_with(&jar, "_cfuvid", "visitor-id");
        touch_jar_with(&jar, "chatgpt_session", "session-secret");

        // Sanity: the Cloudflare cookies must be visible on the live
        // jar (not the disk path) before save/load.
        assert_eq!(
            jar_cookie_value(&jar, "cf_clearance").as_deref(),
            Some("clearance-token"),
            "live jar should hold the cookie before save"
        );

        // Act: persist, then hydrate a fresh jar.
        save_jar(&jar, &path).expect("save_jar");
        let reloaded = load_jar(&path);

        // Assert: both Cloudflare cookies survive; the account session
        // cookie is dropped on save.
        assert_eq!(
            jar_cookie_value(&reloaded, "cf_clearance").as_deref(),
            Some("clearance-token")
        );
        assert_eq!(
            jar_cookie_value(&reloaded, "_cfuvid").as_deref(),
            Some("visitor-id")
        );
        assert!(
            jar_cookie_value(&reloaded, "chatgpt_session").is_none(),
            "non-allowlisted cookie must NOT survive load"
        );
    }

    #[test]
    fn load_missing_file_returns_empty_jar() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("does-not-exist.json");
        let jar = load_jar(&path);
        assert!(jar_cookie_value(&jar, "cf_clearance").is_none());
    }

    #[test]
    fn load_malformed_file_returns_empty_jar() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("malformed.json");
        std::fs::write(&path, b"{not-json").expect("write malformed");
        let jar = load_jar(&path);
        assert!(jar_cookie_value(&jar, "cf_clearance").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn save_jar_writes_mode_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("chatgpt.json");
        let jar = build_jar();
        touch_jar_with(&jar, "cf_clearance", "v");
        save_jar(&jar, &path).expect("save");
        let mode = std::fs::metadata(&path).expect("stat").permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "cookie file must be 0600 to keep cf cookies private"
        );
    }

    #[test]
    fn save_jar_leaves_no_tempfile_behind() {
        // Arrange: a jar with one allowlisted cookie, saved twice to the
        // same dest so any leaked sibling tempfile would accumulate.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("chatgpt.json");
        let jar = build_jar();
        touch_jar_with(&jar, "cf_clearance", "v");

        // Act
        save_jar(&jar, &path).expect("first save");
        save_jar(&jar, &path).expect("second save");

        // Assert: the atomic-rename write must not leave a sibling
        // tempfile in the persistence directory.
        let leftover: Vec<_> = std::fs::read_dir(dir.path())
            .expect("read_dir")
            .filter_map(std::result::Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(
            leftover.is_empty(),
            "atomic cookie write left tempfiles: {leftover:?}"
        );
    }

    /// The resolver reads the process environment, so each case runs in a
    /// child process whose environment is built at spawn and the parent's is
    /// never changed. `serial` keeps them off the env-mutating redirect tests.
    #[test]
    #[serial_test::serial]
    fn default_cookie_path_honors_env_override() {
        let scratch = tempfile::tempdir().expect("override scratch");
        let planned = scratch.path().join("chatgpt.json").display().to_string();
        routectl_testkit::child_process::in_child(
            module_path!(),
            "default_cookie_path_honors_env_override",
            &[("ROUTECTL_COOKIE_FILE", planned)],
            |home| {
                // Arrange
                let named = std::env::var_os("ROUTECTL_COOKIE_FILE").expect("override set");

                // Act
                let p = default_cookie_path().expect("path");

                // Assert
                assert_eq!(p, Path::new(&named));
                assert!(!p.starts_with(home), "the override beats the config home");
            },
        );
    }

    #[test]
    #[serial_test::serial]
    fn default_cookie_path_honors_xdg_config_home() {
        routectl_testkit::child_process::in_child(
            module_path!(),
            "default_cookie_path_honors_xdg_config_home",
            &[],
            |home| {
                // Act
                let p = default_cookie_path().expect("path");

                // Assert
                assert_eq!(
                    p,
                    home.join("routectl").join("cookies").join("chatgpt.json")
                );
            },
        );
    }

    #[test]
    fn allowlist_blocks_non_cloudflare_cookie_name() {
        assert!(is_allowed_cloudflare_cookie_name("cf_clearance"));
        assert!(is_allowed_cloudflare_cookie_name("_cfuvid"));
        assert!(is_allowed_cloudflare_cookie_name("cf_chl_rc_i"));
        assert!(!is_allowed_cloudflare_cookie_name(
            "__Secure-next-auth.session-token"
        ));
        assert!(!is_allowed_cloudflare_cookie_name("chatgpt_session"));
    }
}
