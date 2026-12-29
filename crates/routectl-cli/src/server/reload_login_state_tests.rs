//! What `/status/accounts` says of a login or key whose configured models did
//! or did not load, after a start and after a config reload that brings the
//! same config: `not_built` only when no model on it loaded, its own state
//! when one did, and no row for a login no model names.

use super::*;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use serde_json::Value;
use tower::ServiceExt;

const ACCOUNT_ID_ENV: &str = "ROUTECTL_LOGIN_STATE_TEST_ACCOUNT";
const UNSET_KEY_ENV: &str = "ROUTECTL_LOGIN_STATE_TEST_UNSET_KEY";

const ANTHROPIC: &str = "format = \"anthropic-messages\"\nbase_url = \"https://api.anthropic.com\"\nauth = \"bearer\"\n";
const CODEX: &str = "format = \"openai-responses\"\nbase_url = \"https://chatgpt.com/backend-api/codex\"\nauth = \"bearer\"\n";
const COMPAT: &str =
    "format = \"openai-chat\"\nbase_url = \"http://127.0.0.1:1/api\"\nauth = \"bearer\"\n";

fn entry(name: &str, block: &str, credential: &str) -> String {
    format!("[providers.{name}]\n{block}credential = \"{credential}\"\n")
}

fn model(name: &str, provider: &str) -> String {
    format!("[models.{name}]\nprovider = \"{provider}\"\nupstream = \"claude-sonnet-4-6\"\n")
}

/// One healthy login and its model, then `extra`.
fn config_text(usage_db: &Path, extra: &str) -> String {
    format!(
        "version = {CURRENT_CONFIG_VERSION}\n[usage]\ndb_path = \"{}\"\npoll = false\n{}{}{extra}",
        usage_db.display(),
        entry("seat-a", ANTHROPIC, "oauth://anthropic#a"),
        model("m-a", "seat-a"),
    )
}

/// `(name, config added to the healthy login, account, expected state)`,
/// `None` for an account with no row. The stored `codex` login records no
/// account id, so an entry on it loads only when it names one itself.
fn rows() -> Vec<(&'static str, String, &'static str, Option<&'static str>)> {
    let spare = entry("spare", ANTHROPIC, "oauth://anthropic#b");
    let codex_one = entry("codex-one", CODEX, "oauth://codex") + &model("m-one", "codex-one");
    let codex_two = entry("codex-two", CODEX, "oauth://codex")
        + &format!("account_id_ref = \"env://{ACCOUNT_ID_ENV}\"\n")
        + &model("m-two", "codex-two");
    vec![
        (
            "no model names the login",
            spare.clone(),
            "anthropic#b",
            None,
        ),
        (
            "only a pool no model names holds the login",
            format!("{spare}[pools.idle]\nmembers = [\"spare\"]\n"),
            "anthropic#b",
            None,
        ),
        (
            "a model names the login and loads",
            spare + &model("m-b", "spare"),
            "anthropic#b",
            Some("usable"),
        ),
        (
            "the login's only model failed",
            codex_one.clone(),
            "codex",
            Some("not_built"),
        ),
        (
            "the key's only model failed",
            entry("keyed", COMPAT, &format!("env://{UNSET_KEY_ENV}")) + &model("m-key", "keyed"),
            "#keyed",
            Some("not_built"),
        ),
        (
            "a model names the key and loads",
            entry("keyed", COMPAT, &format!("env://{ACCOUNT_ID_ENV}")) + &model("m-key", "keyed"),
            "#keyed",
            Some("usable"),
        ),
        (
            "one model on the login failed and one loaded",
            codex_one + &codex_two,
            "codex",
            Some("usable"),
        ),
    ]
}

/// The `credential.state` of `account` on a daemon serving `swap`, `None`
/// when it has no row. The healthy login must read usable beside it.
async fn state_of(swap: &Arc<ArcSwap<Router>>, account: &str, at: &str) -> Option<String> {
    let status = crate::handlers::status::StatusState::from_app(
        &crate::server::AppState::for_test(Arc::clone(swap)),
        None,
        crate::handlers::status::DaemonMeta::for_test(),
    );
    let resp = crate::handlers::status::status_router()
        .with_state(Arc::new(status))
        .oneshot(
            Request::builder()
                .uri("/status/accounts")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap();
    let find = |wanted: &str| {
        json["data"]["accounts"]
            .as_array()
            .unwrap_or_else(|| panic!("{at}: no accounts: {json}"))
            .iter()
            .find(|row| row["account"] == wanted)
            .map(|row| {
                row["credential"]["state"]
                    .as_str()
                    .expect("a state")
                    .to_owned()
            })
    };
    assert_eq!(
        find("anthropic#a").as_deref(),
        Some("usable"),
        "{at}: {json}"
    );
    find(account)
}

fn failed_models(config: &Config, router: &Router) -> Vec<String> {
    let built: Vec<String> = router
        .status_targets(std::time::Instant::now())
        .into_iter()
        .map(|target| target.nickname)
        .collect();
    config
        .models
        .keys()
        .filter(|name| !built.contains(name))
        .cloned()
        .collect()
}

#[tokio::test]
#[serial_test::serial]
async fn a_login_reads_failed_only_when_no_model_on_it_loaded_after_a_start_and_a_reload() {
    let options = routectl_router::BuildOptions::new().with_persist_cookie_jar(false);
    crate::server::router_build::test_build_options::OPTIONS
        .scope(options, async {
            for (name, extra, account, expected) in rows() {
                // Arrange
                let dir = tempfile::tempdir().unwrap();
                let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
                let _account = ScopedEnv::set(ACCOUNT_ID_ENV, "acct-test");
                let creds = dir.path().join("routectl").join("credentials.json");
                write_pool_credentials(
                    &creds,
                    &[("anthropic#a", "t"), ("anthropic#b", "t"), ("codex", "t")],
                );
                let store = CompositeStore::open_at(&creds).await.expect("open");
                let secrets: Arc<dyn SecretStore> = Arc::new(store);
                let usage_db = dir.path().join("usage.db");
                let text = config_text(&usage_db, &extra);
                let parse = |text: &str| {
                    Arc::new(routectl_router::parse_config(text).expect("fixture parses"))
                };

                // Act: a start on the config.
                let started = build_router_from_config(parse(&text), Arc::clone(&secrets))
                    .await
                    .expect("starts");
                let failed = failed_models(&started.config, &started);
                let started = Arc::new(ArcSwap::from_pointee(started));
                let after_start = state_of(&started, account, name).await;

                // Act: a reload onto it from the healthy login alone.
                let healthy = parse(&config_text(&usage_db, ""));
                let router = build_router_from_config(Arc::clone(&healthy), Arc::clone(&secrets))
                    .await
                    .expect("the healthy config starts");
                let swap = Arc::new(ArcSwap::from_pointee(router));
                assert_eq!(
                    state_of(&swap, account, name).await,
                    None,
                    "{name}: premise"
                );
                let cfg_path = dir.path().join("config.toml");
                std::fs::write(&cfg_path, &text).unwrap();
                Box::pin(handle_config_reload(
                    Some(&cfg_path),
                    &healthy,
                    Arc::clone(&secrets),
                    &swap,
                    &routectl_usage::handle_with_closed_channel(),
                    &mut never_shutdown(),
                ))
                .await
                .expect("the reload is accepted")
                .expect("a reloaded config");
                let after_reload = state_of(&swap, account, name).await;

                // Assert
                assert_eq!(
                    !failed.is_empty(),
                    name.contains("failed"),
                    "{name}: premise, the models that did not load: {failed:?}"
                );
                assert_eq!(after_start.as_deref(), expected, "{name}: start");
                assert_eq!(after_reload.as_deref(), expected, "{name}: reload");
            }
        })
        .await;
}
