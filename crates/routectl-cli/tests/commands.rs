//! Tests for the `test`, `config`, `login` CLI subcommands.

use std::collections::BTreeMap;

use routectl_cli::commands;
use routectl_router::{
    AliasValue, Auth, CURRENT_CONFIG_VERSION as CURRENT, Config, ModelEntry, ProviderEntry,
    RetryPolicy, ServerConfig,
};
use serde_json::json;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

mod common;

use routectl_testkit::ScopedEnv;

fn config_with(server_url: &str) -> Config {
    let mut providers = BTreeMap::new();
    providers.insert(
        "mock".into(),
        ProviderEntry::openai_compat(format!("{server_url}/v1"), common::file_ref("test-key")),
    );
    let mut models = BTreeMap::new();
    models.insert("fast-mini".into(), ModelEntry::new("mock", "gpt-4o-mini"));
    let mut aliases = BTreeMap::new();
    aliases.insert("fast".into(), AliasValue::Single("fast-mini".into()));
    Config {
        server: ServerConfig {
            host: "127.0.0.1".into(),
            port: 8787,
            auth: None,
            ..Default::default()
        },
        providers,
        aliases,
        retry: RetryPolicy::default(),
        models,
        ..Default::default()
    }
}

#[tokio::test]
// Serialized like the other env-mutating tests: login::run opens the
// default OAuthStore, which reads the process-global XDG_CONFIG_HOME.
// Without this it can race a sibling test and observe its half-written
// credentials file (before that test's chmod 0600).
#[serial_test::serial]
async fn login_unknown_provider_errors_clearly() {
    // The login flow should fail-fast on an unknown provider name BEFORE
    // binding any sockets or opening browsers. (clap normally rejects
    // unknown values first; this guards the command body's own
    // registry-lookup path, which must list every known provider.)
    match commands::login::run(
        "made-up-provider",
        false,
        None,
        None,
        commands::login::ConfigSurface::Skip { rerun: None },
    )
    .await
    {
        Err(routectl_core::Error::Auth(msg)) => {
            assert!(
                msg.contains("unknown oauth provider"),
                "expected unknown-provider message, got: {msg}",
            );
            assert!(
                msg.contains("anthropic") && msg.contains("codex"),
                "expected known-providers list to mention anthropic and codex, got: {msg}",
            );
        }
        Ok(()) => panic!("expected error for unknown provider"),
        Err(other) => panic!("expected Auth error, got: {other:?}"),
    }
}

#[tokio::test]
#[serial_test::serial]
async fn whoami_returns_exit_code_2_when_empty() {
    // Sandbox the credentials path so this test does not depend on
    // (or pollute) the real home directory.
    let tmp = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", tmp.path());

    let code = commands::whoami::run(None)
        .await
        .expect("whoami should not error on empty store");
    assert_eq!(code, 2, "whoami must return 2 when no providers logged in");
}

#[tokio::test]
async fn config_check_passes_for_valid_config() {
    let mut config = Config {
        server: ServerConfig::default(),
        providers: BTreeMap::new(),
        aliases: BTreeMap::new(),
        retry: RetryPolicy::default(),
        ..Default::default()
    };
    config.providers.insert(
        "mock".into(),
        ProviderEntry::openai_compat("http://127.0.0.1:9", common::file_ref("abc")),
    );
    config
        .models
        .insert("fast-model".into(), ModelEntry::new("mock", "gpt-4o"));
    config
        .aliases
        .insert("fast".into(), AliasValue::Single("fast-model".into()));

    commands::config::check(&config, None)
        .await
        .expect("valid config should check ok");
}

#[tokio::test]
async fn config_check_fails_for_alias_pointing_at_unknown_nickname() {
    let mut config = Config {
        server: ServerConfig::default(),
        providers: BTreeMap::new(),
        aliases: BTreeMap::new(),
        retry: RetryPolicy::default(),
        ..Default::default()
    };
    config
        .aliases
        .insert("fast".into(), AliasValue::Single("ghost".into()));

    match commands::config::check(&config, None).await {
        Err(routectl_core::Error::Config(msg)) => {
            assert!(msg.contains("error"), "got: {msg}");
        }
        Ok(()) => panic!("expected config error"),
        Err(other) => panic!("expected Config error, got: {other:?}"),
    }
}

/// Bare Config with empty providers/aliases/models. Five tests share
/// this skeleton; the only per-test variation is which provider/alias/
/// model entries get pushed in after construction.
fn bare_config() -> Config {
    Config {
        server: ServerConfig::default(),
        providers: BTreeMap::new(),
        aliases: BTreeMap::new(),
        retry: RetryPolicy::default(),
        ..Default::default()
    }
}

fn add_mock_provider(config: &mut Config) {
    config.providers.insert(
        "mock".into(),
        ProviderEntry::openai_compat("http://127.0.0.1:9", common::file_ref("abc")),
    );
}

#[tokio::test]
async fn config_check_fails_when_default_alias_points_to_unknown_nickname() {
    // `default = "..."` is just a regular alias key in v0.6.0. The
    // existing alias-target validator catches the unknown-nickname
    // case for any key, including "default".
    let mut config = bare_config();
    add_mock_provider(&mut config);
    config.aliases.insert(
        "default".into(),
        AliasValue::Single("nonexistent-nickname".into()),
    );

    match commands::config::check(&config, None).await {
        Err(routectl_core::Error::Config(_)) => {}
        Ok(()) => panic!("expected config error for unknown default-alias target"),
        Err(other) => panic!("expected Config error, got: {other:?}"),
    }
}

#[tokio::test]
async fn config_check_fails_when_model_references_unknown_provider() {
    let mut config = bare_config();
    add_mock_provider(&mut config);
    config
        .models
        .insert("orphan".into(), ModelEntry::new("ghost-provider", "gpt-x"));
    config
        .aliases
        .insert("default".into(), AliasValue::Single("orphan".into()));

    match commands::config::check(&config, None).await {
        Err(routectl_core::Error::Config(_)) => {}
        Ok(()) => panic!("expected config error for unknown provider reference"),
        Err(other) => panic!("expected Config error, got: {other:?}"),
    }
}

#[tokio::test]
async fn config_check_passes_when_default_alias_is_valid() {
    let mut config = bare_config();
    add_mock_provider(&mut config);
    config
        .models
        .insert("fast-model".into(), ModelEntry::new("mock", "gpt-4o"));
    config
        .aliases
        .insert("default".into(), AliasValue::Single("fast-model".into()));

    commands::config::check(&config, None)
        .await
        .expect("default = existing nickname must check ok");
}

#[tokio::test]
async fn config_check_fails_for_empty_alias_chain() {
    // An alias whose chain is empty resolves to UnknownAlias at
    // request time, which is the same as not declaring the alias
    // at all -- a configuration mistake. Reject at startup.
    let mut config = bare_config();
    add_mock_provider(&mut config);
    config
        .aliases
        .insert("empty".into(), AliasValue::Chain(Vec::new()));

    match commands::config::check(&config, None).await {
        Err(routectl_core::Error::Config(_)) => {}
        Ok(()) => panic!("expected config error for empty alias chain"),
        Err(other) => panic!("expected Config error, got: {other:?}"),
    }
}

/// Proves the provider plan is wired into `routectl config check`, not
/// only serve startup: a forwarded provider pointed at a non-Anthropic
/// host must fail `check`.
#[tokio::test]
async fn config_check_fails_for_forwarded_provider_on_non_anthropic_host() {
    let mut config = bare_config();
    config.providers.insert(
        "sneaky".into(),
        ProviderEntry::anthropic_api("forwarded")
            .with_base_url("https://evil.example.com")
            .with_auth(Auth::Bearer),
    );

    match commands::config::check(&config, None).await {
        Err(routectl_core::Error::Config(_)) => {}
        Ok(()) => panic!("expected config error for forwarded provider off the pinned host"),
        Err(other) => panic!("expected Config error, got: {other:?}"),
    }
}

/// A clean forwarded provider (pinned host, `credential = "forwarded"`,
/// bearer) must pass `config check` alongside an unrelated own-credential
/// provider -- coexistence is not itself an error at the config-validation
/// layer.
#[tokio::test]
async fn config_check_passes_for_clean_forwarded_provider() {
    let mut config = bare_config();
    add_mock_provider(&mut config);
    config.providers.insert(
        "anthropic-forwarded".into(),
        ProviderEntry::anthropic_api("forwarded")
            .with_base_url("https://api.anthropic.com")
            .with_auth(Auth::Bearer),
    );

    commands::config::check(&config, None)
        .await
        .expect("clean forwarded provider alongside an own-credential provider must check ok");
}

/// The literal sits in `account_id_ref`: a literal `credential` is refused
/// before `show` prints anything.
#[test]
fn config_show_redacts_literal_secrets() {
    let text = format!(
        "version = {CURRENT}\n[providers.c]\nformat = \"openai-responses\"\n\
         base_url = \"https://chatgpt.com/backend-api/codex\"\n\
         credential = \"oauth://codex\"\nauth = \"bearer\"\n\
         account_id_ref = \"literal:sk-very-secret\"\n"
    );

    let (code, stdout, stderr) = config_show(&text, &[]);

    assert_eq!(code, 0, "{stdout} / {stderr}");
    assert!(
        stdout.contains("account_id_ref = \"literal:[REDACTED]\""),
        "{stdout}"
    );
    assert!(
        !format!("{stdout}{stderr}").contains("sk-very-secret"),
        "{stdout} / {stderr}"
    );
}

#[test]
fn config_show_keeps_env_uris_intact() {
    let text = format!(
        "version = {CURRENT}\n[providers.p]\nformat = \"openai-chat\"\n\
         base_url = \"https://api.example.com\"\n\
         credential = \"env://ROUTECTL_TEST_ANTHROPIC\"\nauth = \"bearer\"\n"
    );

    let (code, stdout, stderr) = config_show(&text, &[]);

    assert_eq!(code, 0, "{stdout} / {stderr}");
    assert!(
        stdout.contains("credential = \"env://ROUTECTL_TEST_ANTHROPIC\""),
        "{stdout}"
    );
}

#[test]
fn config_example_prints_without_error() {
    commands::config::example().expect("example ok");
}

#[tokio::test]
async fn test_command_runs_completion_through_router() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "chatcmpl-test",
            "object": "chat.completion",
            "created": 1700000000,
            "model": "gpt-4o-mini",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "Hello there short reply."
                },
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 10,
                "completion_tokens": 5,
                "total_tokens": 15
            }
        })))
        .mount(&mock)
        .await;

    let config = config_with(&mock.uri());
    commands::test::run(config, "fast", "Hi.")
        .await
        .expect("test command ok");
}

/// An answer the upstream split into several text blocks prints as the one
/// text it reads as.
#[tokio::test(flavor = "multi_thread")]
async fn test_command_prints_a_split_text_answer_as_one_text() {
    // Arrange
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "msg_1", "type": "message", "role": "assistant", "model": "m",
            "content": [{"type": "text", "text": "split "},
                        {"type": "text", "text": "answer", "citations": [{"cited_text": "c"}]}],
            "stop_reason": "end_turn", "stop_sequence": null,
            "usage": {"input_tokens": 3, "output_tokens": 1}
        })))
        .mount(&mock)
        .await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let config_path = tmp.path().join("config.toml");
    std::fs::write(
        &config_path,
        format!(
            "version = {CURRENT}\n\
             [providers.p]\n\
             format = \"anthropic-messages\"\n\
             base_url = \"{}\"\n\
             credential = \"{}\"\n\
             auth = \"x-api-key\"\n\
             [models.m]\n\
             provider = \"p\"\n\
             upstream = \"claude-haiku-4-5\"\n",
            mock.uri(),
            common::file_ref("test-key"),
        ),
    )
    .expect("write config");

    // Act
    let (code, stdout, stderr) = tokio::task::spawn_blocking(move || {
        let config = config_path.to_str().expect("utf-8 path").to_owned();
        run_routectl_with_xdg(tmp.path(), &["--config", &config, "test", "m"])
    })
    .await
    .expect("command thread");

    // Assert
    assert_eq!(code, 0, "{stderr}");
    assert!(
        stdout.lines().any(|line| line == "split answer"),
        "{stdout}"
    );
}

/// The `routectl test` exit code and stdout for a provider of `format` that
/// answers `reply`.
async fn test_command_output(format: &str, reply: ResponseTemplate) -> (i32, String) {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(reply)
        .mount(&mock)
        .await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let config_path = tmp.path().join("config.toml");
    std::fs::write(
        &config_path,
        format!(
            "version = {CURRENT}\n\
             [providers.p]\n\
             format = \"{format}\"\n\
             base_url = \"{}/v1\"\n\
             credential = \"{}\"\n\
             auth = \"bearer\"\n\
             [models.m]\n\
             provider = \"p\"\n\
             upstream = \"gpt-4o-mini\"\n",
            mock.uri(),
            common::file_ref("test-key"),
        ),
    )
    .expect("write config");
    let (code, stdout, _) = tokio::task::spawn_blocking(move || {
        let config = config_path.to_str().expect("utf-8 path").to_owned();
        run_routectl_with_xdg(tmp.path(), &["--config", &config, "test", "m"])
    })
    .await
    .expect("command thread");
    (code, stdout)
}

/// A whole Chat reply holding `text` and `refusal`.
fn chat_reply(text: Option<&str>, refusal: Option<&str>) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "chatcmpl-1", "object": "chat.completion", "created": 1, "model": "m",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": text, "refusal": refusal},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 4, "completion_tokens": 5, "total_tokens": 9}
    }))
}

/// A Responses reply holding `text` and `refusal`, as the event stream the
/// provider reads a whole reply from.
fn responses_reply(text: Option<&str>, refusal: Option<&str>) -> ResponseTemplate {
    let text = text.map(|t| json!({"type": "output_text", "text": t, "annotations": []}));
    let refusal = refusal.map(|r| json!({"type": "refusal", "refusal": r}));
    let parts: Vec<_> = text.into_iter().chain(refusal).collect();
    let item = json!({"type": "message", "id": "msg_1", "role": "assistant",
                      "status": "completed", "content": parts});
    let done = json!({"type": "response.output_item.done", "output_index": 0, "item": item});
    let completed = json!({"type": "response.completed", "response": {
        "id": "resp_1", "object": "response", "created_at": 1, "model": "m",
        "status": "completed", "output": [item],
        "usage": {"input_tokens": 4, "output_tokens": 5, "total_tokens": 9}
    }});
    let stream = format!(
        "event: response.output_item.done\ndata: {done}\n\n\
         event: response.completed\ndata: {completed}\n\n"
    );
    ResponseTemplate::new(200).set_body_raw(stream, "text/event-stream")
}

/// A refusal prints on a marked line of its own, after any text, and the
/// command exits as it does for a plain answer. A reply with neither prints
/// no mark.
#[tokio::test(flavor = "multi_thread")]
async fn test_command_marks_a_refusal_apart_from_the_answer() {
    type Reply = fn(Option<&str>, Option<&str>) -> ResponseTemplate;
    let providers: [(&str, Reply, &str); 2] = [
        ("openai-chat", chat_reply, "(no content)"),
        ("openai-responses", responses_reply, ""),
    ];
    let mut wrong = Vec::new();
    for (format, reply, empty) in providers {
        let cases = [
            ("refusal alone", None, Some("No."), "[refusal] No."),
            (
                "refusal beside text",
                Some("Here is"),
                Some("No."),
                "Here is\n[refusal] No.",
            ),
            ("plain reply", Some("Here is"), None, "Here is"),
            ("empty reply", None, None, empty),
            ("empty refusal", None, Some(""), "(no content)"),
        ];
        for (case, text, refusal, answer) in cases {
            // Act
            let (code, stdout) = test_command_output(format, reply(text, refusal)).await;

            // Assert
            let expected = format!(
                "[provider: p, model: m]\n{answer}\n\n\
                 [tokens: prompt 4 + completion 5 = total 9]\n"
            );
            if code != 0 || stdout != expected {
                wrong.push(format!("{format}, {case}: exit {code}, printed {stdout:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[tokio::test]
async fn test_command_propagates_upstream_error() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(401).set_body_string("unauthorized"))
        .mount(&mock)
        .await;

    let config = config_with(&mock.uri());
    let err = commands::test::run(config, "fast", "Hi.")
        .await
        .expect_err("should fail with 401");
    match err {
        routectl_core::Error::Upstream { status, .. } => assert_eq!(status, 401),
        other => panic!("expected upstream 401, got: {other:?}"),
    }
}

/// [`config_with`] plus model `bad` on a provider whose credential does not
/// resolve, with `aliases` as the whole alias table.
fn config_with_unbuildable_model(server_url: &str, aliases: &[(&str, &str)]) -> Config {
    let mut config = config_with(server_url);
    config.providers.insert(
        "broken".into(),
        ProviderEntry::openai_compat("http://127.0.0.1:1/v1", "env://ROUTECTL_TEST_ABSENT"),
    );
    config
        .models
        .insert("bad".into(), ModelEntry::new("broken", "gpt-4o"));
    config.aliases = aliases
        .iter()
        .map(|(key, target)| ((*key).to_string(), AliasValue::Single((*target).into())))
        .collect();
    config
}

/// An upstream answering every chat completion.
async fn answering_upstream() -> MockServer {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "chatcmpl-test",
            "object": "chat.completion",
            "created": 1700000000,
            "model": "gpt-4o-mini",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "ok"},
                "finish_reason": "stop"
            }]
        })))
        .mount(&mock)
        .await;
    mock
}

/// The healthy `default` would answer in the target's place, so a refusal
/// here is what tells the operator which model is broken.
#[tokio::test]
#[serial_test::serial]
async fn test_command_refuses_a_target_whose_model_cannot_build_instead_of_using_default() {
    for (case, target) in [("alias", "broken-alias"), ("model nickname", "bad")] {
        let mock = answering_upstream().await;
        let config = config_with_unbuildable_model(
            &mock.uri(),
            &[("broken-alias", "bad"), ("default", "fast-mini")],
        );

        let err = commands::test::run(config, target, "Hi.")
            .await
            .expect_err(case);

        let routectl_core::Error::Config(message) = &err else {
            panic!("{case}: expected a config error, got: {err:?}");
        };
        assert!(
            message.contains(&format!("target `{target}`")) && message.contains("- bad:"),
            "{case}: {message}"
        );
        let requests = mock.received_requests().await.expect("recording is on");
        assert!(requests.is_empty(), "{case}: nothing may be sent");
    }
}

#[tokio::test]
#[serial_test::serial]
async fn test_command_runs_a_target_that_does_not_reach_the_unbuildable_model() {
    for (case, target, aliases) in [
        (
            "only another alias names it",
            "fast",
            [("fast", "fast-mini"), ("other", "bad")].as_slice(),
        ),
        (
            "the target is an alias of its name",
            "bad",
            [("bad", "fast-mini")].as_slice(),
        ),
        (
            "the target leads to an alias of its name",
            "outer",
            [("outer", "bad"), ("bad", "fast-mini")].as_slice(),
        ),
        (
            "the target is its name, matched by a glob key",
            "bad",
            [("ba*", "fast-mini")].as_slice(),
        ),
    ] {
        let mock = answering_upstream().await;
        let config = config_with_unbuildable_model(&mock.uri(), aliases);

        let result = commands::test::run(config, target, "Hi.").await;

        assert!(result.is_ok(), "{case}: {result:?}");
        let requests = mock.received_requests().await.expect("recording is on");
        assert_eq!(requests.len(), 1, "{case}");
    }
}

/// An upstream answering every call with `status`.
async fn failing_upstream(status: u16) -> MockServer {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(status).set_body_string("no"))
        .mount(&mock)
        .await;
    mock
}

/// `routectl test <target>` for a config with these models and `aliases` as
/// its alias table: `good` answers, `down` and `limited` fail every call, and `bad`,
/// `bad-too` and `unrelated` cannot be built. `log` is the log filter.
/// Returns the exit code, stdout, stderr and the number of calls to `good`.
async fn test_command_on_a_partly_broken_config(
    aliases: &str,
    target: &str,
    log: &'static str,
) -> (i32, String, String, usize) {
    let good = answering_upstream().await;
    let down = failing_upstream(500).await;
    let limited = failing_upstream(429).await;
    let entry = |name: &str, url: &str, credential: &str| {
        format!(
            "[providers.p-{name}]\n\
             format = \"openai-chat\"\n\
             base_url = \"{url}/v1\"\n\
             credential = \"{credential}\"\n\
             auth = \"bearer\"\n\
             [models.{name}]\n\
             provider = \"p-{name}\"\n\
             upstream = \"gpt-4o-mini\"\n"
        )
    };
    let key = common::file_ref("test-key");
    let config = [
        format!("version = {CURRENT}\n[retry]\nmax_attempts = 1\n"),
        entry("good", &good.uri(), &key),
        entry("down", &down.uri(), &key),
        entry("limited", &limited.uri(), &key),
        entry("bad", "http://127.0.0.1:1", "env://ROUTECTL_TEST_ABSENT"),
        entry(
            "bad-too",
            "http://127.0.0.1:1",
            "env://ROUTECTL_TEST_ABSENT_TOO",
        ),
        entry(
            "unrelated",
            "http://127.0.0.1:1",
            "env://ROUTECTL_TEST_ABSENT_UNRELATED",
        ),
        format!("[aliases]\n{aliases}\n"),
    ]
    .concat();
    let tmp = tempfile::tempdir().expect("tempdir");
    let config_path = tmp.path().join("config.toml");
    std::fs::write(&config_path, config).expect("write config");
    let target = target.to_owned();
    let out = tokio::task::spawn_blocking(move || {
        sandboxed(
            &mut std::process::Command::new(env!("CARGO_BIN_EXE_routectl")),
            tmp.path(),
        )
        .env("ROUTECTL_LOG", log)
        .env("NO_COLOR", "1")
        .arg("--config")
        .arg(&config_path)
        .args(["test", &target])
        .output()
        .expect("spawn routectl binary")
    })
    .await
    .expect("command thread");
    let calls = good.received_requests().await.expect("recording is on");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        calls.len(),
    )
}

const BAD: &str = "  - bad: auth: env var ROUTECTL_TEST_ABSENT not set\n";
const BAD_TOO: &str = "  - bad-too: auth: env var ROUTECTL_TEST_ABSENT_TOO not set\n";

/// The answer stays alone on stdout; the note beside it goes to stderr.
#[tokio::test(flavor = "multi_thread")]
async fn test_command_answers_and_names_only_the_chain_models_that_cannot_build() {
    let both = [BAD, BAD_TOO].concat();
    let mut wrong = Vec::new();
    for (case, target, aliases, named) in [
        ("nothing broken", "a", "a = \"good\"", ""),
        ("direct chain", "a", "a = [\"bad\", \"good\"]", BAD),
        ("broken model last", "a", "a = [\"good\", \"bad\"]", BAD),
        (
            "nested chain",
            "outer",
            "outer = \"inner\"\ninner = [\"bad\", \"good\"]",
            BAD,
        ),
        (
            "glob key",
            "claude-z",
            "\"claude-*\" = [\"bad\", \"good\"]",
            BAD,
        ),
        ("default", "unlisted", "default = [\"bad\", \"good\"]", BAD),
        (
            "one model reached twice",
            "outer",
            "outer = [\"inner\", \"bad\", \"good\"]\ninner = \"bad\"",
            BAD,
        ),
        (
            "two broken models",
            "a",
            "a = [\"bad\", \"bad-too\", \"good\"]",
            both.as_str(),
        ),
    ] {
        // Act
        let (code, stdout, stderr, _) =
            test_command_on_a_partly_broken_config(aliases, target, "off").await;

        // Assert
        let answer = format!("[provider: p-good, model: {target}]\nok\n");
        let note = if named.is_empty() {
            String::new()
        } else {
            format!("note: target `{target}` skips model(s) that failed to build:\n{named}")
        };
        if code != 0 || stdout != answer || stderr != note {
            wrong.push(format!(
                "{case}: exit {code}, stdout {stdout:?}, stderr {stderr:?}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A healthy `default` is not part of the target's chain, so it does not
/// answer in its place.
#[tokio::test(flavor = "multi_thread")]
async fn test_command_fails_naming_the_models_when_the_whole_chain_cannot_build() {
    let both = [BAD, BAD_TOO].concat();
    let mut wrong = Vec::new();
    for (case, target, aliases, named) in [
        (
            "direct chain",
            "a",
            "a = [\"bad\", \"bad-too\"]",
            both.as_str(),
        ),
        (
            "nested alias",
            "outer",
            "outer = \"inner\"\ninner = \"bad\"",
            BAD,
        ),
        (
            "nested alias beside a healthy default",
            "outer",
            "outer = \"inner\"\ninner = \"bad\"\ndefault = \"good\"",
            BAD,
        ),
        ("glob key", "claude-z", "\"claude-*\" = \"bad\"", BAD),
        ("default", "unlisted", "default = \"bad\"", BAD),
        (
            "one model reached twice",
            "outer",
            "outer = [\"inner\", \"bad\"]\ninner = \"bad\"",
            BAD,
        ),
    ] {
        // Act
        let (code, stdout, stderr, calls) =
            test_command_on_a_partly_broken_config(aliases, target, "off").await;

        // Assert
        let error = format!(
            "error: config: target `{target}` references model(s) that failed to build:\n{named}"
        );
        if code != 1 || !stdout.is_empty() || stderr.trim_end() != error.trim_end() || calls != 0 {
            wrong.push(format!(
                "{case}: exit {code}, stdout {stdout:?}, stderr {stderr:?}, {calls} calls"
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn test_command_names_the_unbuildable_model_when_the_rest_of_the_chain_fails() {
    // Act
    let (code, stdout, stderr, _) =
        test_command_on_a_partly_broken_config("a = [\"bad\", \"down\"]", "a", "off").await;

    // Assert
    assert_eq!((code, stdout.as_str()), (1, ""), "{stderr}");
    let note = format!("note: target `a` skips model(s) that failed to build:\n{BAD}");
    let error = stderr.strip_prefix(&note).unwrap_or_else(|| {
        panic!("the note comes first: {stderr:?}");
    });
    assert!(
        error.starts_with("error: provider `openai-compat:p-down`: upstream HTTP 500"),
        "{stderr}"
    );
}

/// The fallback log line reaches the terminal at the default log level.
#[tokio::test(flavor = "multi_thread")]
async fn test_command_output_names_a_chain_model_that_fails_when_called() {
    for (case, model, status) in [
        ("server error", "down", "status: 500"),
        ("rate limit", "limited", "status=429"),
    ] {
        // Act
        let aliases = format!("a = [\"{model}\", \"good\"]");
        let (code, stdout, stderr, _) =
            test_command_on_a_partly_broken_config(&aliases, "a", "info").await;

        // Assert
        assert_eq!(code, 0, "{case}: {stderr}");
        assert!(stdout.contains("provider: p-good"), "{case}: {stdout}");
        let named = stderr.lines().any(|line| {
            line.contains("fallback to next")
                && line.contains(&format!("model={model} "))
                && line.contains(status)
        });
        assert!(named, "{case}: {stderr}");
    }
}

#[tokio::test]
#[serial_test::serial]
async fn test_command_resolves_oauth_ref_when_logged_in() {
    use routectl_providers::anthropic_api::AuthKind as AnthropicAuthKind;
    use std::time::{SystemTime, UNIX_EPOCH};

    let tmp = tempfile::tempdir().expect("tempdir");
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", tmp.path());

    // Seed a synthetic credentials.json under
    // <tmp>/routectl/credentials.json. The OAuth subsystem's `file_io`
    // helpers are pub(crate) in routectl-auth, so we hand-write the JSON
    // shape (matching the v1 schema) and apply the 0o600 hygiene that
    // OAuthStore::open enforces. Round-tripping through the public
    // CredentialsFile/TokenRecord struct literals is blocked by their
    // `#[non_exhaustive]` attribute outside the auth crate.
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let creds_json = json!({
        "schema_version": 1,
        "providers": {
            "test-loopback": {
                "access_token": "seeded-access-token",
                "refresh_token": "seeded-refresh-token",
                "token_type": "Bearer",
                "expires_at_unix": now + 3600,
                "scopes": ["user:profile", "user:inference"],
                "account": {
                    "email": "alice@example.com",
                    "account_id": null
                },
                "obtained_at_unix": now
            }
        }
    });
    let creds_path = tmp.path().join("routectl").join("credentials.json");
    std::fs::create_dir_all(creds_path.parent().unwrap()).expect("mkdir creds parent");
    std::fs::write(
        &creds_path,
        serde_json::to_vec_pretty(&creds_json).expect("serialize creds"),
    )
    .expect("write creds");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&creds_path, std::fs::Permissions::from_mode(0o600))
            .expect("chmod 0600");
    }

    // Mock Anthropic Messages endpoint. The Authorization-header matcher
    // pins the bearer-forwarding contract: a regression that drops the
    // header or sends a different token will fail this test (wiremock
    // returns 404 by default for unmatched POSTs).
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(header("authorization", "Bearer seeded-access-token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "msg_test",
            "type": "message",
            "role": "assistant",
            "content": [{"type": "text", "text": "ok"}],
            "model": "claude-sonnet-4-6",
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 1, "output_tokens": 1}
        })))
        .mount(&mock)
        .await;

    // Build a Config with one anthropic_api provider that resolves
    // its api key via `oauth://test-loopback` and points at the mock URL.
    let mut providers = BTreeMap::new();
    providers.insert(
        "anthropic_oauth".into(),
        ProviderEntry::anthropic_api("oauth://test-loopback")
            .with_base_url(mock.uri())
            .with_auth_kind(AnthropicAuthKind::OauthBearer),
    );
    let mut models = BTreeMap::new();
    models.insert(
        "claude".into(),
        ModelEntry::new("anthropic_oauth", "claude-sonnet-4-6"),
    );
    let mut aliases = BTreeMap::new();
    aliases.insert("default".into(), AliasValue::Single("claude".into()));
    let config = Config {
        server: ServerConfig::default(),
        providers,
        aliases,
        retry: RetryPolicy::default(),
        models,
        ..Default::default()
    };

    let result = commands::test::run(config, "default", "Hi.").await;
    assert!(
        result.is_ok(),
        "test::run should resolve oauth://test-loopback via CompositeStore: {result:?}"
    );
}

// ---------------- codex OAuth CLI surface ----------------

/// Write a `<xdg>/routectl/credentials.json` holding one record per
/// `(provider, email)` entry, with the `0o600` hygiene `OAuthStore::open`
/// enforces (it rejects group/other-readable files). The
/// `TokenRecord`/`AccountInfo` structs are `#[non_exhaustive]`, so tests
/// seed via raw JSON matching the v1 schema rather than struct literals --
/// the same approach the in-tree `test_command_resolves_oauth_ref_*` test
/// uses.
fn seed_credentials(xdg: &std::path::Path, providers: &[(&str, &str)]) {
    use std::time::{SystemTime, UNIX_EPOCH};
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut provider_map = serde_json::Map::new();
    for (provider, email) in providers {
        provider_map.insert(
            (*provider).to_string(),
            json!({
                "access_token": format!("seeded-access-{provider}"),
                "refresh_token": format!("seeded-refresh-{provider}"),
                "token_type": "Bearer",
                "expires_at_unix": now + 3600,
                "scopes": ["openid", "offline_access"],
                "account": { "email": email, "account_id": format!("acct-{provider}") },
                "obtained_at_unix": now
            }),
        );
    }
    let creds_json = json!({ "schema_version": 1, "providers": provider_map });
    let creds_path = xdg.join("routectl").join("credentials.json");
    std::fs::create_dir_all(creds_path.parent().unwrap()).expect("mkdir creds parent");
    std::fs::write(
        &creds_path,
        serde_json::to_vec_pretty(&creds_json).expect("serialize creds"),
    )
    .expect("write creds");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&creds_path, std::fs::Permissions::from_mode(0o600))
            .expect("chmod 0600");
    }
}

#[tokio::test]
async fn login_codex_print_url_is_refused_with_browser_only_message() {
    // Codex has no headless paste-the-code landing page, so --print-url
    // must fail fast (before opening the store or binding a socket) with
    // the browser-only guidance. Exit-non-zero is enforced by main.rs;
    // here we assert the command body returns the Auth error.
    let err = commands::login::run(
        "codex",
        /* print_url */ true,
        None,
        None,
        commands::login::ConfigSurface::Skip { rerun: None },
    )
    .await
    .expect_err("codex --print-url must be refused");
    match err {
        routectl_core::Error::Auth(msg) => {
            assert!(
                msg.contains("--print-url"),
                "expected --print-url refusal, got: {msg}"
            );
            assert!(
                msg.contains("browser"),
                "expected browser-flow guidance, got: {msg}"
            );
            assert!(
                msg.contains("1455"),
                "expected port-forward hint (1455), got: {msg}"
            );
        }
        other => panic!("expected Auth error, got: {other:?}"),
    }
}

#[tokio::test]
#[serial_test::serial]
async fn logout_codex_removes_seeded_record() {
    // logout operates entirely on the local credentials file (no
    // network), so a seeded codex record can be removed deterministically.
    let tmp = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", tmp.path());
    seed_credentials(tmp.path(), &[("codex", "dev@example.com")]);

    commands::logout::run("codex", None)
        .await
        .expect("logout codex should succeed against a seeded record");

    // The record must be gone: a second logout reports nothing to remove,
    // and whoami no longer sees any provider.
    commands::logout::run("codex", None)
        .await
        .expect("second logout codex is a no-op, not an error");
    let code = commands::whoami::run(None).await.expect("whoami ok");
    assert_eq!(code, 2, "store should be empty after logging out of codex");
}

#[tokio::test]
#[serial_test::serial]
async fn refresh_codex_without_record_reports_not_logged_in() {
    // `refresh codex` against an empty store must route through the
    // generic refresh path (proving codex is accepted, not rejected as an
    // unknown provider) and fail-fast with the actionable "login first"
    // hint BEFORE any network call -- force_refresh validates the
    // provider id, then short-circuits on the missing record.
    let tmp = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", tmp.path());

    let err = commands::refresh::run("codex", None, None)
        .await
        .expect_err("refresh codex with no record must error");
    match err {
        routectl_core::Error::StoredLogin(msg) => {
            assert!(
                !msg.contains("unknown oauth provider"),
                "codex must be a known provider, not rejected: {msg}"
            );
            assert!(
                msg.contains("routectl login codex"),
                "expected login-first guidance for codex, got: {msg}"
            );
        }
        other => panic!("expected Auth error, got: {other:?}"),
    }
}

#[tokio::test]
#[serial_test::serial]
async fn whoami_lists_both_anthropic_and_codex_when_present() {
    // whoami is provider-id-generic: with both records seeded it must
    // exit 0 (at least one provider logged in) and surface each provider
    // from the store. The email + account_id rendering is covered by the
    // command body; here we pin the multi-provider exit contract.
    let tmp = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", tmp.path());
    seed_credentials(
        tmp.path(),
        &[
            ("anthropic", "alice@example.com"),
            ("codex", "bob@example.com"),
        ],
    );

    let code = commands::whoami::run(None)
        .await
        .expect("whoami should not error with two providers seeded");
    assert_eq!(code, 0, "whoami must exit 0 when providers are logged in");

    // Cross-check the store sees both ids (whoami iterates exactly this
    // list). Re-opening via the same sandboxed XDG path is deterministic.
    let store = routectl_auth::OAuthStore::open_default()
        .await
        .expect("open seeded store");
    let ids: Vec<String> = store.list().await.into_iter().map(|(p, _)| p).collect();
    assert!(ids.contains(&"anthropic".to_string()), "got: {ids:?}");
    assert!(ids.contains(&"codex".to_string()), "got: {ids:?}");
}

#[tokio::test]
#[serial_test::serial]
async fn logout_label_removes_only_that_seat() {
    // `logout <provider> --label <name>` must remove ONLY the labeled
    // seat and leave the default seat intact.
    let tmp = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", tmp.path());
    seed_credentials(
        tmp.path(),
        &[
            ("anthropic", "default@example.com"),
            ("anthropic#seat-b", "seat-b@example.com"),
        ],
    );

    commands::logout::run("anthropic", Some("seat-b"))
        .await
        .expect("labeled logout should succeed");

    // The default seat survives; only seat-b is gone.
    let store = routectl_auth::OAuthStore::open_default()
        .await
        .expect("open store");
    let ids: Vec<String> = store.list().await.into_iter().map(|(p, _)| p).collect();
    assert_eq!(
        ids,
        vec!["anthropic"],
        "labeled logout must remove only the named seat, leaving the default: {ids:?}"
    );
}

#[tokio::test]
#[serial_test::serial]
async fn logout_no_label_removes_default_seat() {
    // `logout <provider>` (no label) must remove ONLY the default seat
    // and leave labeled seats intact -- a bare logout must not surprise an
    // operator who added a pool by wiping every seat.
    let tmp = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", tmp.path());
    seed_credentials(
        tmp.path(),
        &[
            ("anthropic", "default@example.com"),
            ("anthropic#seat-b", "seat-b@example.com"),
        ],
    );

    commands::logout::run("anthropic", None)
        .await
        .expect("default logout should succeed");

    // seat-b survives; only the default is gone.
    let store = routectl_auth::OAuthStore::open_default()
        .await
        .expect("open store");
    let ids: Vec<String> = store.list().await.into_iter().map(|(p, _)| p).collect();
    assert_eq!(
        ids,
        vec!["anthropic#seat-b"],
        "no-label logout must remove only the default seat, leaving labeled seats: {ids:?}"
    );
}

#[tokio::test]
#[serial_test::serial]
async fn whoami_lists_seats_grouped_by_provider() {
    // whoami must surface a provider's default seat AND its labeled seat,
    // each as its own block. Exit 0 (at least one seat logged in); the
    // store sees both keys whoami iterates.
    let tmp = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", tmp.path());
    seed_credentials(
        tmp.path(),
        &[
            ("anthropic", "default@example.com"),
            ("anthropic#seat-b", "seat-b@example.com"),
        ],
    );

    let code = commands::whoami::run(None)
        .await
        .expect("whoami should not error with a pooled provider");
    assert_eq!(code, 0, "whoami must exit 0 when seats are present");

    let store = routectl_auth::OAuthStore::open_default()
        .await
        .expect("open seeded store");
    let ids: Vec<String> = store.list().await.into_iter().map(|(p, _)| p).collect();
    assert_eq!(
        ids,
        vec!["anthropic", "anthropic#seat-b"],
        "store must hold both the default and labeled seat: {ids:?}"
    );
}

// ---------------- clap-layer provider validation ----------------
//
// These spawn the real `routectl` binary so the assertions exercise the
// clap `value_parser` wired off `known_provider_ids()` -- that validator
// lives in `main`, not in any `commands::*` function. Cargo exposes the
// freshly-built binary path via `CARGO_BIN_EXE_routectl`, so no extra
// dev-dependency (assert_cmd etc.) is needed.

/// Point `XDG_CONFIG_HOME` and `HOME` at `dir` and drop `APPDATA` and
/// `ROUTECTL_COOKIE_FILE`, so the spawned binary reads no real config folder,
/// credentials, old folder or cookie jar.
fn sandboxed<'a>(
    command: &'a mut std::process::Command,
    dir: &std::path::Path,
) -> &'a mut std::process::Command {
    command
        .env("XDG_CONFIG_HOME", dir)
        .env("HOME", dir)
        .env_remove("APPDATA")
        .env_remove("ROUTECTL_COOKIE_FILE")
}

/// Run `routectl <args...>` with a sandboxed (empty) XDG dir and HOME and
/// return `(exit_code, stderr)`. The sandbox keeps the spawned process from
/// reading the developer's real credentials.json or old config folder.
fn run_routectl(args: &[&str]) -> (i32, String) {
    let tmp = tempfile::tempdir().unwrap();
    let out = sandboxed(
        &mut std::process::Command::new(env!("CARGO_BIN_EXE_routectl")),
        tmp.path(),
    )
    .args(args)
    .output()
    .expect("spawn routectl binary");
    let code = out.status.code().unwrap_or(-1);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    (code, stderr)
}

/// Each row is an old `routectl catalog` invocation. All of them exit 2
/// with the pointer to the replacement surfaces, never clap's generic
/// unknown-command error.
#[test]
fn removed_catalog_command_exits_2_with_the_replacement_pointer() {
    let rows: &[(&str, &[&str])] = &[
        ("bare", &["catalog"]),
        ("import --yes", &["catalog", "import", "--yes"]),
        ("set with fields", &["catalog", "set", "x", "y"]),
        ("help flag", &["catalog", "--help"]),
    ];
    for (name, args) in rows {
        let (code, stderr) = run_routectl(args);
        assert_eq!(code, 2, "{name}: exit code; stderr: {stderr}");
        assert!(
            stderr.contains("`routectl prices refresh`") && stderr.contains("`[models.X.pricing]`"),
            "{name}: pointer missing; stderr: {stderr}"
        );
        assert!(
            !stderr.contains("unrecognized subcommand"),
            "{name}: clap's generic error leaked; stderr: {stderr}"
        );
    }
}

/// The removed command stays out of the top-level help, while the
/// replacement it points to is listed there.
#[test]
fn top_level_help_omits_catalog_and_lists_prices() {
    let tmp = tempfile::tempdir().unwrap();
    let out = sandboxed(
        &mut std::process::Command::new(env!("CARGO_BIN_EXE_routectl")),
        tmp.path(),
    )
    .arg("--help")
    .output()
    .expect("spawn routectl binary");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let commands: Vec<&str> = stdout
        .lines()
        .skip_while(|l| !l.starts_with("Commands:"))
        .skip(1)
        .take_while(|l| !l.trim().is_empty())
        .filter_map(|l| l.split_whitespace().next())
        .collect();

    assert!(out.status.success(), "--help exit: {:?}", out.status);
    assert!(
        commands.contains(&"prices"),
        "help lists no prices command: {stdout}"
    );
    assert!(
        !commands.contains(&"catalog"),
        "help lists the removed catalog command: {stdout}"
    );
}

#[test]
fn clap_rejects_unknown_login_provider_listing_valid_set() {
    // A made-up provider must be rejected by clap (exit 2) with an error
    // that lists the valid set -- both anthropic AND codex -- so the
    // operator sees every option, not a stale single entry.
    let (code, stderr) = run_routectl(&["login", "made-up-provider"]);
    assert_ne!(
        code, 0,
        "clap must reject an unknown provider; stderr: {stderr}"
    );
    assert!(
        stderr.contains("invalid value"),
        "expected clap invalid-value error, got: {stderr}"
    );
    assert!(
        stderr.contains("anthropic") && stderr.contains("codex"),
        "expected valid set to list anthropic and codex, got: {stderr}"
    );
}

#[test]
fn clap_accepts_codex_then_login_refuses_print_url() {
    // `login codex --print-url` must parse cleanly at the clap layer
    // (codex is an accepted value -- NO "invalid value" error) and then
    // exit non-zero from the runtime refusal with the browser-only
    // message. One spawn pins both contracts and stays fast (the refusal
    // fires before any socket/browser/network work).
    let (code, stderr) = run_routectl(&["login", "codex", "--print-url"]);
    assert!(
        !stderr.contains("invalid value"),
        "codex must be accepted by clap, not rejected: {stderr}"
    );
    assert_ne!(
        code, 0,
        "codex --print-url must exit non-zero; stderr: {stderr}"
    );
    assert!(
        stderr.contains("--print-url") && stderr.contains("browser"),
        "expected browser-only refusal message, got: {stderr}"
    );
}

#[test]
fn clap_accepts_codex_for_logout_and_refresh() {
    // logout/refresh must also accept codex at the clap layer. logout
    // against an empty store is a clean no-op (exit 0); refresh against an
    // empty store fails fast with a runtime error -- but neither is a clap
    // "invalid value" rejection, which is what this test pins.
    let (logout_code, logout_err) = run_routectl(&["logout", "codex"]);
    assert!(
        !logout_err.contains("invalid value"),
        "logout must accept codex: {logout_err}"
    );
    assert_eq!(
        logout_code, 0,
        "logout of empty store is a no-op: {logout_err}"
    );

    let (_refresh_code, refresh_err) = run_routectl(&["refresh", "codex"]);
    assert!(
        !refresh_err.contains("invalid value"),
        "refresh must accept codex: {refresh_err}"
    );
}

#[test]
fn clap_accepts_label_flag_for_seat_commands() {
    // `--label` must parse cleanly on logout (and by extension login /
    // refresh, which share the same flag wiring). A labeled logout against
    // an empty store is a clean no-op (exit 0), NOT a clap rejection.
    let (code, stderr) = run_routectl(&["logout", "anthropic", "--label", "seat-b"]);
    assert!(
        !stderr.contains("unexpected argument") && !stderr.contains("invalid value"),
        "--label must be an accepted flag: {stderr}"
    );
    assert_eq!(
        code, 0,
        "labeled logout of empty store is a no-op: {stderr}"
    );
}

#[test]
fn empty_label_is_rejected_at_runtime() {
    // An empty `--label` parses at the clap layer (it is a String) but the
    // command body rejects it with a clear, secret-free message and a
    // non-zero exit, mirroring the SecretRef parser's empty-label rule.
    let (code, stderr) = run_routectl(&["logout", "anthropic", "--label", "   "]);
    assert_ne!(code, 0, "whitespace-only label must be rejected: {stderr}");
    assert!(
        stderr.contains("--label must not be empty"),
        "expected empty-label guidance, got: {stderr}"
    );
}

// -- did-you-mean enhancer, surfaced through the two CLI entry points that
// funnel through the shared config loader (`server::load_effective_config`
// -> `routectl_router::parse_config`). The hot-reload surface is covered in
// tests/hot_reload.rs. All three share the one parse funnel, so an unknown
// field's suggestion reaches every subcommand for free.

/// `routectl config check` against a config carrying an unknown field must
/// fail with the enhanced parse error: serde's `unknown field` message
/// plus the `did you mean` hint naming the closest real field.
#[test]
fn config_check_surfaces_did_you_mean_for_unknown_field() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    std::fs::write(
        &config_path,
        format!("version = {CURRENT}\n[server]\nprt = 8080\n"),
    )
    .unwrap();
    let path = config_path.to_str().unwrap();

    let (code, stderr) = run_routectl(&["--config", path, "config", "check"]);
    assert_ne!(code, 0, "an unknown field must fail config check: {stderr}");
    assert!(
        stderr.contains("did you mean `port`?"),
        "expected a did-you-mean suggestion on config check, got: {stderr}"
    );
}

/// Serve cold start against the same unknown-field config fails hard at the
/// pre-bind config load, carrying the same enhanced message. Proves the
/// suggestion rides the startup path, not just the offline check.
#[test]
fn serve_cold_start_surfaces_did_you_mean_for_unknown_field() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    std::fs::write(
        &config_path,
        format!("version = {CURRENT}\n[server]\nprt = 8080\n"),
    )
    .unwrap();
    let path = config_path.to_str().unwrap();

    let (code, stderr) = run_routectl(&["--config", path, "serve"]);
    assert_ne!(
        code, 0,
        "an unknown field must abort serve cold start: {stderr}"
    );
    assert!(
        stderr.contains("did you mean `port`?"),
        "expected a did-you-mean suggestion on serve cold start, got: {stderr}"
    );
}

/// `config check` and `serve` refuse an unknown key by its name and table and
/// print no part of its value, whatever shape the value has. The provider row
/// is the entry whose own diagnostic points at the table header.
#[test]
fn an_unknown_key_is_refused_by_name_and_table_without_its_value() {
    const SECRET: &str = "sk-live-PLANTED42";
    let provider = "[providers.p]\nformat = \"openai-chat\"\n\
                    base_url = \"http://127.0.0.1:1\"\ncredential = \"env://K\"\n\
                    auth = \"bearer\"\n";
    let tables = [
        ("[retry]\n", "unknown key `max_atempts` in `[retry]`"),
        (provider, "unknown key `max_atempts` in `[providers.p]`"),
    ];
    let values = [
        format!("\"{SECRET}\""),
        format!("{{ inner = \"{SECRET}\" }}"),
        format!("[\"{SECRET}\"]"),
    ];

    for (table, expected) in tables {
        for value in &values {
            let dir = tempfile::tempdir().unwrap();
            let config_path = dir.path().join("config.toml");
            let text = format!("version = {CURRENT}\n{table}max_atempts = {value}\n");
            std::fs::write(&config_path, text).unwrap();
            let path = config_path.to_str().unwrap();

            for command in [&["config", "check"][..], &["serve"][..]] {
                let args = [&["--config", path], command].concat();
                let (code, stdout, stderr) = run_routectl_full(&args);

                assert_ne!(code, 0, "{command:?}: {stderr}");
                assert!(stderr.contains(expected), "{command:?}: {stderr}");
                assert!(!stdout.contains(SECRET), "{command:?}: {stdout}");
                assert!(!stderr.contains(SECRET), "{command:?}: {stderr}");
            }
        }
    }
}

/// An unknown key shaped like a secret is not printed by any command that
/// reads the config; its table and line still are.
#[test]
fn an_unknown_key_shaped_like_a_secret_is_withheld() {
    let key_ref = common::file_ref("test-key");
    let commands: [&[&str]; 5] = [
        &["config", "check"],
        &["serve"],
        &["config", "set", "server.port", "8080"],
        &["init", "--yes"],
        &[
            "provider",
            "add",
            "--name",
            "x",
            "--format",
            "openai-chat",
            "--base-url",
            "http://127.0.0.1:1",
            "--secret-ref",
            &key_ref,
        ],
    ];
    let keys = [
        ("sk-live-ABC_123", "ABC_123"),
        ("deadbeef0123456789abcdef", "deadbeef"),
        ("\"literal:sk.live\"", "sk.live"),
    ];
    for (key, secret) in keys {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        let text = format!("version = {CURRENT}\n[retry]\n{key} = \"PLANTEDVALUE\"\n");
        std::fs::write(&config_path, &text).unwrap();
        let path = config_path.to_str().unwrap();

        for command in commands {
            let args = [&["--config", path], command].concat();
            let (code, stdout, stderr) = run_routectl_full(&args);

            assert_ne!(code, 0, "{command:?}: {stderr}");
            assert!(
                stderr.contains("unknown key (name withheld) in `[retry]`"),
                "{command:?}: {stderr}"
            );
            assert!(stderr.contains("line 3"), "{command:?}: {stderr}");
            for output in [&stdout, &stderr] {
                assert!(!output.contains(secret), "{command:?}: {output}");
                assert!(!output.contains("PLANTEDVALUE"), "{command:?}: {output}");
            }
        }
        assert_eq!(std::fs::read_to_string(&config_path).unwrap(), text);
    }
}

/// A retired `[retry]` key keeps its own guidance, also beside an unknown one.
#[test]
fn a_retired_retry_key_is_refused_by_its_own_message() {
    for key in ["retry_allowlist", "retry_denylist"] {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        let text = format!("version = {CURRENT}\n[retry]\nmax_atempts = 1\n{key} = [500]\n");
        std::fs::write(&config_path, text).unwrap();
        let path = config_path.to_str().unwrap();
        let expected = routectl_router::retired_key_message(&format!("retry.{key}"))
            .expect("the key has a retired row");

        let (code, stderr) = run_routectl(&["--config", path, "config", "check"]);

        assert_ne!(code, 0, "{stderr}");
        assert!(stderr.contains(&expected), "{stderr}");
        assert!(!stderr.contains("unknown"), "{stderr}");
    }
}

/// Run `routectl <args...>` with a sandboxed (empty) XDG dir and HOME and
/// return `(exit_code, stdout, stderr)`. `check`'s rendered error list prints to
/// stdout; [`run_routectl`] captures only stderr, so this variant is used
/// where the assertion needs the stdout report.
fn run_routectl_full(args: &[&str]) -> (i32, String, String) {
    let tmp = tempfile::tempdir().unwrap();
    let out = sandboxed(
        &mut std::process::Command::new(env!("CARGO_BIN_EXE_routectl")),
        tmp.path(),
    )
    .args(args)
    .output()
    .expect("spawn routectl binary");
    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    (code, stdout, stderr)
}

/// `config check` is the SHOWCASE validation surface: against a config that
/// PARSES but is semantically invalid (a reserved `[retry.classes] feature-unsupported`
/// override), the real binary must exit non-zero AND render the full
/// error list with the source-line prefix -- not abort on the load-time
/// fail-fast gate that would print only the first plain error. The current
/// `version` stamp keeps the file loadable so the block stays on its written
/// line.
#[test]
fn config_check_renders_source_line_for_semantically_invalid_config() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    // The reserved class block is line 3 (version, blank line, then header).
    std::fs::write(
        &config_path,
        format!("version = {CURRENT}\n\n[retry.classes]\nfeature-unsupported = 1\n"),
    )
    .unwrap();
    let path = config_path.to_str().unwrap();

    let (code, stdout, stderr) = run_routectl_full(&["--config", path, "config", "check"]);
    assert_ne!(
        code, 0,
        "a semantically-invalid config must fail check; stdout: {stdout}, stderr: {stderr}"
    );
    assert!(
        stdout.contains("(line 3): ") && stdout.contains("[retry.classes] feature-unsupported"),
        "expected the reserved-class error rendered with its source line, got stdout: {stdout}"
    );
}

/// The same semantically-invalid config must still be rejected fail-fast by
/// `serve` cold start: the load-time validation gate is unchanged for every
/// caller other than `check`. Serve surfaces the FIRST error plainly (no
/// `config check:` report, no line-prefixed multi-error list).
#[test]
fn serve_rejects_semantically_invalid_config_fail_fast() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    std::fs::write(
        &config_path,
        format!("version = {CURRENT}\n\n[retry.classes]\nfeature-unsupported = 1\n"),
    )
    .unwrap();
    let path = config_path.to_str().unwrap();

    let (code, stdout, stderr) = run_routectl_full(&["--config", path, "serve"]);
    assert_ne!(
        code, 0,
        "serve must reject the semantically-invalid config; stdout: {stdout}, stderr: {stderr}"
    );
    let combined = format!("{stdout}{stderr}");
    assert!(
        combined.contains("[retry.classes] feature-unsupported"),
        "expected the reserved-class error surfaced, got stdout: {stdout}, stderr: {stderr}"
    );
    assert!(
        !combined.contains("config check:"),
        "serve must not run the check report, got stdout: {stdout}, stderr: {stderr}"
    );
}

// -- What `config check` and `config show` print for an `env://` reference:
// the name when it is an environment variable name, else one fixed phrase.

/// A value built at runtime that is not an environment variable name.
fn planted_non_name() -> String {
    format!("fake-not-a-name-{}", "SENTINEL0000")
}

/// Write a config whose routed provider reads its key from `env://{var}`.
fn write_env_ref_config(dir: &std::path::Path, var: &str) -> std::path::PathBuf {
    let config_path = dir.join("config.toml");
    std::fs::write(
        &config_path,
        format!(
            "version = {CURRENT}\n\
             [providers.envref]\n\
             format = \"openai-chat\"\n\
             base_url = \"http://127.0.0.1:1/v1\"\n\
             credential = \"env://{var}\"\n\
             auth = \"bearer\"\n\
             [models.m]\n\
             provider = \"envref\"\n\
             upstream = \"gpt-4o\"\n\
             [aliases]\n\
             default = \"m\"\n"
        ),
    )
    .expect("write config");
    config_path
}

/// Run `routectl --config <config> <args...>` with `var` absent from the
/// environment and the default log filter, returning stdout + stderr.
fn env_ref_command_output(var: &str, args: &[&str]) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let config_path = write_env_ref_config(tmp.path(), var);
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_routectl"));
    sandboxed(&mut command, tmp.path())
        .env_remove("ROUTECTL_LOG")
        .arg("--config")
        .arg(&config_path)
        .args(args);
    if var.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        command.env_remove(var);
    }
    let out = command.output().expect("spawn routectl binary");
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

const NOT_A_NAME: &str = "a value that is not an environment variable name";

#[test]
fn config_check_and_show_never_print_an_env_value_that_is_not_a_name() {
    let planted = planted_non_name();
    for (row, args) in [
        ("check", &["config", "check"][..]),
        ("show", &["config", "show"][..]),
    ] {
        let output = env_ref_command_output(&planted, args);

        assert!(
            !output.contains(&planted),
            "row `{row}` printed the value: {output}"
        );
        assert!(
            output.contains(NOT_A_NAME),
            "row `{row}` lacks the fixed phrase: {output}"
        );
    }
}

#[test]
fn config_check_and_show_print_a_conforming_env_name() {
    for name in [
        "ROUTECTL_TEST_CONFORMING_NAME",
        "routectl_test_lowercase_name",
    ] {
        for (row, args) in [
            ("check", &["config", "check"][..]),
            ("show", &["config", "show"][..]),
        ] {
            let output = env_ref_command_output(name, args);

            assert!(
                output.contains(name),
                "row `{row}` / `{name}`: name missing: {output}"
            );
            assert!(
                !output.contains(NOT_A_NAME),
                "row `{row}` / `{name}`: phrase used for a name: {output}"
            );
        }
    }
}

/// `routectl config show <extra>` over a config holding `text`, as
/// (exit code, stdout, stderr).
fn config_show(text: &str, extra: &[&str]) -> (i32, String, String) {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("config.toml");
    std::fs::write(&path, text).expect("write config");
    let mut args = vec!["--config", path.to_str().unwrap(), "config", "show"];
    args.extend(extra);
    run_routectl_with_xdg(tmp.path(), &args)
}

#[test]
fn config_show_prints_an_oauth_ref_only_when_it_names_a_known_login() {
    const PLANTED: &str = "sk-live-FAKE42";
    let config = |account: &str, token: &str| {
        format!(
            "version = {}\n[server.auth]\ntokens = [\"{token}\"]\n\
             [providers.c]\nformat = \"openai-responses\"\n\
             base_url = \"https://chatgpt.com/backend-api/codex\"\n\
             credential = \"oauth://codex\"\nauth = \"bearer\"\n\
             account_id_ref = \"{account}\"\n\
             [models.m]\nprovider = \"c\"\nupstream = \"u\"\n",
            routectl_router::CURRENT_CONFIG_VERSION
        )
    };
    let good = "oauth://codex#work";

    for malformed in [format!("oauth://{PLANTED}#"), format!("oauth://#{PLANTED}")] {
        for (slot, text) in [
            ("account_id_ref", config(&malformed, good)),
            ("listener token", config(good, &malformed)),
        ] {
            for (extra, copies) in [(&[][..], 1), (&["--effective"][..], 2)] {
                let (code, stdout, stderr) = config_show(&text, extra);

                let row = format!("{slot} `{malformed}` {extra:?}: {stdout} / {stderr}");
                assert_eq!(code, 0, "{row}");
                assert!(!format!("{stdout}{stderr}").contains(PLANTED), "{row}");
                assert_eq!(
                    stdout.matches("oauth://[REDACTED]").count(),
                    copies,
                    "{row}"
                );
                assert_eq!(stdout.matches(good).count(), copies, "{row}");
            }
        }
    }
}

#[test]
fn config_show_names_the_key_of_a_wrong_type_line_only_when_it_is_showable() {
    let withheld_in = |table: &str| {
        format!(
            "value rejected (type/value mismatch) in table `{table}`; the key is not shown, in \
             case it is a secret"
        )
    };
    let in_providers = withheld_in("providers");
    let in_models = withheld_in("models");
    let in_aliases = withheld_in("aliases");
    let rows = [
        ("[providers]\nsk-live-FAKE42 = 5\n", in_providers.as_str()),
        ("[aliases]\nsk-live-FAKE42 = 5\n", in_aliases.as_str()),
        ("[aliases]\nclaude-opus-5-5 = 5\n", in_aliases.as_str()),
        (
            "[aliases]\nheavy = 5\n",
            "value rejected for field `heavy` (type/value mismatch)",
        ),
        (
            "[models]\nsk-live-FAKE42.context_window = \"x\"\n",
            in_models.as_str(),
        ),
        (
            "[models.claude-opus-5-5]\ncontext_window = \"x\"\n",
            "value rejected for field `context_window` (type/value mismatch)",
        ),
        (
            "[models.\"sk.live-FAKE42\"]\n\"context_window\" = \"x\"\n",
            in_models.as_str(),
        ),
        (
            "server.auth.tokens = [\n  5, # sk-live-FAKE42\n]\n",
            "value rejected (type/value mismatch) in table `server.auth`",
        ),
        (
            "\n[[models.sk-live-FAKE42]]\nprovider = \"p\"\n",
            "value rejected (type/value mismatch) in table `models`",
        ),
        (
            "\n[[aliases]]\nsk-live-FAKE42 = 5\n",
            "value rejected (type/value mismatch)",
        ),
        (
            "[providers.sk-live-FAKE42]\nformat = 5\n",
            "value rejected for field `format` (type/value mismatch)",
        ),
        (
            "[providers]\nsk-live-FAKE42.format = 5\n",
            in_providers.as_str(),
        ),
        (
            "\n\"server\" = \"sk-live-FAKE42\"\n",
            "value rejected (type/value mismatch); the key is not shown, in case it is a secret",
        ),
        (
            "[retry]\nmax_attempts = \"x\"\n",
            "value rejected for field `max_attempts` (type/value mismatch)",
        ),
        (
            "[retry.classes]\nserver-error = \"x\"\n",
            "value rejected for field `server-error` (type/value mismatch)",
        ),
    ];

    for (line, expected) in rows {
        let text = format!(
            "version = {}\n{line}",
            routectl_router::CURRENT_CONFIG_VERSION
        );
        let (code, stdout, stderr) = config_show(&text, &[]);

        assert_eq!(code, 1, "{line}: {stdout} / {stderr}");
        assert!(stderr.contains("at line 3, column "), "{line}: {stderr}");
        assert_eq!(stderr.lines().last(), Some(expected), "{line}: {stderr}");
        for name in ["FAKE42", "claude-opus-5-5"] {
            assert!(
                !format!("{stdout}{stderr}").contains(name),
                "{line}: {stdout} / {stderr}"
            );
        }
    }
}

// -- `config check`'s informational OAuth seat-pool block. Spawned through
// the real binary so the assertions cover what an operator actually reads,
// including the exit code the block must never move.

/// Run `routectl <args...>` with `XDG_CONFIG_HOME` and `HOME` pointed at
/// `xdg` (so a seeded credentials.json is visible and no real old config
/// folder is) and return `(exit_code, stdout, stderr)`.
fn run_routectl_with_xdg(xdg: &std::path::Path, args: &[&str]) -> (i32, String, String) {
    let out = sandboxed(
        &mut std::process::Command::new(env!("CARGO_BIN_EXE_routectl")),
        xdg,
    )
    .args(args)
    .output()
    .expect("spawn routectl binary");
    let code = out.status.code().unwrap_or(-1);
    (
        code,
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Write a config whose single provider entry resolves through `ref_uri`.
fn write_oauth_config(dir: &std::path::Path, ref_uri: &str) -> std::path::PathBuf {
    let config_path = dir.join("config.toml");
    std::fs::write(
        &config_path,
        format!(
            "version = {CURRENT}\n\
             [providers.managed]\n\
             format = \"anthropic-messages\"\n\
             base_url = \"https://api.anthropic.com\"\n\
             credential = \"{ref_uri}\"\n\
             auth = \"bearer\"\n"
        ),
    )
    .expect("write config");
    config_path
}

/// A bare ref on a standalone entry pins the DEFAULT seat: the stored
/// labelled sibling is NOT claimed by it, and no strategy applies.
#[test]
fn config_check_reports_the_default_seat_for_a_bare_ref() {
    let tmp = tempfile::tempdir().unwrap();
    seed_credentials(
        tmp.path(),
        &[
            ("anthropic", "default@example.com"),
            ("anthropic#seat-b", "seat-b@example.com"),
        ],
    );
    let config_path = write_oauth_config(tmp.path(), "oauth://anthropic");
    let path = config_path.to_str().unwrap();

    let (code, stdout, stderr) =
        run_routectl_with_xdg(tmp.path(), &["--config", path, "config", "check"]);

    assert_eq!(code, 0, "seat block is informational: {stdout} / {stderr}");
    assert!(
        stdout.contains("oauth seat pools:"),
        "expected the seat-pool block header, got: {stdout}"
    );
    assert!(
        stdout.contains(
            "managed: ref oauth://anthropic pins the default seat; \
             seat_selection not applicable to a single-seat ref"
        ),
        "expected the default-seat wording, got: {stdout}"
    );
    assert!(
        !stdout.contains("seat-b"),
        "a bare ref must not claim a labelled sibling, got: {stdout}"
    );
}

/// A `[pools.<name>]` block renders as ONE line naming its members, their
/// seats, the strategy and the growth marker -- and its members do not also
/// render as standalone rows.
#[test]
fn config_check_reports_a_named_pool_with_its_members_and_strategy() {
    let tmp = tempfile::tempdir().unwrap();
    seed_credentials(
        tmp.path(),
        &[
            ("anthropic", "default@example.com"),
            ("anthropic#seat-b", "seat-b@example.com"),
        ],
    );
    let config_path = tmp.path().join("config.toml");
    std::fs::write(
        &config_path,
        format!(
            "version = {CURRENT}\n\
             [providers.anthropic-default]\n\
             format = \"anthropic-messages\"\n\
             base_url = \"https://api.anthropic.com\"\n\
             credential = \"oauth://anthropic\"\n\
             auth = \"bearer\"\n\
             [providers.anthropic-seat-b]\n\
             format = \"anthropic-messages\"\n\
             base_url = \"https://api.anthropic.com\"\n\
             credential = \"oauth://anthropic#seat-b\"\n\
             auth = \"bearer\"\n\
             [pools.anthropic]\n\
             members = [\"anthropic-default\", \"anthropic-seat-b\"]\n\
             seat_selection = \"fill-first\"\n\
             accepts_new_logins = true\n"
        ),
    )
    .expect("write pooled config");
    let path = config_path.to_str().unwrap();

    let (code, stdout, stderr) =
        run_routectl_with_xdg(tmp.path(), &["--config", path, "config", "check"]);

    assert_eq!(code, 0, "seat block is informational: {stdout} / {stderr}");
    assert!(
        stdout.contains(
            "pool `anthropic` has 2 members \
             (anthropic-default=default, anthropic-seat-b=seat-b); \
             seat_selection fill-first; accepts new logins: yes"
        ),
        "expected the pool line, got: {stdout}"
    );
    assert!(
        !stdout.contains("anthropic-default: ref"),
        "a pool member must not also render a standalone row, got: {stdout}"
    );
}

/// Negative control for the block above: the fixture's token material,
/// account identity, and store path must never reach check's stdout. The
/// seat LABEL does (asserted in the test above), which is what proves this
/// scan can bite.
#[test]
fn config_check_seat_block_leaks_no_credential_material() {
    let tmp = tempfile::tempdir().unwrap();
    seed_credentials(tmp.path(), &[("anthropic", "leaky@example.com")]);
    let config_path = write_oauth_config(tmp.path(), "oauth://anthropic");
    let path = config_path.to_str().unwrap();

    let (_code, stdout, _stderr) =
        run_routectl_with_xdg(tmp.path(), &["--config", path, "config", "check"]);

    for sentinel in [
        "seeded-access-anthropic",
        "seeded-refresh-anthropic",
        "acct-anthropic",
        "leaky@example.com",
        "credentials.json",
    ] {
        assert!(
            !stdout.contains(sentinel),
            "credential-adjacent material leaked ({sentinel}): {stdout}"
        );
    }
}

/// No credentials file under a perfectly valid config dir opens as an EMPTY
/// store, which is an accurate answer ("nothing logged in") rather than an
/// unknown one.
#[test]
fn config_check_reports_no_stored_seats_for_an_empty_store() {
    let tmp = tempfile::tempdir().unwrap();
    let config_path = write_oauth_config(tmp.path(), "oauth://anthropic");
    let path = config_path.to_str().unwrap();

    let (code, stdout, stderr) =
        run_routectl_with_xdg(tmp.path(), &["--config", path, "config", "check"]);

    assert_eq!(
        code, 0,
        "an empty store is not a failure: {stdout} / {stderr}"
    );
    assert!(
        stdout
            .contains("ref oauth://anthropic pins the default seat (no stored credential for it)"),
        "expected the empty-store wording, got: {stdout}"
    );
}

/// With neither `HOME` nor `XDG_CONFIG_HOME` set the store cannot be opened
/// at all: presence renders unknown, no path is disclosed, and check still
/// exits 0.
#[test]
fn config_check_reports_unknown_seat_presence_when_the_store_cannot_open() {
    let tmp = tempfile::tempdir().unwrap();
    let config_path = write_oauth_config(tmp.path(), "oauth://anthropic");
    let path = config_path.to_str().unwrap();

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_routectl"))
        .args(["--config", path, "config", "check"])
        .env_remove("HOME")
        .env_remove("USERPROFILE")
        .env_remove("XDG_CONFIG_HOME")
        .output()
        .expect("spawn routectl binary");
    let stdout = String::from_utf8_lossy(&out.stdout);

    assert_eq!(
        out.status.code(),
        Some(0),
        "an unreadable store must not fail check: {stdout}"
    );
    // Scoped to the block's own line: the secret-ref resolution WARNING that
    // follows legitimately names the store file, and that message is the auth
    // layer's, not this block's.
    let block_line = stdout
        .lines()
        .find(|line| line.contains("ref oauth://anthropic"))
        .expect("the seat-pool block renders one line for the ref");
    assert!(
        block_line.contains("store presence unknown - credential store unavailable"),
        "expected the unknown-presence wording, got: {block_line}"
    );
    assert!(
        !block_line.contains("credentials.json"),
        "the block must disclose no storage path, got: {block_line}"
    );
}

/// An api-key-only config carries no `oauth://` ref, so the whole block --
/// header included -- is suppressed.
#[test]
fn config_check_omits_the_seat_block_without_any_oauth_ref() {
    let tmp = tempfile::tempdir().unwrap();
    let config_path = tmp.path().join("config.toml");
    std::fs::write(
        &config_path,
        format!(
            "version = {CURRENT}\n\
             [providers.plain]\n\
             format = \"openai-chat\"\n\
             base_url = \"https://example.invalid\"\n\
             credential = \"env://ROUTECTL_TEST_KEY\"\n\
             auth = \"bearer\"\n"
        ),
    )
    .unwrap();
    let path = config_path.to_str().unwrap();

    let (_code, stdout, _stderr) =
        run_routectl_with_xdg(tmp.path(), &["--config", path, "config", "check"]);

    assert!(
        !stdout.contains("oauth seat pools"),
        "no oauth ref must mean no header noise, got: {stdout}"
    );
}

// -- centralized config-validation suite: the shared ordered function is
// wired into every config surface, so the SAME bad configs are rejected on
// all four caller paths (config check, test, prompt-size, serve pre-parse
// gate). These pin the no-fork acceptance from the centralization work.

/// Alias pointing at a nickname that is neither a `[models]` entry nor
/// another alias key (`validate_alias_chain_targets`).
fn cfg_unknown_alias_target() -> Config {
    toml::from_str("[aliases]\nfast = \"ghost\"\n").expect("fixture must parse")
}

/// The reserved `[retry.classes] feature-unsupported` count
/// (`validate_class_policy`).
fn cfg_reserved_class_override() -> Config {
    toml::from_str("[retry.classes]\nfeature-unsupported = 1\n").expect("fixture must parse")
}

/// `[aliases]` text for `d0 -> d1 -> ... -> d{edges} -> {model}`: `edges`
/// alias edges below `d0`.
fn nested_aliases(edges: usize, model: &str) -> String {
    let mut text = String::from("[aliases]\n");
    for i in 0..edges {
        text.push_str(&format!("d{i} = \"d{}\"\n", i + 1));
    }
    text.push_str(&format!("d{edges} = \"{model}\"\n"));
    text
}

/// One alias edge over the nesting limit (`validate_alias_chain_targets`),
/// with every target known.
fn cfg_alias_nested_too_deep() -> Config {
    toml::from_str(&format!(
        "[providers.p]\nformat = \"openai-chat\"\nbase_url = \"http://127.0.0.1:1\"\n\
         credential = \"env://ROUTECTL_TEST_KEY\"\nauth = \"bearer\"\n\
         [models.m]\nprovider = \"p\"\nupstream = \"u\"\n{}",
        nested_aliases(9, "m")
    ))
    .expect("fixture must parse")
}

/// `config check` through the real binary accepts eight nested alias edges
/// and refuses nine, naming the alias, its line and the limit.
#[test]
fn config_check_refuses_nine_nested_alias_edges_and_accepts_eight() {
    let run = |edges: usize| {
        let tmp = tempfile::tempdir().unwrap();
        let config_path = tmp.path().join("config.toml");
        let key_ref = routectl_testkit::secret_file_ref("test-key");
        std::fs::write(
            &config_path,
            format!(
                "version = {CURRENT}\n\
                 [providers.p]\nformat = \"openai-chat\"\n\
                 base_url = \"http://127.0.0.1:1\"\ncredential = \"{key_ref}\"\n\
                 auth = \"bearer\"\n\
                 [models.m]\nprovider = \"p\"\nupstream = \"u\"\n{}",
                nested_aliases(edges, "m")
            ),
        )
        .unwrap();
        run_routectl_with_xdg(
            tmp.path(),
            &["--config", config_path.to_str().unwrap(), "config", "check"],
        )
    };

    let (accepted, stdout, stderr) = run(8);
    assert_eq!(accepted, 0, "stdout: {stdout}\nstderr: {stderr}");

    let (refused, stdout, stderr) = run(9);
    let output = format!("{stdout}\n{stderr}");
    assert_ne!(refused, 0, "{output}");
    assert!(
        output.contains(
            "(line 11): config: alias `d0`: nested 9 aliases deep, over the limit of 8: d0 -> d1"
        ),
        "{output}"
    );
}

fn bad_config_fixtures() -> Vec<(&'static str, Config)> {
    vec![
        ("unknown-alias-target", cfg_unknown_alias_target()),
        ("reserved-class-override", cfg_reserved_class_override()),
        ("alias-nested-too-deep", cfg_alias_nested_too_deep()),
    ]
}

#[tokio::test]
async fn config_check_rejects_each_centralized_bad_config() {
    for (name, config) in bad_config_fixtures() {
        match commands::config::check(&config, None).await {
            Err(routectl_core::Error::Config(_)) => {}
            Ok(()) => panic!("config check must reject `{name}`"),
            Err(other) => panic!("expected Config error for `{name}`, got: {other:?}"),
        }
    }
}

#[tokio::test]
async fn test_command_rejects_each_centralized_bad_config() {
    for (name, config) in bad_config_fixtures() {
        match commands::test::run(config, "fast", "Hi.").await {
            Err(routectl_core::Error::Config(_)) => {}
            Ok(()) => panic!("test command must reject `{name}` before dispatch"),
            Err(other) => panic!("expected Config error for `{name}`, got: {other:?}"),
        }
    }
}

#[test]
fn prompt_size_rejects_each_centralized_bad_config() {
    use routectl_cli::commands::prompt_size;
    use std::path::Path;

    // Validation runs before the request fixture is read, so a
    // non-existent path never matters -- the bad config fails first.
    let missing = Path::new("/nonexistent/request.json");

    for (name, config) in bad_config_fixtures() {
        match prompt_size::run(config, "fast", missing) {
            Err(routectl_core::Error::Config(_)) => {}
            Ok(()) => panic!("prompt-size must reject `{name}` before reading the fixture"),
            Err(other) => panic!("expected Config error for `{name}`, got: {other:?}"),
        }
    }
}

// -- semantic-error source-line rendering (config check's richer renderer).
// The rendered error/warning lines are printed by `check`; `validation_report`
// exposes the same rendering without the secret-store IO so it is testable.

/// A `[retry.classes] feature-unsupported` reserved-class error must be
/// prefixed with the source line the block sits on when the raw config text
/// is available.
#[test]
fn validation_report_prefixes_semantic_error_with_source_line() {
    // The reserved class block is the 4th line (header, blank line, then it).
    let raw = "[server]\nhost = \"127.0.0.1\"\n\n[retry.classes]\nfeature-unsupported = 1\n";
    let config: Config = toml::from_str(raw).expect("fixture must parse");

    let report = commands::config::validation_report(&config, Some(raw));

    let retry_err = report
        .errors
        .iter()
        .find(|e| e.contains("[retry.classes] feature-unsupported"))
        .expect("the reserved-class error must be reported");
    assert!(
        retry_err.starts_with("(line 4): "),
        "expected a source-line prefix, got: {retry_err}"
    );
}

/// When the derived key/path cannot be located in the supplied text, the
/// renderer keeps the plain message rather than inventing a line number.
#[test]
fn validation_report_falls_back_to_plain_when_path_not_locatable() {
    // The reserved-class error derives the path `retry.classes`,
    // but the text handed to the report carries no such table -- locate returns
    // None and the message stays plain.
    let cfg_raw = "[retry.classes]\nfeature-unsupported = 1\n";
    let config: Config = toml::from_str(cfg_raw).expect("fixture must parse");
    let unrelated_raw = "[server]\nhost = \"127.0.0.1\"\n";

    let report = commands::config::validation_report(&config, Some(unrelated_raw));

    let retry_err = report
        .errors
        .iter()
        .find(|e| e.contains("[retry.classes] feature-unsupported"))
        .expect("the reserved-class error must be reported");
    assert!(
        !retry_err.starts_with("(line "),
        "expected a plain fallback with no line prefix, got: {retry_err}"
    );
    assert!(
        retry_err.starts_with("config: [retry.classes] feature-unsupported"),
        "expected the bare validator message, got: {retry_err}"
    );
}

/// `refresh` is WRITE-FREE by construction: it takes no config path, so it
/// cannot reach `config.toml` at all. Pinned behaviorally (a refresh run
/// beside a config file leaves it byte-identical) because the auto-surface
/// landing on `login` makes "which credential commands write config" a
/// question a reader now has to ask.
#[tokio::test]
#[serial_test::serial]
async fn refresh_leaves_a_neighbouring_config_byte_identical() {
    // Arrange: a config file where a writer would find it.
    let tmp = tempfile::tempdir().expect("tempdir");
    let config_dir = tmp.path().join("routectl");
    std::fs::create_dir_all(&config_dir).expect("mkdir");
    let config_path = config_dir.join("config.toml");
    let body = format!(
        "version = {}\n\
         [providers.anthropic-default]\n\
         format = \"anthropic-messages\"\n\
         base_url = \"https://api.anthropic.com\"\n\
         credential = \"oauth://anthropic\"\n\
         auth = \"bearer\"\n",
        routectl_router::CURRENT_CONFIG_VERSION
    );
    std::fs::write(&config_path, &body).expect("write config");
    let before = std::fs::read(&config_path).expect("read config");

    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", tmp.path());

    // Act: no credential record, so the refresh fails -- the point is what
    // it did NOT touch on the way.
    let outcome = commands::refresh::run("anthropic", None, None).await;

    // Assert
    assert!(outcome.is_err(), "refresh without a record must error");
    assert_eq!(
        std::fs::read(&config_path).expect("read config"),
        before,
        "refresh must never write config.toml"
    );
}

#[test]
fn clap_accepts_yes_on_login() {
    // `--yes` skips the auto-surface's confirmation PROMPT (never the
    // printed delta). Pinned at the clap layer because nothing else can
    // reach it: exercising the flag itself needs a completed OAuth flow.
    // `--help` parses the whole subcommand definition, so a missing flag
    // shows up in its output without running any part of the login.
    let (code, stdout, stderr) = run_routectl_full(&["login", "--help"]);
    assert_eq!(code, 0, "login --help must parse; stderr: {stderr}");
    assert!(
        stdout.contains("--yes"),
        "`--yes` must be a documented login flag: {stdout}"
    );
}

// -- the high-consequence confirmation under an open-but-silent stdin. Only
// a real subprocess can hold a pipe open WITHOUT ever sending a line or EOF,
// which is the automation shape (a wrapper that pipes stdin from a process
// producing nothing) an EOF-stdin in-process test cannot reproduce.

/// A config at the current version carrying two providers: `fast`, whose
/// `base_url` a `config set` can repoint, and an unreferenced `spare` whose
/// whole block a `config unset` can remove. Both edits drop an egress-defining
/// `base_url` value, so both reach the confirmation, and both leave a config
/// the shared validation gate still accepts -- otherwise the gate would
/// reject the candidate before the prompt.
fn high_consequence_config(dir: &std::path::Path) -> std::path::PathBuf {
    let config_path = dir.join("config.toml");
    std::fs::write(
        &config_path,
        format!(
            "version = {CURRENT}\n\
             [server]\n\
             host = \"127.0.0.1\"\n\
             port = 8787\n\
             [providers.fast]\n\
             format = \"openai-chat\"\n\
             base_url = \"http://127.0.0.1:1\"\n\
             credential = \"env://ROUTECTL_TEST_KEY\"\n\
             auth = \"bearer\"\n\
             [providers.spare]\n\
             format = \"openai-chat\"\n\
             base_url = \"http://127.0.0.1:3\"\n\
             credential = \"env://ROUTECTL_TEST_KEY\"\n\
             auth = \"bearer\"\n\
             [models.gpt]\n\
             provider = \"fast\"\n\
             upstream = \"gpt-4o\"\n\
             [aliases]\n\
             default = \"gpt\"\n"
        ),
    )
    .expect("write config");
    config_path
}

/// Run the real binary with stdin held open as a pipe that never carries a
/// byte and never closes, returning `(exit_code, stdout)`. The child is
/// polled against a bounded deadline and killed on overrun, so a regression
/// that blocks on `read_line` fails the test instead of stalling the suite.
fn run_routectl_with_silent_stdin(xdg: &std::path::Path, args: &[&str]) -> (i32, String) {
    use std::process::Stdio;

    let mut child = sandboxed(
        &mut std::process::Command::new(env!("CARGO_BIN_EXE_routectl")),
        xdg,
    )
    .args(args)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .expect("spawn routectl binary");
    // Held, never written to and never dropped before the wait: dropping it
    // would close the pipe and hand the child an EOF, which is the case that
    // already declined before the terminal gate existed.
    let stdin = child.stdin.take().expect("piped stdin");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        match child.try_wait().expect("poll the child") {
            Some(_) => break,
            None if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("routectl {args:?} hung on an open-but-silent stdin");
            }
            None => std::thread::sleep(std::time::Duration::from_millis(25)),
        }
    }
    drop(stdin);

    let out = child.wait_with_output().expect("collect child output");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

#[test]
fn config_set_declines_a_high_consequence_edit_on_a_silent_stdin() {
    let tmp = tempfile::tempdir().unwrap();
    let config_path = high_consequence_config(tmp.path());
    let before = std::fs::read(&config_path).expect("read config");

    let (code, stdout) = run_routectl_with_silent_stdin(
        tmp.path(),
        &[
            "--config",
            config_path.to_str().unwrap(),
            "config",
            "set",
            "providers.fast.base_url",
            "http://127.0.0.1:2",
        ],
    );

    assert_eq!(code, 0, "a decline is not an error: {stdout}");
    assert!(
        stdout.contains("providers.base_url"),
        "the decline must still name what was declined: {stdout}"
    );
    assert!(
        stdout.contains("--yes"),
        "the decline must name the non-interactive contract: {stdout}"
    );
    assert_eq!(
        std::fs::read(&config_path).expect("read config"),
        before,
        "a declined edit must not write"
    );
}

#[test]
fn config_unset_declines_a_high_consequence_removal_on_a_silent_stdin() {
    let tmp = tempfile::tempdir().unwrap();
    let config_path = high_consequence_config(tmp.path());
    let before = std::fs::read(&config_path).expect("read config");

    let (code, stdout) = run_routectl_with_silent_stdin(
        tmp.path(),
        &[
            "--config",
            config_path.to_str().unwrap(),
            "config",
            "unset",
            "providers.spare",
        ],
    );

    assert_eq!(code, 0, "a decline is not an error: {stdout}");
    assert!(
        stdout.contains("providers.base_url") && stdout.contains("--yes"),
        "the decline must name the field and the non-interactive contract: {stdout}"
    );
    assert_eq!(
        std::fs::read(&config_path).expect("read config"),
        before,
        "a declined removal must not write"
    );
}

/// A two-seat pool config with no `seat_selection` line.
fn two_seat_pool_config(dir: &std::path::Path) -> std::path::PathBuf {
    let config_path = dir.join("config.toml");
    std::fs::write(
        &config_path,
        format!(
            "version = {CURRENT}\n\
             [providers.seat-a]\n\
             format = \"anthropic-messages\"\n\
             base_url = \"https://api.anthropic.com\"\n\
             credential = \"oauth://anthropic\"\n\
             auth = \"bearer\"\n\
             [providers.seat-b]\n\
             format = \"anthropic-messages\"\n\
             base_url = \"https://api.anthropic.com\"\n\
             credential = \"oauth://anthropic#b\"\n\
             auth = \"bearer\"\n\
             [pools.team]\n\
             members = [\"seat-a\", \"seat-b\"]\n"
        ),
    )
    .expect("write config");
    config_path
}

/// `seat_selection` stays a live key, so `config set` passes the path check
/// and reaches the shared gate with the edited candidate; the gate refuses a
/// retired value with the loader's own line and writes nothing, while a live
/// value on the same key writes.
#[test]
fn config_set_refuses_a_retired_seat_selection_value_with_the_loaders_line() {
    // Arrange
    let tmp = tempfile::tempdir().unwrap();
    let config_path = two_seat_pool_config(tmp.path());
    let path = config_path.to_str().unwrap();
    let before = std::fs::read(&config_path).expect("read config");
    let candidate = format!(
        "{}seat_selection = \"round-robin\"\n",
        String::from_utf8(before.clone()).expect("utf-8 config")
    );
    let loader_line = routectl_router::preflight_raw_config(&candidate)
        .expect_err("the loader refuses the candidate")
        .to_string();
    let set = |value: &str| {
        run_routectl_with_xdg(
            tmp.path(),
            &[
                "--config",
                path,
                "config",
                "set",
                "pools.team.seat_selection",
                value,
            ],
        )
    };

    // Act
    let (code, stdout, stderr) = set("round-robin");

    // Assert
    assert_ne!(code, 0, "refused: {stdout} / {stderr}");
    assert_eq!(
        loader_line,
        "`pools.team.seat_selection` is retired: use sticky-least-loaded; delete it"
    );
    assert!(
        stderr.contains(&format!("  - {loader_line}\n")),
        "the gate prints the loader's line: {stderr}"
    );
    assert_eq!(
        std::fs::read(&config_path).expect("read config"),
        before,
        "a refused edit must not write"
    );

    let (code, stdout, stderr) = set("fill-first");
    assert_eq!(code, 0, "control: a live value writes: {stdout} / {stderr}");
    assert!(
        std::fs::read_to_string(&config_path)
            .expect("read config")
            .contains("seat_selection = \"fill-first\""),
        "the control edit must land on disk"
    );
}

/// `[mitm]` stays a live table while its `tested_cc_version` key is retired:
/// `config set` on the key prints the loader's line for a file carrying it
/// and writes nothing, while a live sibling key in the same table writes.
#[test]
fn config_set_refuses_the_retired_mitm_tested_version_with_the_loaders_line() {
    // Arrange
    let tmp = tempfile::tempdir().unwrap();
    let config_path = two_seat_pool_config(tmp.path());
    let mut base = std::fs::read_to_string(&config_path).expect("read config");
    base.push_str("[mitm]\n");
    std::fs::write(&config_path, &base).expect("write config");
    let path = config_path.to_str().unwrap();
    let loader_line =
        routectl_router::preflight_raw_config(&format!("{base}tested_cc_version = \"2.1.0\"\n"))
            .expect_err("the loader refuses a file carrying the key")
            .to_string();
    let set = |key: &str, value: &str| {
        run_routectl_with_xdg(tmp.path(), &["--config", path, "config", "set", key, value])
    };

    // Act
    let (code, stdout, stderr) = set("mitm.tested_cc_version", "2.1.0");

    // Assert
    assert_ne!(code, 0, "refused: {stdout} / {stderr}");
    assert_eq!(
        loader_line,
        "`mitm.tested_cc_version` is retired: routectl pins the Claude Code version it \
         mints; nothing replaces the check; delete it"
    );
    assert!(
        stderr.contains(&loader_line),
        "config set prints the loader's line: {stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(&config_path).expect("read config"),
        base,
        "a refused edit must not write"
    );

    let (code, stdout, stderr) = set("mitm.listen_port", "9443");
    assert_eq!(
        code, 0,
        "control: a live [mitm] key writes: {stdout} / {stderr}"
    );
    assert!(
        std::fs::read_to_string(&config_path)
            .expect("read config")
            .contains("listen_port = 9443"),
        "the control edit must land on disk"
    );
}

/// The MITM host and origin are pinned in code: `config set` on either
/// retired key prints the loader's line for a file carrying it and writes
/// nothing, while a live sibling key in `[mitm]` still writes.
#[test]
fn config_set_refuses_the_retired_mitm_host_and_origin_with_the_loaders_line() {
    for (key, leaf, value) in [
        ("mitm.mitm_host", "mitm_host", "api.anthropic.com"),
        (
            "mitm.upstream_origin",
            "upstream_origin",
            "https://api.anthropic.com",
        ),
    ] {
        // Arrange
        let tmp = tempfile::tempdir().unwrap();
        let config_path = two_seat_pool_config(tmp.path());
        let mut base = std::fs::read_to_string(&config_path).expect("read config");
        base.push_str("[mitm]\n");
        std::fs::write(&config_path, &base).expect("write config");
        let path = config_path.to_str().unwrap();
        let loader_line =
            routectl_router::preflight_raw_config(&format!("{base}{leaf} = \"{value}\"\n"))
                .expect_err("the loader refuses a file carrying the key")
                .to_string();
        let set = |key: &str, value: &str| {
            run_routectl_with_xdg(tmp.path(), &["--config", path, "config", "set", key, value])
        };

        // Act
        let (code, stdout, stderr) = set(key, value);

        // Assert
        assert_ne!(code, 0, "{key} refused: {stdout} / {stderr}");
        assert_eq!(
            loader_line,
            format!("`{key}` is retired: pinned to https://api.anthropic.com; delete it")
        );
        assert!(
            stderr.contains(&loader_line),
            "config set on {key} prints the loader's line: {stderr}"
        );
        assert_eq!(
            std::fs::read_to_string(&config_path).expect("read config"),
            base,
            "a refused edit of {key} must not write"
        );

        let (code, stdout, stderr) = set("mitm.listen_port", "9443");
        assert_eq!(
            code, 0,
            "control: a live [mitm] key writes: {stdout} / {stderr}"
        );
        assert!(
            std::fs::read_to_string(&config_path)
                .expect("read config")
                .contains("listen_port = 9443"),
            "the control edit must land on disk"
        );
    }
}

/// `[server]` stays a live table while its `strict_translation` key is
/// retired: `config set` on the key prints the loader's line for a file
/// carrying it and writes nothing, while a live sibling key writes.
#[test]
fn config_set_refuses_the_retired_strict_translation_with_the_loaders_line() {
    // Arrange
    let tmp = tempfile::tempdir().unwrap();
    let config_path = two_seat_pool_config(tmp.path());
    let mut base = std::fs::read_to_string(&config_path).expect("read config");
    base.push_str("[server]\n");
    std::fs::write(&config_path, &base).expect("write config");
    let path = config_path.to_str().unwrap();
    let loader_line =
        routectl_router::preflight_raw_config(&format!("{base}strict_translation = true\n"))
            .expect_err("the loader refuses a file carrying the key")
            .to_string();
    let set = |key: &str, value: &str| {
        run_routectl_with_xdg(tmp.path(), &["--config", path, "config", "set", key, value])
    };

    // Act
    let (code, stdout, stderr) = set("server.strict_translation", "true");

    // Assert
    assert_ne!(code, 0, "refused: {stdout} / {stderr}");
    assert_eq!(
        loader_line,
        "`server.strict_translation` is retired: lossy seams forward and count; delete it"
    );
    assert!(
        stderr.contains(&loader_line),
        "config set prints the loader's line: {stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(&config_path).expect("read config"),
        base,
        "a refused edit must not write"
    );

    let (code, stdout, stderr) = set("server.port", "9001");
    assert_eq!(
        code, 0,
        "control: a live [server] key writes: {stdout} / {stderr}"
    );
    assert!(
        std::fs::read_to_string(&config_path)
            .expect("read config")
            .contains("port = 9001"),
        "the control edit must land on disk"
    );
}

/// A provider's `class_overrides` table is retired while the provider entry
/// stays live: `config set` on a status under it prints the loader's line
/// for a file carrying the table and writes nothing, while a live key on the
/// same provider writes.
#[test]
fn config_set_refuses_the_retired_class_overrides_with_the_loaders_line() {
    // Arrange
    let tmp = tempfile::tempdir().unwrap();
    let config_path = two_seat_pool_config(tmp.path());
    let base = std::fs::read_to_string(&config_path).expect("read config");
    let path = config_path.to_str().unwrap();
    let loader_line = routectl_router::preflight_raw_config(&format!(
        "{base}[providers.seat-a.class_overrides]\n503 = \"bad-request\"\n"
    ))
    .expect_err("the loader refuses a file carrying the table")
    .to_string();
    let set = |key: &str, value: &str| {
        run_routectl_with_xdg(tmp.path(), &["--config", path, "config", "set", key, value])
    };

    // Act
    let (code, stdout, stderr) = set("providers.seat-a.class_overrides.503", "bad-request");

    // Assert
    assert_ne!(code, 0, "refused: {stdout} / {stderr}");
    assert_eq!(
        loader_line,
        "`providers.seat-a.class_overrides` is retired: per-class retry counts live in \
         `[retry.classes]`; a status keeps its built-in class; delete it"
    );
    assert!(
        stderr.contains(&loader_line),
        "config set prints the loader's line: {stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(&config_path).expect("read config"),
        base,
        "a refused edit must not write"
    );

    let (code, stdout, stderr) = set("providers.seat-a.circuit_failures", "3");
    assert_eq!(
        code, 0,
        "control: a live provider key writes: {stdout} / {stderr}"
    );
    assert!(
        std::fs::read_to_string(&config_path)
            .expect("read config")
            .contains("circuit_failures = 3"),
        "the control edit must land on disk"
    );
}

/// Both per-provider breakpoint switches are retired while the global
/// `[cache]` switch of the same name stays live: `config set` on either
/// provider key prints the loader's line for a file carrying it and writes
/// nothing, while the global switch writes.
#[test]
fn config_set_refuses_the_retired_provider_breakpoint_switches_with_the_loaders_line() {
    // Arrange
    let tmp = tempfile::tempdir().unwrap();
    let config_path = two_seat_pool_config(tmp.path());
    let base = std::fs::read_to_string(&config_path).expect("read config");
    let path = config_path.to_str().unwrap();
    let set = |key: &str, value: &str| {
        run_routectl_with_xdg(tmp.path(), &["--config", path, "config", "set", key, value])
    };

    for key in [
        "auto_emit_top_level_breakpoint",
        "auto_emit_per_block_breakpoints",
    ] {
        let loader_line = routectl_router::preflight_raw_config(&base.replace(
            "[providers.seat-b]\n",
            &format!("{key} = false\n[providers.seat-b]\n"),
        ))
        .expect_err("the loader refuses a file carrying the key")
        .to_string();

        // Act
        let (code, stdout, stderr) = set(&format!("providers.seat-a.{key}"), "false");

        // Assert
        assert_ne!(code, 0, "{key} refused: {stdout} / {stderr}");
        assert_eq!(
            loader_line,
            format!(
                "`providers.seat-a.{key}` is retired: use the global [cache] \
                 auto_emit_top_level_breakpoint switch; delete it"
            )
        );
        assert!(
            stderr.contains(&loader_line),
            "config set prints the loader's line: {stderr}"
        );
        assert_eq!(
            std::fs::read_to_string(&config_path).expect("read config"),
            base,
            "a refused edit must not write"
        );
    }

    let (code, stdout, stderr) = set("cache.auto_emit_top_level_breakpoint", "false");
    assert_eq!(
        code, 0,
        "control: the global switch writes: {stdout} / {stderr}"
    );
    assert!(
        std::fs::read_to_string(&config_path)
            .expect("read config")
            .contains("auto_emit_top_level_breakpoint = false"),
        "the control edit must land on disk"
    );
}

/// A provider `anthropic_beta` list is retired; `config set` on it refuses
/// with the loader's line and writes nothing, while the replacement pin in
/// `header_extras` writes.
#[test]
fn config_set_refuses_the_retired_provider_anthropic_beta_with_the_loaders_line() {
    // Arrange
    let tmp = tempfile::tempdir().unwrap();
    let config_path = two_seat_pool_config(tmp.path());
    let base = std::fs::read_to_string(&config_path).expect("read config");
    let path = config_path.to_str().unwrap();
    let set = |key: &str, value: &str| {
        run_routectl_with_xdg(tmp.path(), &["--config", path, "config", "set", key, value])
    };
    let loader_line = routectl_router::preflight_raw_config(&base.replace(
        "[providers.seat-b]\n",
        "anthropic_beta = [\"fx-pin\"]\n[providers.seat-b]\n",
    ))
    .expect_err("the loader refuses a file carrying the key")
    .to_string();

    // Act
    let (code, stdout, stderr) = set("providers.seat-a.anthropic_beta", "[\"fx-pin\"]");

    // Assert
    assert_ne!(code, 0, "refused: {stdout} / {stderr}");
    assert_eq!(
        loader_line,
        "`providers.seat-a.anthropic_beta` is retired: pin the flag in header_extras \
         \"anthropic-beta\"; delete it"
    );
    assert!(
        stderr.contains(&loader_line),
        "config set prints the loader's line: {stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(&config_path).expect("read config"),
        base,
        "a refused edit must not write"
    );

    let (code, stdout, stderr) = set("providers.seat-a.header_extras.anthropic-beta", "fx-pin");
    assert_eq!(
        code, 0,
        "control: the header_extras pin writes: {stdout} / {stderr}"
    );
    assert!(
        std::fs::read_to_string(&config_path)
            .expect("read config")
            .contains("fx-pin"),
        "the control edit must land on disk"
    );
}

/// A model's `additional_request_fields` is retired; `config set` on a path
/// under it refuses with the loader's line and writes nothing, while a live
/// key on the same model writes.
#[test]
fn config_set_refuses_the_retired_model_additional_request_fields_with_the_loaders_line() {
    // Arrange
    let tmp = tempfile::tempdir().unwrap();
    let config_path = high_consequence_config(tmp.path());
    let base = std::fs::read_to_string(&config_path).expect("read config");
    let path = config_path.to_str().unwrap();
    let set = |key: &str, value: &str| {
        run_routectl_with_xdg(tmp.path(), &["--config", path, "config", "set", key, value])
    };
    let loader_line = routectl_router::preflight_raw_config(&base.replace(
        "upstream = \"gpt-4o\"\n",
        "upstream = \"gpt-4o\"\nadditional_request_fields = { top_k = 40 }\n",
    ))
    .expect_err("the loader refuses a file carrying the key")
    .to_string();

    // Act
    let (code, stdout, stderr) = set("models.gpt.additional_request_fields.top_k", "40");

    // Assert
    assert_ne!(code, 0, "refused: {stdout} / {stderr}");
    assert_eq!(
        loader_line,
        "`models.gpt.additional_request_fields` is retired: use payload_extras; delete it"
    );
    assert!(
        stderr.contains(&loader_line),
        "config set prints the loader's line: {stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(&config_path).expect("read config"),
        base,
        "a refused edit must not write"
    );

    let (code, stdout, stderr) = set("models.gpt.context_window", "200000");
    assert_eq!(
        code, 0,
        "control: a live key on the same model writes: {stdout} / {stderr}"
    );
    assert!(
        std::fs::read_to_string(&config_path)
            .expect("read config")
            .contains("context_window = 200000"),
        "the control edit must land on disk"
    );
}

/// The thinking-cache entry cap is fixed; `config set` on the retired
/// per-provider key refuses with the loader's line and writes nothing, while
/// a live key on the same provider writes.
#[test]
fn config_set_refuses_the_retired_max_thinking_entry_bytes_with_the_loaders_line() {
    // Arrange
    let tmp = tempfile::tempdir().unwrap();
    let config_path = two_seat_pool_config(tmp.path());
    let base = std::fs::read_to_string(&config_path).expect("read config");
    let path = config_path.to_str().unwrap();
    let set = |key: &str, value: &str| {
        run_routectl_with_xdg(tmp.path(), &["--config", path, "config", "set", key, value])
    };
    let loader_line = routectl_router::preflight_raw_config(&base.replace(
        "[providers.seat-b]\n",
        "max_thinking_entry_bytes = 524288\n[providers.seat-b]\n",
    ))
    .expect_err("the loader refuses a file carrying the key")
    .to_string();

    // Act
    let (code, stdout, stderr) = set("providers.seat-a.max_thinking_entry_bytes", "524288");

    // Assert
    assert_ne!(code, 0, "refused: {stdout} / {stderr}");
    assert_eq!(
        loader_line,
        "`providers.seat-a.max_thinking_entry_bytes` is retired: the thinking-cache entry \
         cap is fixed at 1 MiB; delete it"
    );
    assert!(
        stderr.contains(&loader_line),
        "config set prints the loader's line: {stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(&config_path).expect("read config"),
        base,
        "a refused edit must not write"
    );

    let (code, stdout, stderr) = set("providers.seat-a.context_management", "true");
    assert_eq!(
        code, 0,
        "control: a live key on the same provider writes: {stdout} / {stderr}"
    );
    assert!(
        std::fs::read_to_string(&config_path)
            .expect("read config")
            .contains("context_management = true"),
        "the control edit must land on disk"
    );
}

/// The sensitive-word scanner is gone; `config set` on its retired cloak key
/// refuses with the loader's line and writes nothing, while the live cloak
/// key on the same entry writes.
#[test]
fn config_set_refuses_the_retired_cloak_sensitive_words_with_the_loaders_line() {
    // Arrange
    let tmp = tempfile::tempdir().unwrap();
    let config_path = two_seat_pool_config(tmp.path());
    let base = std::fs::read_to_string(&config_path).expect("read config");
    let path = config_path.to_str().unwrap();
    let set = |key: &str, value: &str| {
        run_routectl_with_xdg(tmp.path(), &["--config", path, "config", "set", key, value])
    };
    let loader_line = routectl_router::preflight_raw_config(&base.replace(
        "[providers.seat-b]\n",
        "cloak_sensitive_words = [\"x\"]\n[providers.seat-b]\n",
    ))
    .expect_err("the loader refuses a file carrying the key")
    .to_string();

    // Act
    let (code, stdout, stderr) = set("providers.seat-a.cloak_sensitive_words", "[\"x\"]");

    // Assert
    assert_ne!(code, 0, "refused: {stdout} / {stderr}");
    assert_eq!(
        loader_line,
        "`providers.seat-a.cloak_sensitive_words` is retired: the sensitive-word scanner is \
         removed; nothing replaces it; delete it"
    );
    assert!(
        stderr.contains(&loader_line),
        "config set prints the loader's line: {stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(&config_path).expect("read config"),
        base,
        "a refused edit must not write"
    );

    let (code, stdout, stderr) = set("providers.seat-a.cloak_strict_mode", "false");
    assert_eq!(
        code, 0,
        "control: the live cloak key on the same entry writes: {stdout} / {stderr}"
    );
    assert!(
        std::fs::read_to_string(&config_path)
            .expect("read config")
            .contains("cloak_strict_mode = false"),
        "the control edit must land on disk"
    );
}

/// Operator tool renames are gone; `config set` on the retired cloak key
/// refuses with the loader's line and writes nothing, while the live cloak
/// key on the same entry writes.
#[test]
fn config_set_refuses_the_retired_cloak_tool_rename_with_the_loaders_line() {
    // Arrange
    let tmp = tempfile::tempdir().unwrap();
    let config_path = two_seat_pool_config(tmp.path());
    let base = std::fs::read_to_string(&config_path).expect("read config");
    let path = config_path.to_str().unwrap();
    let set = |key: &str, value: &str| {
        run_routectl_with_xdg(tmp.path(), &["--config", path, "config", "set", key, value])
    };
    let loader_line = routectl_router::preflight_raw_config(&base.replace(
        "[providers.seat-b]\n",
        "cloak_tool_rename = [{ from = \"a\", to = \"b\" }]\n[providers.seat-b]\n",
    ))
    .expect_err("the loader refuses a file carrying the key")
    .to_string();

    // Act
    let (code, stdout, stderr) = set(
        "providers.seat-a.cloak_tool_rename",
        "[{ from = \"a\", to = \"b\" }]",
    );

    // Assert
    assert_ne!(code, 0, "refused: {stdout} / {stderr}");
    assert_eq!(
        loader_line,
        "`providers.seat-a.cloak_tool_rename` is retired: tool names are normalized to mcp__ \
         only; delete it"
    );
    assert!(
        stderr.contains(&loader_line),
        "config set prints the loader's line: {stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(&config_path).expect("read config"),
        base,
        "a refused edit must not write"
    );

    let (code, stdout, stderr) = set("providers.seat-a.cloak_strict_mode", "false");
    assert_eq!(
        code, 0,
        "control: the live cloak key on the same entry writes: {stdout} / {stderr}"
    );
    assert!(
        std::fs::read_to_string(&config_path)
            .expect("read config")
            .contains("cloak_strict_mode = false"),
        "the control edit must land on disk"
    );
}

/// A model's `reported_model`, `visible_routectl_provider` and `selectable`
/// are retired; `config set` on each prints the loader's line for a file
/// carrying it and writes nothing, while a live key on the same model
/// writes.
#[test]
fn config_set_refuses_the_retired_model_label_and_listing_keys_with_the_loaders_line() {
    // Arrange
    let tmp = tempfile::tempdir().unwrap();
    let config_path = high_consequence_config(tmp.path());
    let base = std::fs::read_to_string(&config_path).expect("read config");
    let path = config_path.to_str().unwrap();
    let set = |key: &str, value: &str| {
        run_routectl_with_xdg(tmp.path(), &["--config", path, "config", "set", key, value])
    };

    for (key, value, replacement) in [
        (
            "reported_model",
            "\"public-label\"",
            "the response model field echoes the requested model",
        ),
        (
            "visible_routectl_provider",
            "false",
            "responses carry no provider field",
        ),
        ("selectable", "false", "delete the block or comment it out"),
    ] {
        let loader_line = routectl_router::preflight_raw_config(&base.replace(
            "upstream = \"gpt-4o\"\n",
            &format!("upstream = \"gpt-4o\"\n{key} = {value}\n"),
        ))
        .expect_err("the loader refuses a file carrying the key")
        .to_string();

        // Act
        let (code, stdout, stderr) = set(&format!("models.gpt.{key}"), value);

        // Assert
        assert_ne!(code, 0, "{key} refused: {stdout} / {stderr}");
        assert_eq!(
            loader_line,
            format!("`models.gpt.{key}` is retired: {replacement}; delete it")
        );
        assert!(
            stderr.contains(&loader_line),
            "config set prints the loader's line: {stderr}"
        );
        assert_eq!(
            std::fs::read_to_string(&config_path).expect("read config"),
            base,
            "a refused edit must not write"
        );
    }

    let (code, stdout, stderr) = set("models.gpt.context_window", "200000");
    assert_eq!(
        code, 0,
        "control: a live key on the same model writes: {stdout} / {stderr}"
    );
    assert!(
        std::fs::read_to_string(&config_path)
            .expect("read config")
            .contains("context_window = 200000"),
        "the control edit must land on disk"
    );
}

/// The whole `[wire_check]` table is retired: `config set` on a key under it
/// prints the loader's line for a file carrying the table, naming the
/// environment variable that replaces its one tunable rate, and writes
/// nothing, while a live top-level table still writes.
#[test]
fn config_set_refuses_the_retired_wire_check_table_with_the_loaders_line() {
    // Arrange
    let tmp = tempfile::tempdir().unwrap();
    let config_path = two_seat_pool_config(tmp.path());
    let base = std::fs::read_to_string(&config_path).expect("read config");
    let path = config_path.to_str().unwrap();
    let loader_line =
        routectl_router::preflight_raw_config(&format!("{base}[wire_check]\nsample_one_in = 1\n"))
            .expect_err("the loader refuses a file carrying the table")
            .to_string();
    let set = |key: &str, value: &str| {
        run_routectl_with_xdg(tmp.path(), &["--config", path, "config", "set", key, value])
    };

    // Act
    let (code, stdout, stderr) = set("wire_check.sample_one_in", "1");

    // Assert
    assert_ne!(code, 0, "refused: {stdout} / {stderr}");
    assert_eq!(
        loader_line,
        "`wire_check` is retired: sampling is fixed: first 8 per lane and version, then 1 in \
         100; 24 h status window; set ROUTECTL_WIRE_CHECK_SAMPLE_ONE_IN in the environment to \
         change the 1-in-100 rate; delete it"
    );
    assert!(
        stderr.contains(&loader_line),
        "config set prints the loader's line: {stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(&config_path).expect("read config"),
        base,
        "a refused edit must not write"
    );

    let (code, stdout, stderr) = set("window_gate.enabled", "true");
    assert_eq!(
        code, 0,
        "control: a live top-level table writes: {stdout} / {stderr}"
    );
    assert!(
        std::fs::read_to_string(&config_path)
            .expect("read config")
            .contains("enabled = true"),
        "the control edit must land on disk"
    );
}

/// A file carrying the retired cache key is refused by name on every surface
/// that reads it, whatever the value, and is never rewritten. The same file
/// without the key passes each surface, so the refusals are the key's doing.
#[test]
fn every_config_surface_refuses_the_retired_cache_key_and_leaves_the_file_alone() {
    const LINE: &str = "`cache.k_gated_emission` is retired: nothing replaces it: automatic \
                        cache markers no longer depend on measured reuse; delete it";
    let surfaces: [(&str, &[&str]); 5] = [
        ("startup", &["serve", "--port", "0"]),
        ("config check", &["config", "check"]),
        (
            "config show --effective",
            &["config", "show", "--effective"],
        ),
        (
            "config set on the key",
            &["config", "set", "cache.k_gated_emission", "true"],
        ),
        (
            "config set on another key",
            &["config", "set", "cache.normalize_tools", "false"],
        ),
    ];

    for value in ["true", "false", "\"x\""] {
        for (surface, args) in surfaces {
            // Arrange
            let tmp = tempfile::tempdir().unwrap();
            let config_path = two_seat_pool_config(tmp.path());
            let mut text = std::fs::read_to_string(&config_path).expect("read config");
            text.push_str(&format!(
                "[cache]\nnormalize_tools = true\nk_gated_emission = {value}\n"
            ));
            std::fs::write(&config_path, &text).expect("write config");
            let mut full = vec!["--config", config_path.to_str().unwrap()];
            full.extend(args);

            // Act
            let (code, stdout, stderr) = run_routectl_with_xdg(tmp.path(), &full);

            // Assert
            assert_ne!(code, 0, "{surface}, {value}: {stdout} / {stderr}");
            assert!(
                format!("{stdout}{stderr}").contains(LINE),
                "{surface}, {value}: {stdout} / {stderr}"
            );
            assert_eq!(
                std::fs::read_to_string(&config_path).expect("read config"),
                text,
                "{surface}, {value}: the file must be unchanged"
            );
        }
    }

    for (surface, args) in &surfaces[1..] {
        if *surface == "config set on the key" {
            continue;
        }
        let tmp = tempfile::tempdir().unwrap();
        let config_path = two_seat_pool_config(tmp.path());
        let mut text = std::fs::read_to_string(&config_path).expect("read config");
        text.push_str("[cache]\nnormalize_tools = true\n");
        std::fs::write(&config_path, &text).expect("write config");
        let mut full = vec!["--config", config_path.to_str().unwrap()];
        full.extend(*args);

        let (code, stdout, stderr) = run_routectl_with_xdg(tmp.path(), &full);

        assert_eq!(code, 0, "control, {surface}: {stdout} / {stderr}");
    }
}

// -- config check's secret-ref validation: read-only by construction, and
// control-char-filtered at the one point it prints operator-written keys.

/// Seed a credentials file holding ONLY labelled seats (no unlabeled default
/// record), each with an access token INSIDE the near-expiry refresh lead --
/// the shape a resolving read tries to refresh. Written through raw JSON for
/// the same reason [`seed_credentials`] is.
fn seed_near_expiry_seats(xdg: &std::path::Path, seats: &[&str]) {
    use std::time::{SystemTime, UNIX_EPOCH};
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut provider_map = serde_json::Map::new();
    for seat in seats {
        provider_map.insert(
            (*seat).to_string(),
            json!({
                "access_token": "seeded-access-near-expiry",
                "refresh_token": "seeded-refresh-near-expiry",
                "token_type": "Bearer",
                // An hour-long token with 30 s left is due for renewal but not
                // yet expired: a resolving read refreshes here, a presence
                // read does not.
                "expires_at_unix": now + 30,
                "scopes": ["openid", "offline_access"],
                "account": { "email": "near@example.com", "account_id": "acct-near" },
                "obtained_at_unix": now - 3570
            }),
        );
    }
    let creds_json = json!({ "schema_version": 1, "providers": provider_map });
    let creds_path = xdg.join("routectl").join("credentials.json");
    std::fs::create_dir_all(creds_path.parent().unwrap()).expect("mkdir creds parent");
    std::fs::write(
        &creds_path,
        serde_json::to_vec_pretty(&creds_json).expect("serialize creds"),
    )
    .expect("write creds");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&creds_path, std::fs::Permissions::from_mode(0o600))
            .expect("chmod 0600");
    }
}

/// A `[pools.<name>]` block whose members each pin their own labelled seat is
/// fully resolved when the store holds those seats: `config check` reports NO
/// warning, attempts NO token refresh, and leaves the store byte-identical.
///
/// This is the whole defect in one fixture. The pre-fix path resolved every
/// ref through `SecretStore::get`, so a near-expiry seat sent it into the
/// refresh path -- a POST to the provider's token endpoint plus a credential
/// write -- during a read-only command, and then reported the failed refresh
/// as an unresolved reference on a pool whose every seat was stored.
#[test]
fn config_check_neither_refreshes_nor_warns_for_a_stored_pool() {
    let tmp = tempfile::tempdir().unwrap();
    seed_near_expiry_seats(tmp.path(), &["anthropic#a", "anthropic#b"]);
    let creds_path = tmp.path().join("routectl").join("credentials.json");
    let before = std::fs::read(&creds_path).expect("read seeded creds");
    let config_path = tmp.path().join("config.toml");
    std::fs::write(
        &config_path,
        format!(
            "version = {CURRENT}\n\
             [providers.seat-a]\n\
             format = \"anthropic-messages\"\n\
             base_url = \"https://api.anthropic.com\"\n\
             credential = \"oauth://anthropic#a\"\n\
             auth = \"bearer\"\n\
             [providers.seat-b]\n\
             format = \"anthropic-messages\"\n\
             base_url = \"https://api.anthropic.com\"\n\
             credential = \"oauth://anthropic#b\"\n\
             auth = \"bearer\"\n\
             [pools.anthropic]\n\
             members = [\"seat-a\", \"seat-b\"]\n"
        ),
    )
    .expect("write labels-only pool config");
    let path = config_path.to_str().unwrap();

    let (code, stdout, stderr) =
        run_routectl_with_xdg(tmp.path(), &["--config", path, "config", "check"]);

    assert_eq!(
        code, 0,
        "a fully-stored pool must check ok: {stdout} {stderr}"
    );
    assert!(
        !stdout.contains("warnings ("),
        "every member's seat is stored, so nothing is unresolved: {stdout}"
    );
    // A refresh ATTEMPT is what the read-only guarantee forbids; pre-fix its
    // failure was reported verbatim on this surface.
    assert!(
        !stdout.contains("refresh"),
        "check must attempt no token refresh: {stdout}"
    );
    let after = std::fs::read(&creds_path).expect("read creds after check");
    assert_eq!(
        before, after,
        "config check must not rewrite the credential store"
    );
}

/// A bare ref whose default seat is NOT stored still warns -- the taxonomy is
/// preserved, not dropped, by moving to a presence read. The wording names
/// the scheme and no storage path.
#[test]
fn config_check_warns_path_free_for_an_unstored_oauth_seat() {
    let tmp = tempfile::tempdir().unwrap();
    seed_near_expiry_seats(tmp.path(), &["anthropic#a"]);
    let config_path = write_oauth_config(tmp.path(), "oauth://anthropic");
    let path = config_path.to_str().unwrap();

    let (code, stdout, stderr) =
        run_routectl_with_xdg(tmp.path(), &["--config", path, "config", "check"]);

    assert_eq!(code, 0, "an unresolved ref is a warning: {stdout} {stderr}");
    let warning = stdout
        .lines()
        .find(|line| line.contains("unresolved secret-ref"))
        .expect("the unstored default seat must warn");
    assert!(
        warning.contains("scheme `oauth://`"),
        "the warning must name the scheme: {warning}"
    );
    assert!(
        !warning.contains("credentials.json") && !warning.contains(".config"),
        "the warning must disclose no storage path: {warning}"
    );
}

/// A store that cannot be OPENED yields a cannot-verify warning, never an
/// unresolved claim: absence is unknowable, so sending the operator to
/// `login` for a credential that may well be stored is the wrong answer.
#[test]
fn config_check_cannot_verify_an_oauth_ref_when_the_store_will_not_open() {
    let tmp = tempfile::tempdir().unwrap();
    let config_path = write_oauth_config(tmp.path(), "oauth://anthropic");
    let path = config_path.to_str().unwrap();

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_routectl"))
        .args(["--config", path, "config", "check"])
        .env_remove("HOME")
        .env_remove("USERPROFILE")
        .env_remove("XDG_CONFIG_HOME")
        .output()
        .expect("spawn routectl binary");
    let stdout = String::from_utf8_lossy(&out.stdout);

    assert_eq!(
        out.status.code(),
        Some(0),
        "an unreadable store must not fail check: {stdout}"
    );
    let warning = stdout
        .lines()
        .find(|line| line.contains("secret-ref (scheme `oauth://`)"))
        .expect("an unopenable store must warn about the ref");
    assert!(
        warning.contains("cannot verify"),
        "an unknowable answer must not be reported as unresolved: {warning}"
    );
    assert!(
        !warning.contains("credentials.json") && !warning.contains(".config"),
        "the warning must disclose no storage path: {warning}"
    );
}

/// Every validator formats operator-written TOML keys into its message, so a
/// key bearing CR/LF plus an ANSI sequence would span lines and forge a
/// fabricated report entry. Each reported line must render one-line and
/// neutralized -- and the count in the header must match the lines printed.
#[test]
fn config_check_renders_a_hostile_config_key_on_one_neutral_line() {
    let tmp = tempfile::tempdir().unwrap();
    let config_path = tmp.path().join("config.toml");
    // An alias key carrying a carriage return, a newline, and an ANSI colour
    // sequence. Written via TOML escapes so the bytes land verbatim in the key.
    std::fs::write(
        &config_path,
        format!(
            "version = {CURRENT}\n\
             [aliases]\n\
             \"ev\\r\\nil\\u001B[31m*x\" = \"ghost\"\n"
        ),
    )
    .expect("write hostile config");
    let path = config_path.to_str().unwrap();

    let (code, stdout, _stderr) =
        run_routectl_with_xdg(tmp.path(), &["--config", path, "config", "check"]);

    assert_ne!(
        code, 0,
        "the hostile key is also an invalid pattern: {stdout}"
    );
    assert!(
        !stdout.contains('\r') && !stdout.contains('\u{1b}'),
        "no control byte from the key may reach stdout: {stdout:?}"
    );
    // The header states a count; exactly that many `  - ` lines must follow,
    // so a key that smuggled in a newline cannot present as an extra entry.
    let reported: usize = stdout
        .lines()
        .find_map(|line| {
            line.strip_prefix("errors (")
                .and_then(|rest| rest.strip_suffix("):"))
                .and_then(|n| n.parse().ok())
        })
        .expect("the errors header must state a count");
    let rendered = stdout.lines().filter(|l| l.starts_with("  - ")).count();
    assert_eq!(
        reported, rendered,
        "one line per reported error, no forged entries: {stdout}"
    );
}

/// The filtering must not touch a benign message: the longest legitimate
/// validator error runs past the shared 256-char log-field cap, so a
/// too-tight ceiling would truncate real remediation text.
#[test]
fn config_check_renders_a_benign_long_validator_message_verbatim() {
    let tmp = tempfile::tempdir().unwrap();
    let config_path = tmp.path().join("config.toml");
    // A model naming an unknown provider: a plain-ASCII message with a
    // known verbatim tail.
    std::fs::write(
        &config_path,
        format!(
            "version = {CURRENT}\n\
             [models.orphan]\n\
             provider = \"ghost-provider\"\n\
             upstream = \"gpt-x\"\n"
        ),
    )
    .expect("write config");
    let path = config_path.to_str().unwrap();

    let (_code, stdout, _stderr) =
        run_routectl_with_xdg(tmp.path(), &["--config", path, "config", "check"]);

    assert!(
        stdout.contains(
            "model `orphan` references unknown provider or pool `ghost-provider` \
             (not in [providers] or [pools])"
        ),
        "a benign message must survive byte-unchanged: {stdout}"
    );
}

/// `config check` exits non-zero for a pool member whose login reads but
/// whose provider cannot be built (a Codex seat with no stored account id),
/// naming the pool, the entry and the rule, and never the stored token.
#[test]
fn config_check_exits_non_zero_for_a_pool_member_that_cannot_be_built() {
    // Arrange
    let tmp = tempfile::tempdir().unwrap();
    seed_credentials(tmp.path(), &[("codex#seat-c", "seat-c@example.com")]);
    let creds_path = tmp.path().join("routectl").join("credentials.json");
    let mut creds: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&creds_path).unwrap()).unwrap();
    creds["providers"]["codex#seat-c"]["account"]["account_id"] = serde_json::Value::Null;
    std::fs::write(&creds_path, serde_json::to_vec_pretty(&creds).unwrap()).unwrap();
    let config_path = tmp.path().join("config.toml");
    std::fs::write(
        &config_path,
        format!(
            "version = {CURRENT}\n\
             [providers.seat-c]\n\
             format = \"openai-responses\"\n\
             base_url = \"https://chatgpt.com/backend-api/codex\"\n\
             credential = \"oauth://codex#seat-c\"\n\
             auth = \"bearer\"\n\
             [pools.beta]\n\
             members = [\"seat-c\"]\n\
             [models.gpt]\n\
             provider = \"beta\"\n\
             upstream = \"gpt-5-codex\"\n"
        ),
    )
    .unwrap();

    // Act
    let (code, stdout, stderr) = run_routectl_with_xdg(
        tmp.path(),
        &["--config", config_path.to_str().unwrap(), "config", "check"],
    );

    // Assert
    assert_ne!(code, 0, "{stdout} / {stderr}");
    assert!(
        stdout.contains(
            "pool `beta`: member `seat-c` has a readable credential but its provider could \
             not be built"
        ),
        "{stdout}"
    );
    assert!(!stdout.contains("seeded-access"), "{stdout}");
}

/// Run `routectl config check` over a Codex pool whose member builds, with
/// `ROUTECTL_COOKIE_FILE` naming a probe on the spawned command: placed
/// before `sandboxed` (as an inherited value would be) or after it. Returns
/// whether the binary read the probe.
#[cfg(unix)]
fn config_check_reads_cookie_override(set_after_sandbox: bool) -> bool {
    use routectl_testkit::cookie_probe::CookieFileProbe;

    let tmp = tempfile::tempdir().unwrap();
    seed_credentials(tmp.path(), &[("codex#seat-c", "seat-c@example.com")]);
    let config_path = tmp.path().join("config.toml");
    std::fs::write(
        &config_path,
        format!(
            "version = {CURRENT}\n\
             [providers.seat-c]\n\
             format = \"openai-responses\"\n\
             base_url = \"https://chatgpt.com/backend-api/codex\"\n\
             credential = \"oauth://codex#seat-c\"\n\
             auth = \"bearer\"\n\
             [pools.beta]\n\
             members = [\"seat-c\"]\n\
             [models.gpt]\n\
             provider = \"beta\"\n\
             upstream = \"gpt-5-codex\"\n"
        ),
    )
    .unwrap();
    let probe_dir = tempfile::tempdir().unwrap();
    let probe = CookieFileProbe::arm(&probe_dir.path().join("chatgpt.json"));
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_routectl"));
    if !set_after_sandbox {
        command.env("ROUTECTL_COOKIE_FILE", probe.path());
    }
    sandboxed(&mut command, tmp.path());
    if set_after_sandbox {
        command.env("ROUTECTL_COOKIE_FILE", probe.path());
    }
    let out = command
        .args(["--config", config_path.to_str().unwrap(), "config", "check"])
        .output()
        .expect("spawn routectl binary");
    assert!(
        out.status.success(),
        "the member builds: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    probe.was_read_within(std::time::Duration::from_millis(300))
}

#[cfg(unix)]
#[test]
fn the_sandbox_keeps_a_cookie_file_override_from_the_spawned_binary() {
    // Act
    let read_through_sandbox = config_check_reads_cookie_override(false);
    let read_when_set_after = config_check_reads_cookie_override(true);

    // Assert
    assert!(!read_through_sandbox, "the sandbox must drop the override");
    assert!(
        read_when_set_after,
        "control: the binary reads an override it sees"
    );
}

/// What each command prints for one config error of each kind, word for word.
#[test]
fn every_command_prints_one_reading_of_a_config_parse_error() {
    const FORMATS: &str = "`anthropic-messages`, `openai-chat`, `openai-responses`, \
                           `bedrock-invoke`, `bedrock-converse`, `gemini`, `gemini-cloud-code`";
    let server_keys = "unknown field rejected, expected one of `host`, `port`, `auth`, \
                       `max_body_bytes`";
    let at = |line: u32, column: u32| format!("TOML parse error at line {line}, column {column}");
    let rows = [
        (
            "wrong type",
            "[server]\nport = \"x\"\n",
            format!(
                "{}\nvalue rejected for field `port` (type/value mismatch)",
                at(3, 8)
            ),
        ),
        (
            "unknown key with a suggestion",
            "[server]\nprt = 8080\n",
            format!(
                "{}\n{server_keys}\nunknown key `prt` in `[server]`\ndid you mean `port`?",
                at(3, 1)
            ),
        ),
        (
            "unknown key without a suggestion",
            "[server]\nqqqqqqqq = 1\n",
            format!(
                "{}\n{server_keys}\nunknown key `qqqqqqqq` in `[server]`",
                at(3, 1)
            ),
        ),
        (
            "unknown key in a named entry",
            "[pools.my-entry]\nmembers = [\"p\"]\nqqqqqqqq = 1\n",
            format!(
                "{}\nunknown field rejected, expected one of `members`, `seat_selection`, \
                 `accepts_new_logins`, `circuit_failures`, `circuit_cooldown_ms`, `rpm_limit`, \
                 `request_timeout_ms`, `stream_first_byte_timeout_ms`\nunknown key `qqqqqqqq` in `[pools.my-entry]`",
                at(4, 1)
            ),
        ),
        (
            "unknown key in a provider entry",
            "[providers.my-entry]\nformat = \"openai-chat\"\ncredential = \"env://K\"\n\
             auth = \"bearer\"\nmax_atempts = 1\n",
            format!(
                "{}\nunknown field rejected\nunknown key `max_atempts` in \
                 `[providers.my-entry]`",
                at(2, 1)
            ),
        ),
        (
            "unknown variant",
            "[providers.p]\nformat = \"openai-chatt\"\n",
            format!(
                "{}\nunknown variant rejected, expected one of {FORMATS}\n\
                 did you mean `openai-chat`?",
                at(3, 10)
            ),
        ),
        (
            "missing field",
            "[models.m]\nprovider = \"p\"\n",
            format!("{}\nmissing field `upstream`", at(2, 1)),
        ),
        ("missing value", "[server]\nport =\n", at(3, 7)),
        ("duplicate key", "[server]\nport = 1\nport = 2\n", at(4, 1)),
        ("syntax error", "this = = broken\n", at(2, 8)),
    ];
    let before_edit = "error: config: current config does not parse; fix it before editing: ";
    let commands: [(&[&str], &str); 7] = [
        (&["config", "check"], "error: "),
        (&["config", "show"], "error: "),
        (&["config", "show", "--effective"], "error: "),
        (&["serve", "--port", "0"], "error: "),
        (&["config", "set", "server.port", "1", "--yes"], before_edit),
        (
            &[
                "provider",
                "add",
                "--name",
                "extra",
                "--format",
                "openai-chat",
                "--base-url",
                "http://127.0.0.1:1/api",
                "--secret-ref",
                "env://ROUTECTL_TEST_UNSET_KEY",
                "--yes",
            ],
            before_edit,
        ),
        (&["doctor"], "config schema: config could not be loaded: "),
    ];
    for (row, body, expected) in rows {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        std::fs::write(&path, format!("version = {CURRENT}\n{body}")).unwrap();
        for (command, opening) in commands {
            let mut args = vec!["--config", path.to_str().unwrap()];
            args.extend(command);

            let (code, stdout, stderr) = run_routectl_with_xdg(tmp.path(), &args);

            assert_eq!(code, 1, "row `{row}`, {command:?}: {stdout} / {stderr}");
            if command == ["doctor"] {
                assert!(
                    stdout.contains(&format!("{opening}{expected}\n")),
                    "row `{row}`: {stdout}"
                );
            } else {
                assert_eq!(
                    stderr,
                    format!("{opening}{expected}\n"),
                    "row `{row}`, {command:?}"
                );
            }
        }
    }
}
