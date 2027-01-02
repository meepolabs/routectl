//! Which model a row names after a walk over several targets, through the
//! running daemon: a target counts once the request was handed to its
//! provider, and one that was only skipped does not.

use std::time::{Duration, Instant};

use routectl_core::UpstreamReason;
use routectl_router::{
    Config, OverrideEntry, PoolEntry, ProviderEntry, ProviderRuntimePolicy, Router,
};
use serde_json::{Value, json};

use super::observation_reconcile_daemon_tests::WAIT;
use super::problems_rig_tests::{ALIAS, Answer, Client, Rig, Target, Wire, listed_models};
use crate::test_secret::file_ref;

fn first_model() -> &'static str {
    listed_models()[0]
}

fn second_model() -> &'static str {
    listed_models()[1]
}

const FROM_CHAT_TARGET: &str = "openai-compat/non_custom_tool_unrepresentable";
const FROM_MESSAGES_TARGET: &str = "anthropic/search_setting_unsupported";
const FROM_REASONING: &str = "openai-compat/history_reasoning_value_conflict";
const FROM_INGRESS: &str = "openai-responses/namespace_tool_name_collision";

/// One walk: requests that lose nothing and prepare the gates, then the one
/// that is listed.
struct Case {
    name: &'static str,
    targets: Vec<Target>,
    adjust: fn(&mut Config),
    prepare: fn(&Router),
    prepared_by: usize,
    client: Client,
    body: Value,
    /// Upstream calls the listed request makes, per target.
    calls: &'static [usize],
    kind: &'static str,
    model: Option<&'static str>,
    fell_back: bool,
}

fn chat(answer: Answer) -> Target {
    Target {
        model: first_model(),
        ..Target::new(Wire::Chat, answer)
    }
}

fn messages(answer: Answer) -> Target {
    Target {
        model: second_model(),
        ..Target::new(Wire::Messages, answer)
    }
}

fn down() -> Answer {
    Answer::Status(503, "{}".into())
}

const fn unchanged(_: &mut Config) {}

const fn as_built(_: &Router) {}

fn park_first_login(router: &Router) {
    let until = Instant::now() + Duration::from_mins(10);
    assert!(router.park_credential_for_tests("m0", UpstreamReason::CredentialInvalid, until));
}

fn runtime<'a>(config: &'a mut Config, provider: &str) -> &'a mut ProviderRuntimePolicy {
    &mut config
        .providers
        .get_mut(provider)
        .expect("a target's provider")
        .runtime
}

/// Put model `model` on a pool whose one member has no stored login.
fn log_out(config: &mut Config, model: &str) {
    let member = ProviderEntry::openai_compat("http://127.0.0.1:9", "oauth://test-loopback#seat");
    config.providers.insert("seat".into(), member);
    config
        .pools
        .insert("pool".into(), PoolEntry::new(vec!["seat".into()]));
    config
        .models
        .get_mut(model)
        .expect("a target's model")
        .provider = "pool".into();
}

/// The first of two targets is skipped as `adjust` and `prepared_by` earlier
/// requests arrange, and the second serves.
fn first_skipped(
    name: &'static str,
    answer: Answer,
    prepared_by: usize,
    adjust: fn(&mut Config),
) -> Case {
    Case {
        name,
        targets: vec![chat(answer), messages(Answer::Healthy)],
        adjust,
        prepare: as_built,
        prepared_by,
        client: Client::Responses,
        body: Client::Responses.lossy_body(false),
        calls: &[0, 1],
        kind: FROM_MESSAGES_TARGET,
        model: Some(second_model()),
        fell_back: false,
    }
}

fn skipped_first_cases() -> Vec<Case> {
    let mut unpaired = Client::Responses.lossy_body(false);
    unpaired["input"] = json!([
        {"type": "message", "role": "user", "content": "hi"},
        {"type": "function_call_output", "call_id": "c1", "output": "r"},
    ]);
    let mut search_alone = Client::Responses.lossy_body(false);
    search_alone["tools"] = json!([{"type": "web_search", "search_context_size": "low"}]);
    vec![
        first_skipped("breaker open", down(), 1, |config| {
            runtime(config, "p0").circuit_failures = Some(1);
        }),
        Case {
            prepare: park_first_login,
            ..first_skipped("login parked", Answer::Healthy, 0, unchanged)
        },
        first_skipped("no login", Answer::Healthy, 0, |config| {
            log_out(config, "m0");
        }),
        first_skipped("rate limit used up", Answer::Healthy, 1, |config| {
            runtime(config, "p0").rpm_limit = Some(1);
        }),
        Case {
            targets: vec![
                Target {
                    model: first_model(),
                    ..messages(Answer::Healthy)
                },
                messages(Answer::Healthy),
            ],
            body: search_alone,
            ..first_skipped("capability missing", Answer::Healthy, 0, |config| {
                let without_search = OverrideEntry {
                    unsupported: vec!["web_search".into()],
                    ..OverrideEntry::default()
                };
                config
                    .capability
                    .overrides
                    .insert("p0".into(), without_search);
            })
        },
        first_skipped("window too small", Answer::Healthy, 0, |config| {
            config.window_gate.enabled = true;
            config.models.get_mut("m0").expect("a model").context_window = Some(1);
        }),
        Case {
            body: unpaired,
            ..first_skipped("refused by the router", Answer::Healthy, 0, |config| {
                let gemini = ProviderEntry::gemini(file_ref("k"));
                config
                    .providers
                    .insert("p0".into(), gemini.with_base_url("http://127.0.0.1:9"));
            })
        },
    ]
}

fn tried_cases() -> Vec<Case> {
    let mut refused_by_messages = Client::Chat.body(false);
    refused_by_messages["messages"] = json!([
        {"role": "user", "content": "q"},
        {"role": "assistant", "content": null, "reasoning": "a", "reasoning_content": "b",
         "tool_calls": [{"id": "c1", "type": "custom",
                         "custom": {"name": "apply", "input": "x"}}]},
        {"role": "tool", "tool_call_id": "c1", "content": "r"},
    ]);
    let several = |name, targets, calls, kind| Case {
        name,
        targets,
        adjust: unchanged,
        prepare: as_built,
        prepared_by: 0,
        client: Client::Responses,
        body: Client::Responses.lossy_body(false),
        calls,
        kind,
        model: None,
        fell_back: true,
    };
    vec![
        several(
            "first failed, second served",
            vec![chat(down()), messages(Answer::Healthy)],
            &[1, 1],
            FROM_MESSAGES_TARGET,
        ),
        Case {
            client: Client::Chat,
            body: refused_by_messages.clone(),
            ..several(
                "first refused by its provider, second served",
                vec![messages(Answer::Healthy), chat(Answer::Healthy)],
                &[0, 1],
                FROM_REASONING,
            )
        },
        Case {
            client: Client::Chat,
            body: refused_by_messages,
            ..several(
                "first failed, second refused by its provider",
                vec![chat(down()), messages(Answer::Healthy)],
                &[1, 0],
                FROM_REASONING,
            )
        },
        Case {
            model: Some(first_model()),
            fell_back: false,
            adjust: |config| config.retry.max_attempts = 2,
            ..several(
                "one target tried twice",
                vec![chat(down())],
                &[2],
                FROM_CHAT_TARGET,
            )
        },
        Case {
            model: Some(second_model()),
            fell_back: false,
            ..several(
                "two targets of one model",
                vec![messages(down()), messages(Answer::Healthy)],
                &[1, 1],
                FROM_MESSAGES_TARGET,
            )
        },
        Case {
            model: Some(first_model()),
            fell_back: false,
            adjust: |config| runtime(config, "p1").rpm_limit = Some(1),
            prepared_by: 1,
            ..several(
                "first failed, second over its rate limit",
                vec![chat(down()), messages(Answer::Healthy)],
                &[1, 0],
                FROM_CHAT_TARGET,
            )
        },
        Case {
            model: Some(first_model()),
            fell_back: false,
            adjust: |config| log_out(config, "m1"),
            ..several(
                "first failed, second without a login",
                vec![chat(down()), messages(Answer::Healthy)],
                &[1, 0],
                FROM_CHAT_TARGET,
            )
        },
        Case {
            fell_back: false,
            adjust: |config| log_out(config, "m0"),
            body: json!({"model": ALIAS, "input": "hi", "tools": [
                {"type": "function", "name": "f", "parameters": {"type": "object"}},
                {"type": "namespace", "name": "ns", "tools": [
                    {"type": "function", "name": "f", "parameters": {"type": "object"}}]},
            ]}),
            ..several(
                "none tried",
                vec![chat(Answer::Healthy)],
                &[0],
                FROM_INGRESS,
            )
        },
    ]
}

/// The row of `kind`, once it is listed.
async fn row_of(rig: &Rig, kind: &str, name: &str) -> Value {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let panel = rig.panel().await;
        let rows = panel["data"]["known_limits"].as_array().expect("rows");
        if let Some(row) = rows.iter().find(|row| row["kind"] == kind) {
            return row.clone();
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{name}: no {kind} in {panel:#}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn a_row_names_the_model_unless_targets_of_different_models_were_tried() {
    let mut wrong = Vec::new();
    for case in skipped_first_cases().into_iter().chain(tried_cases()) {
        let name = case.name;
        let rig = Rig::prepared(&case.targets, None, case.adjust, case.prepare).await;
        for n in 0..case.prepared_by {
            let id = format!("before{n}");
            rig.send(case.client, &id, &case.client.body(false)).await;
        }
        let before = rig.calls();

        rig.send(case.client, "r", &case.body).await;

        let row = row_of(&rig, case.kind, name).await;
        let made: Vec<usize> = rig
            .calls()
            .iter()
            .zip(before)
            .map(|(after, before)| after - before)
            .collect();
        assert_eq!(made, case.calls, "{name}: premise: the calls made");
        assert_eq!(row["count"], 1, "{name}: premise: one request is listed");
        let said = (row["model"].as_str(), row["fell_back"].as_bool());
        if said != (case.model, Some(case.fell_back)) {
            wrong.push(format!("{name}: {said:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
