//! openai-responses lane redirect behavior: a 3xx from the configured
//! host is surfaced as an upstream failure rather than followed to a
//! different host, so neither `Authorization: Bearer` nor
//! `chatgpt-account-id` can reach an unintended server.
//!
//! `OpenAiResponsesProvider::new` picks between TWO first-party clients
//! depending on whether a cookie-jar path resolves -- the cookie-backed
//! `build_with_cookie_provider` and the plain `build_no_redirect`. Both
//! are separate builder call sites, so each branch is pinned
//! independently: a regression in one is invisible to a test that only
//! exercises the other.

use super::*;
use routectl_core::{ChatRequest, MessageContent};
use routectl_testkit::ScopedEnv;
use routectl_testkit::redirect_pin::CrossHostRedirect;

fn make_provider(base_url: &str) -> OpenAiResponsesProvider {
    let cfg = OpenAiResponsesConfig {
        id: "openai-responses:test".into(),
        auth: Arc::new(StaticToken::new("test-jwt")) as Arc<dyn TokenSource>,
        account_id: Some("acct-uuid".into()),
        base_url: base_url.to_string(),
        auth_kind: AuthKind::ChatgptOauth,
        header_extras: Vec::new(),
        user_agent: None,
        session_id: None,
        installation_id: None,
        client_identity: false,
        persist_cookie_jar: true,
        #[cfg(feature = "bedrock")]
        mantle: None,
    };
    OpenAiResponsesProvider::new(cfg)
}

fn base_req() -> ChatRequest {
    ChatRequest {
        model: "gpt-5-codex".into(),
        messages: vec![routectl_core::Message {
            refusal: None,
            role: routectl_core::Role::User,
            content: MessageContent::Text("ping".into()),
            reasoning: None,
            reasoning_details: Vec::new(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        max_tokens: Some(64),
        ..Default::default()
    }
}

/// Drive the lane against a two-server cross-host redirect and assert the
/// hop was refused. Shared by both client branches so the two tests
/// differ only in the environment that selects the branch.
async fn assert_lane_refuses_cross_host_redirect() {
    let pin = CrossHostRedirect::start().await;
    let provider = make_provider(&pin.origin_uri());

    let err = provider.complete(base_req()).await.unwrap_err();

    pin.assert_not_followed(&err, "openai-responses").await;

    let origin_hits = pin.origin.received_requests().await.unwrap();
    assert_eq!(
        origin_hits[0]
            .headers
            .get("chatgpt-account-id")
            .and_then(|v| v.to_str().ok()),
        Some("acct-uuid"),
        "the real request to the configured host must still carry chatgpt-account-id"
    );
}

/// Run `test`'s body in a child process (see
/// `routectl_testkit::child_process::in_child`), so the environment that
/// selects the client branch is the child's own and no sibling test reads
/// it: `select` shapes that environment and returns the guards that hold
/// it, then the lane is driven on a runtime the child drops before it exits.
fn in_child_lane(test: &str, select: impl FnOnce(&std::path::Path) -> Vec<ScopedEnv>) {
    routectl_testkit::child_process::in_child(module_path!(), test, &[], |home| {
        let _env = select(home);
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("test runtime")
            .block_on(assert_lane_refuses_cross_host_redirect());
    });
}

/// The cookie-backed branch (`build_with_cookie_provider`): a resolvable
/// jar path selects the client that carries the Cloudflare cookie store.
/// The path resolves into the child's scratch config home.
#[test]
#[serial_test::serial]
fn cookie_backed_client_does_not_follow_cross_host_redirect() {
    in_child_lane(
        "cookie_backed_client_does_not_follow_cross_host_redirect",
        |home| {
            let jar = cookies::default_cookie_path()
                .expect("the cookie-backed branch requires a resolvable jar path");
            assert_eq!(
                jar,
                home.join("routectl").join("cookies").join("chatgpt.json"),
                "the jar path is the child's scratch config home"
            );
            Vec::new()
        },
    );
}

/// The cookie-less fallback branch (`build_no_redirect`): with none of
/// `ROUTECTL_COOKIE_FILE`, `XDG_CONFIG_HOME` and `HOME` set, no jar path
/// resolves and construction takes the plain builder. The variables are
/// removed only inside the child, which runs this test alone.
#[test]
#[serial_test::serial]
fn cookie_less_client_does_not_follow_cross_host_redirect() {
    in_child_lane(
        "cookie_less_client_does_not_follow_cross_host_redirect",
        |_| {
            let env: Vec<ScopedEnv> = [
                "ROUTECTL_COOKIE_FILE",
                "XDG_CONFIG_HOME",
                "HOME",
                "USERPROFILE",
            ]
            .iter()
            .map(ScopedEnv::unset)
            .collect();
            assert!(
                cookies::default_cookie_path().is_none(),
                "the cookie-less branch requires an unresolvable jar path"
            );
            env
        },
    );
}
