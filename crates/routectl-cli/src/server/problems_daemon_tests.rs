//! What a real request leaves in the list, through the running daemon, its
//! handlers, the router and the providers, against loopback upstreams: each
//! kind of row beside a request that must not be listed, in every client
//! format, whole and streamed.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use futures::stream::BoxStream;
use routectl_auth::{MemoryStore, SecretStore};
use routectl_core::{ChatChunk, ChatRequest, ChatResponse};
use routectl_router::{AliasValue, Config, ModelEntry, ResolvedModel, Router};
use serde_json::{Value, json};

use super::observation_reconcile_daemon_tests::{Daemon, WAIT, usage_dir};
use super::problems::ProblemStore;
use super::problems_rig_tests::{
    ALIAS, Answer, CUSTOM, Client, Listed, Rig, Target, Upstream, Wire, build, chat_chunk, first,
    listed,
};
use crate::test_secret::file_ref;

fn row(kind: &str, provider: &str, client: Client, streamed: bool) -> Listed {
    (
        kind.into(),
        provider.into(),
        client.label().into(),
        streamed,
    )
}

fn limit_row(client: Client, streamed: bool) -> Listed {
    let (kind, lane) = client.limit();
    row(kind, lane, client, streamed)
}

const UNREADABLE: &str = "reply_unreadable";
const NOT_RENDERED: &str = "reply_not_rendered";

#[tokio::test]
async fn a_reply_that_cannot_be_read_is_listed_for_every_client_and_a_good_one_is_not() {
    for wire in [Wire::Chat, Wire::Messages] {
        for client in Client::ALL {
            for streamed in [false, true] {
                let healthy = Rig::start(&[Target::new(wire, Answer::Healthy)]).await;
                let broken = Rig::start(&[Target::new(wire, Answer::Unreadable)]).await;

                let served = healthy.send(client, "r", &client.body(streamed)).await;
                broken.send(client, "r", &client.body(streamed)).await;

                let case = format!("{wire:?} {client:?} streamed={streamed}");
                assert_eq!(served.0, 200, "{case}: {}", served.1);
                assert_eq!(listed(&healthy.panel().await), [], "{case}");
                let panel = broken.panel_with(1).await;
                assert_eq!(
                    listed(&panel),
                    [row(UNREADABLE, wire.label(), client, streamed)],
                    "{case}"
                );
                let seen = first(&panel, "problems");
                assert_eq!(seen["count"], 1, "{case}");
                let text = seen["outline"]["text"].as_str().expect("an outline");
                assert!(text.contains(client.label()), "{case}: {text}");
            }
        }
    }
}

#[tokio::test]
async fn a_tool_call_routectl_cannot_write_is_listed_as_not_rendered_only() {
    for client in [Client::Messages, Client::Chat] {
        let rig = Rig::start(&[Target::new(Wire::Chat, Answer::Unrenderable)]).await;

        rig.send(client, "r", &client.body(true)).await;

        let panel = rig.panel_with(1).await;
        let expected = row(NOT_RENDERED, "openai-compat", client, true);
        assert_eq!(listed(&panel), [expected], "{client:?}");
    }
}

/// Each request also loses something, so its one sighting reaches the list
/// and would carry the failure too if the failure were listed.
#[tokio::test]
async fn a_loss_is_listed_and_the_failures_of_others_beside_it_are_not() {
    let refusal = |status: u16| {
        let body = json!({"type": "error",
            "error": {"type": "api_error", "message": "refused"}});
        Answer::Status(status, body.to_string())
    };
    let answers = [
        Answer::Healthy,
        refusal(400),
        refusal(401),
        refusal(429),
        refusal(500),
        refusal(503),
        Answer::ResetFirst,
        Answer::Reset,
        Answer::Cut,
    ];
    for client in Client::ALL {
        for streamed in [false, true] {
            for answer in &answers {
                if !streamed && matches!(answer, Answer::Cut) {
                    continue;
                }
                let target = Target::new(client.lossy_wire(), answer.clone());
                let rig = Rig::start(&[target]).await;

                rig.send(client, "r", &client.lossy_body(streamed)).await;

                let case = format!("{client:?} streamed={streamed} {answer:?}");
                assert!(rig.calls()[0] >= 1, "{case}");
                let panel = rig.panel_with(1).await;
                assert_eq!(listed(&panel), [limit_row(client, streamed)], "{case}");
            }
        }
    }
}

#[tokio::test]
async fn a_client_that_leaves_inside_a_stream_leaves_only_its_loss() {
    use futures::StreamExt as _;
    for client in Client::ALL {
        let target = Target::new(client.lossy_wire(), Answer::Hangs);
        let rig = Rig::start(&[target]).await;

        let answer = rig.post(client, "r", &client.lossy_body(true)).send().await;
        let mut frames = answer.expect("a head").bytes_stream();
        frames.next().await.expect("a frame").expect("bytes");
        drop(frames);
        rig.daemon.await_row("r").await;

        let panel = rig.panel_with(1).await;
        assert_eq!(listed(&panel), [limit_row(client, true)], "{client:?}");
    }
}

#[tokio::test]
async fn token_counts_probes_and_refused_requests_are_not_listed() {
    let client = Client::Responses;
    let rig = Rig::start(&[Target::new(Wire::Messages, Answer::Unreadable)]).await;
    let mut count = json!({"model": ALIAS, "messages": [{"role": "user", "content": "hi"}]});
    count["tools"] = json!([{"type": "web_search_20250305", "name": "web_search"}]);
    let mut probe = Client::Chat.lossy_body(false);
    probe["max_tokens"] = json!(1);
    let refused = json!({"model": ALIAS, "messages": [{"role": "user", "content": "q"},
        {"role": "tool", "tool_call_id": "", "content": "r"}]});

    let counted = reqwest::Client::new()
        .post(format!("{}/v1/messages/count_tokens", rig.daemon.base_url))
        .header("anthropic-version", "2023-06-01")
        .header("x-request-id", "count")
        .json(&count)
        .send()
        .await
        .expect("an answer");
    rig.daemon.await_row("count").await;
    rig.send(Client::Chat, "probe", &probe).await;
    let refused = rig.send(Client::Chat, "refused", &refused).await;
    assert_eq!((counted.status().as_u16(), refused.0), (502, 400));
    assert_eq!(rig.calls(), [2], "the refusal is routectl's own");
    // Listed after the others, so none of them is still on its way.
    rig.send(client, "listed", &client.lossy_body(false)).await;

    let panel = rig.panel_with(2).await;
    let expected = [
        row(UNREADABLE, "anthropic-api", client, false),
        limit_row(client, false),
    ];
    assert_eq!(listed(&panel), expected);
    assert_eq!(first(&panel, "problems")["count"], 1);
}

#[tokio::test]
async fn after_a_fallback_the_losses_of_both_formats_stay_and_no_error_or_model_is_named() {
    let client = Client::Responses;
    for streamed in [false, true] {
        let down = Answer::Status(503, "{}".into());
        let rig = Rig::start(&[
            Target::new(Wire::Chat, down),
            Target {
                model: "claude-fable-5",
                ..Target::new(Wire::Messages, Answer::Healthy)
            },
        ])
        .await;

        let served = rig.send(client, "r", &client.lossy_body(streamed)).await;

        assert_eq!(served.0, 200, "{}", served.1);
        assert_eq!(rig.calls(), [1, 1]);
        let panel = rig.panel_with(2).await;
        let mut seen = listed(&panel);
        seen.sort();
        let chat = "openai-compat/non_custom_tool_unrepresentable";
        assert_eq!(
            seen,
            [
                limit_row(client, streamed),
                row(chat, "openai-compat", client, streamed)
            ]
        );
        for row in panel["data"]["known_limits"].as_array().expect("rows") {
            assert_eq!(row["fell_back"], true, "{row}");
            assert_eq!(row["model"], Value::Null, "{row}");
        }
    }
}

/// The wire check compares only a call that was answered, so the change comes
/// with a stream that opened and could not be read to its end.
#[tokio::test]
async fn a_change_and_a_broken_stream_are_two_rows_of_one_outline() {
    let targets = [Target::new(Wire::Chat, Answer::Unreadable)];
    let rig = Rig::tapped(&targets, Some("/temperature")).await;
    let mut body = Client::Chat.body(true);
    body["temperature"] = json!(0.5);

    rig.send(Client::Chat, "r", &body).await;

    let panel = rig.panel_with(2).await;
    let mut seen = listed(&panel);
    seen.sort();
    let change = "unexplained_change/request/missing";
    let expected = [
        row(UNREADABLE, "openai-compat", Client::Chat, true),
        row(change, "openai-compat", Client::Chat, true),
    ];
    assert_eq!(seen, expected);
    let rows = panel["data"]["problems"].as_array().expect("rows");
    let changed = rows.iter().find(|r| r["kind"] == change).expect("a change");
    assert_eq!(changed["paths"], json!(["/temperature"]));
    assert_eq!(rows[0]["outline"], rows[1]["outline"]);
}

/// An unreadable stream is given up for the next target before anything is
/// sent, so what the request ends in is the next target's failure.
#[tokio::test]
async fn an_unreadable_first_attempt_is_not_listed_when_the_next_one_ends_the_request() {
    let client = Client::Responses;
    let wire = client.lossy_wire();
    let alone = Rig::start(&[Target::new(wire, Answer::UnreadableFirst)]).await;
    alone.send(client, "r", &client.lossy_body(true)).await;
    let control = listed(&alone.panel_with(2).await);
    assert!(control.iter().any(|row| row.0 == UNREADABLE), "{control:?}");

    for last in [Answer::Status(503, "{}".into()), Answer::ResetFirst] {
        let name = format!("{last:?}");
        let rig = Rig::start(&[
            Target::new(wire, Answer::UnreadableFirst),
            Target::new(wire, last),
        ])
        .await;

        rig.send(client, "r", &client.lossy_body(true)).await;

        assert_eq!(rig.calls(), [1, 1], "{name}: the walk went on");
        assert_eq!(
            listed(&rig.panel_with(1).await),
            [limit_row(client, true)],
            "{name}"
        );
    }
}

#[tokio::test]
async fn a_row_names_a_listed_model_and_a_known_client_and_nothing_else() {
    let rows = [
        (
            "claude-fable-5",
            "claude-cli/2.1.341 (external, cli)",
            "claude-fable-5",
            Some("2.1.341"),
        ),
        (
            CUSTOM,
            "codex_cli_rs/0.52.0 (Linux; x86_64)",
            "custom model",
            Some("0.52.0"),
        ),
        (
            "claude-fable-5-acme",
            "acme-agent/7.7.7",
            "custom model",
            None,
        ),
        (
            CUSTOM,
            "claude-cli/2.1.341-acme (external, cli)",
            "custom model",
            None,
        ),
    ];
    for (upstream, agent, model, version) in rows {
        let target = Target {
            model: upstream,
            ..Target::new(Wire::Chat, Answer::Unreadable)
        };
        let rig = Rig::start(&[target]).await;

        let body = Client::Chat.body(false);
        let request = rig
            .post(Client::Chat, "r", &body)
            .header("user-agent", agent);
        request
            .send()
            .await
            .expect("an answer")
            .bytes()
            .await
            .expect("a body");

        let panel = rig.panel_with(1).await;
        let row = first(&panel, "problems");
        assert_eq!(row["model"], model, "{agent}");
        assert_eq!(row["harness_version"], json!(version), "{agent}");
        assert_eq!(row["fell_back"], false);
        let text = panel.to_string();
        assert!(!text.contains("acme"), "{text}");
    }
}

#[tokio::test]
async fn a_body_past_the_limit_is_counted_and_the_earlier_outline_stays() {
    let rig = Rig::start(&[Target::new(Wire::Chat, Answer::Unreadable)]).await;
    let client = Client::Chat;
    let mut large = client.body(false);
    large["messages"][0]["content"] = json!("a".repeat(2 * 1024 * 1024));
    let mut deep = json!("a");
    for _ in 0..70 {
        deep = json!([deep]);
    }
    let mut nested = client.body(false);
    nested["metadata"] = json!({"deep": deep});

    rig.send(client, "r1", &client.body(false)).await;
    let before = rig.panel_with(1).await;
    let mut panel = before.clone();
    for (id, body, reason, failures) in [
        ("r2", &large, "body_too_large", 0),
        ("r3", &nested, "not_outlined", 1),
    ] {
        rig.send(client, id, body).await;
        let count = first(&panel, "problems")["count"]
            .as_u64()
            .expect("a count")
            + 1;
        let deadline = tokio::time::Instant::now() + WAIT;
        while first(&panel, "problems")["count"] != count {
            assert!(tokio::time::Instant::now() < deadline, "{id} never listed");
            tokio::time::sleep(Duration::from_millis(10)).await;
            panel = rig.panel().await;
        }

        let row = first(&panel, "problems");
        assert_eq!(row["no_outline"], reason);
        assert_eq!(
            row["outline"],
            first(&before, "problems")["outline"],
            "{id}"
        );
        assert_eq!(panel["data"]["outline_failures"], failures, "{id}");
    }
}

/// From the served text alone a request is written that ends in the same row
/// with the same outline.
#[tokio::test]
async fn a_request_written_from_a_served_outline_shows_the_same_thing_again() {
    use routectl_core::wire_check::{IngressDialect, outline_reader::synthetic_body};
    let mut changed = Client::Chat.body(false);
    changed["temperature"] = json!(0.5);
    let rows = [
        (
            Client::Responses,
            IngressDialect::Responses,
            Client::Responses.lossy_body(false),
            None,
            "known_limits",
        ),
        (
            Client::Chat,
            IngressDialect::Chat,
            changed,
            Some("/temperature"),
            "problems",
        ),
    ];
    for (client, dialect, body, lost, group) in rows {
        let wire = if lost.is_some() {
            Wire::Chat
        } else {
            client.lossy_wire()
        };
        let targets = [Target::new(wire, Answer::Healthy)];
        let rig = Rig::tapped(&targets, lost).await;
        rig.send(client, "r", &body).await;
        let panel = rig.panel_with(1).await;
        let reported = first(&panel, group);
        let text = reported["outline"]["text"].as_str().expect("an outline");

        let mut synthetic: Value =
            serde_json::from_str(&synthetic_body(text, dialect)).expect("JSON");
        assert_ne!(synthetic, body);
        synthetic["model"] = json!(ALIAS);
        synthetic["stream"] = reported["streamed"].clone();
        // An outline holds no names, and a function without one is no function.
        let tools = synthetic.get_mut("tools").and_then(Value::as_array_mut);
        for tool in tools.into_iter().flatten() {
            if tool["type"] == "function" {
                tool["name"] = json!("named");
            }
        }
        let again = Rig::tapped(&targets, lost).await;
        let answer = again.send(client, "r", &synthetic).await;

        assert_eq!(answer.0, 200, "{group}: {}", answer.1);
        let panel = again.panel_with(1).await;
        let row = first(&panel, group);
        assert_eq!(row["id"], reported["id"], "{group}");
        assert_eq!(row["paths"], reported["paths"], "{group}");
        assert_eq!(row["outline"]["text"], text, "{group}");
    }
}

/// A provider that fails as routectl's own code does.
struct Internal {
    mid_stream: bool,
}

#[async_trait::async_trait]
impl routectl_core::Provider for Internal {
    fn id(&self) -> &'static str {
        "internal"
    }
    fn normalize_request(&self, _: &ChatRequest) -> routectl_core::Result<Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: Value) -> routectl_core::Result<ChatResponse> {
        Err(internal())
    }
    async fn complete(&self, _: ChatRequest) -> routectl_core::Result<ChatResponse> {
        Err(internal())
    }
    async fn stream(
        &self,
        _: ChatRequest,
    ) -> routectl_core::Result<BoxStream<'static, routectl_core::Result<ChatChunk>>> {
        if !self.mid_stream {
            return Err(internal());
        }
        let chunk = serde_json::from_value(chat_chunk(&json!({"content": "ok"}), None));
        let items = vec![Ok(chunk.expect("a chunk")), Err(internal())];
        Ok(Box::pin(futures::stream::iter(items)))
    }
}

fn internal() -> routectl_core::Error {
    routectl_core::Error::Internal("synthetic".into())
}

#[tokio::test]
async fn an_error_of_routectls_own_is_listed_whole_and_at_both_ends_of_a_stream() {
    for client in Client::ALL {
        for (streamed, mid_stream) in [(false, false), (true, false), (true, true)] {
            let (config, dir) = one_target_config();
            let mut router = Router::new(Arc::new(config.clone()));
            let provider = Arc::new(Internal { mid_stream });
            let model = ResolvedModel::new("m0", "p0", provider, CUSTOM);
            router.install_resolved_models(BTreeMap::from([("m0".into(), Arc::new(model))]));
            let store = Arc::<ProblemStore>::default();
            let rig = Rig {
                daemon: Daemon::spawn_listing(config, router, Arc::clone(&store)).await,
                store,
                upstreams: Vec::new(),
                _usage: dir,
            };

            rig.send(client, "r", &client.body(streamed)).await;

            let panel = rig.panel_with(1).await;
            let expected = row("internal_error", "openai-compat", client, streamed);
            assert_eq!(listed(&panel), [expected], "{client:?} mid={mid_stream}");
        }
    }
}

/// A config of one Chat target nothing answers for.
fn one_target_config() -> (Config, tempfile::TempDir) {
    let mut config = Config::default();
    config.retry.max_attempts = 1;
    let provider = Wire::Chat.provider("http://127.0.0.1:9");
    config.providers.insert("p0".into(), provider);
    config
        .models
        .insert("m0".into(), ModelEntry::new("p0", CUSTOM));
    config.aliases = BTreeMap::from([(ALIAS.into(), AliasValue::Single("m0".into()))]);
    let (dir, db_path) = usage_dir();
    config.usage.db_path = db_path;
    (config, dir)
}

#[tokio::test]
async fn a_new_daemon_over_the_same_ledger_starts_with_an_empty_list() {
    let rig = Rig::start(&[Target::new(Wire::Chat, Answer::Unreadable)]).await;
    let client = Client::Chat;
    rig.send(client, "r", &client.body(false)).await;
    let before = rig.panel_with(1).await;
    let (mut config, _dir) = one_target_config();
    config.usage.db_path = rig.daemon.usage_db.clone();
    rig.daemon.shutdown().await;

    let router = build(&config).await;
    let daemon = Daemon::spawn(config, router).await;
    let url = format!("{}/status/problems", daemon.base_url);
    let after: Value = reqwest::get(url)
        .await
        .expect("the panel")
        .json()
        .await
        .expect("JSON");

    assert_eq!(listed(&after), []);
    let started = |panel: &Value| panel["data"]["started_ms"].as_i64().expect("a time");
    assert!(started(&after) > started(&before));
}

#[tokio::test]
async fn the_panel_answers_only_a_host_the_daemon_is_known_by() {
    let rig = Rig::start(&[Target::new(Wire::Chat, Answer::Healthy)]).await;
    let url = format!("{}/status/problems", rig.daemon.base_url);
    for (host, status) in [("localhost", 200), ("panel.example.com", 403)] {
        let request = reqwest::Client::new().get(&url).header("host", host);
        let answer = request.send().await.expect("an answer");
        assert_eq!(answer.status().as_u16(), status, "{host}");
    }
}

#[tokio::test]
#[serial_test::serial]
async fn the_list_goes_on_across_a_config_reload() {
    use axum::http::HeaderMap;
    let upstream = Upstream::start(Wire::Messages, Answer::Unreadable).await;
    let dir = tempfile::tempdir().expect("config dir");
    let _home = routectl_testkit::ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let text = format!(
        "version = {}\n[providers.p]\nformat = \"anthropic-messages\"\nbase_url = \"{}\"\n\
         credential = \"{}\"\nauth = \"x-api-key\"\n\n\
         [models.{ALIAS}]\nprovider = \"p\"\nupstream = \"up\"\n",
        routectl_router::CURRENT_CONFIG_VERSION,
        upstream.base,
        file_ref("k"),
    );
    let path = dir.path().join("config.toml");
    std::fs::write(&path, &text).expect("write config");
    let mut config = routectl_router::parse_config(&text).expect("config parses");
    let _usage_dir = super::test_support::isolate_usage_db(&mut config);
    let config = Arc::new(config);
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let (handle, _writer) = super::serve::build_usage_writer(&config);
    let router = Arc::new(arc_swap::ArcSwap::from_pointee(build(&config).await));
    let state = super::AppState::for_test_with_usage(router, handle);
    let json = axum::http::HeaderValue::from_static("application/json");
    let headers = HeaderMap::from_iter([(axum::http::header::CONTENT_TYPE, json)]);
    let turn = || async {
        let answer = crate::handlers::ingress_handle::ingress_handle(
            Arc::clone(&state),
            headers.clone(),
            None,
            Ok(Client::Messages.body(false).to_string().into()),
            crate::ingress::anthropic::AnthropicIngress,
        );
        let answer = Box::pin(answer).await;
        assert_eq!(answer.status().as_u16(), 502);
        axum::body::to_bytes(answer.into_body(), usize::MAX)
            .await
            .expect("a body");
    };
    turn().await;
    let before = state.router.load_full();

    let mut shutdown = super::test_support::never_shutdown();
    let reload = super::reload::handle_config_reload(
        Some(&path),
        &config,
        secrets,
        &state.router,
        &state.usage,
        &mut shutdown,
    );
    Box::pin(reload).await.expect("the reload applies");
    turn().await;

    assert!(
        !Arc::ptr_eq(&before, &state.router.load_full()),
        "a new router"
    );
    let rows = state.problems.snapshot().rows;
    assert_eq!(rows.iter().map(|row| row.count).collect::<Vec<_>>(), [2]);
}
