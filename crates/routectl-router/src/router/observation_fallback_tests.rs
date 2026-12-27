//! The request observation slot survives the per-attempt `routectl_internal`
//! rebuild, so every chain attempt bumps the one slot the caller kept; the
//! Responses cache breakpoints ride the same rebuild.
use std::sync::Arc;

use async_trait::async_trait;
use futures::stream::BoxStream;
use parking_lot::Mutex;
use routectl_core::{
    ChatChunk, ChatResponse, Choice, Error, Message, MessageContent, Provider, ReplyReadFailure,
    RequestObservation, ResponsesCacheBreakpoint, Result, Role, ServedIdentity,
};
use serde_json::json;

use super::*;
use crate::config::{AliasValue, RetryPolicy};
use crate::resolved::ResolvedModel;
use crate::router::chain::into_one_dispatch_target;
use crate::router::{Router, RouterOptions};

type Captured = Arc<Mutex<Vec<ChatRequest>>>;

/// Records every request it is handed and bumps the slot it carries: a
/// failing entry adds one wire loss and answers a fallbackable 503, a serving
/// entry adds one local refusal and answers.
struct BumpingProvider {
    captured: Captured,
    fails: bool,
}

#[async_trait]
impl Provider for BumpingProvider {
    fn id(&self) -> &'static str {
        "bumping"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("bumping", "unused"))
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        if let Some(slot) = &req.routectl_internal.observation {
            if self.fails {
                slot.add_wire_losses(1);
            } else {
                slot.add_local_refusal();
            }
        }
        let model = req.model.clone();
        self.captured.lock().push(req);
        if self.fails {
            return Err(Error::upstream("bumping", 503, "down; fall back"));
        }
        Ok(ok_response(model))
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        unreachable!()
    }
}

fn ok_response(model: String) -> ChatResponse {
    ChatResponse {
        id: "ok".into(),
        model,
        created: 0,
        choices: vec![Choice {
            logprobs: None,
            index: 0,
            message: Message {
                refusal: None,
                role: Role::Assistant,
                content: MessageContent::Text("ok".into()),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: serde_json::Map::new(),
            },
            finish_reason: Some("stop".into()),
            matched_stop_sequence: None,
        }],
        usage: Some(routectl_core::Usage::default()),
        routectl_provider: None,
        extras: Default::default(),
        upstream_meta: None,
    }
}

#[test]
fn apply_layered_overlays_carries_the_observation_slot() {
    let model = Arc::new(ResolvedModel::new(
        "nick",
        "test-prov",
        Arc::new(BumpingProvider {
            captured: Captured::default(),
            fails: false,
        }),
        "claude-x",
    ));
    let target = into_one_dispatch_target(model);
    let kept = RequestObservation::new();
    let mut req = ChatRequest::default();
    req.routectl_internal.observation = Some(kept.clone());

    for attempt in 1..=2 {
        apply_layered_overlays(&Config::default(), &target, &mut req);
        let carried = req
            .routectl_internal
            .observation
            .as_ref()
            .unwrap_or_else(|| panic!("attempt {attempt}: slot must be carried"));
        carried.add_local_refusal();
        assert_eq!(
            kept.snapshot().local_refusals,
            attempt,
            "attempt {attempt}: a bump through the carried slot reaches the kept one",
        );
    }
}

#[test]
fn apply_layered_overlays_leaves_an_absent_slot_absent() {
    let model = Arc::new(ResolvedModel::new(
        "nick",
        "test-prov",
        Arc::new(BumpingProvider {
            captured: Captured::default(),
            fails: false,
        }),
        "claude-x",
    ));
    let target = into_one_dispatch_target(model);
    let mut req = ChatRequest::default();

    apply_layered_overlays(&Config::default(), &target, &mut req);

    assert!(req.routectl_internal.observation.is_none());
}

/// Two-entry chain: the first entry 503s, the second serves.
fn two_entry_chain() -> (Router, Captured, Captured) {
    let mut config = Config {
        retry: RetryPolicy {
            max_attempts: 1,
            initial_backoff_ms: 0,
            ..Default::default()
        },
        ..Config::default()
    };
    config.aliases.insert(
        "flow".into(),
        AliasValue::Chain(vec!["entry1".into(), "entry2".into()]),
    );
    let first = Captured::default();
    let second = Captured::default();
    let mut models: BTreeMap<String, Arc<ResolvedModel>> = BTreeMap::new();
    for (nick, captured, fails) in [("entry1", &first, true), ("entry2", &second, false)] {
        let provider: Arc<dyn Provider> = Arc::new(BumpingProvider {
            captured: Arc::clone(captured),
            fails,
        });
        models.insert(
            nick.into(),
            Arc::new(ResolvedModel::new(nick, "p", provider, "upstream")),
        );
    }
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(models);
    (router, first, second)
}

#[tokio::test]
async fn fallback_attempt_bumps_the_slot_the_caller_kept() {
    let (router, first, second) = two_entry_chain();
    let kept = RequestObservation::new();
    let mut req = ChatRequest {
        model: "flow".into(),
        ..Default::default()
    };
    req.routectl_internal.observation = Some(kept.clone());

    router.complete(req).await.expect("the second entry serves");

    assert_eq!(first.lock().len(), 1, "the first entry is tried once");
    let second = second.lock();
    assert_eq!(second.len(), 1, "the chain falls back to the second entry");
    let snap = kept.snapshot();
    assert_eq!(snap.wire_losses, 1, "the first attempt's bump is kept");
    assert_eq!(
        snap.local_refusals, 1,
        "the fallback attempt's bump is kept"
    );
    let fallback_slot = second[0]
        .routectl_internal
        .observation
        .as_ref()
        .expect("the fallback attempt carries the slot");
    fallback_slot.add_missing_terminal();
    assert_eq!(
        kept.snapshot().missing_terminals,
        1,
        "the fallback attempt's slot is a clone of the kept one",
    );
}

/// Two-entry chain over distinct anthropic-api providers whose models draw
/// from labelled OAuth seats, so every served-identity field is populated
/// and differs between the hops: the first entry 503s, the second serves.
fn two_seated_entry_chain() -> Router {
    let mut config = Config {
        retry: RetryPolicy {
            max_attempts: 1,
            initial_backoff_ms: 0,
            ..Default::default()
        },
        ..Config::default()
    };
    config.aliases.insert(
        "flow".into(),
        AliasValue::Chain(vec!["entry1".into(), "entry2".into()]),
    );
    let mut models: BTreeMap<String, Arc<ResolvedModel>> = BTreeMap::new();
    for (nick, provider_name, fails) in [("entry1", "prov1", true), ("entry2", "prov2", false)] {
        config.providers.insert(
            provider_name.into(),
            crate::config::ProviderEntry::anthropic_api(format!("oauth://{provider_name}")),
        );
        let provider: Arc<dyn Provider> = Arc::new(BumpingProvider {
            captured: Captured::default(),
            fails,
        });
        let model = ResolvedModel::new(nick, provider_name, provider, format!("{nick}-upstream"))
            .with_auth_secret_ref(routectl_auth::SecretRef::OAuth {
                provider: provider_name.into(),
                label: Some("work".into()),
            });
        models.insert(nick.into(), Arc::new(model));
    }
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(models);
    router
}

fn flow_request(max_tokens: Option<u32>, slot: &RequestObservation) -> ChatRequest {
    let mut req = ChatRequest {
        model: "flow".into(),
        max_tokens,
        ..Default::default()
    };
    req.routectl_internal.observation = Some(slot.clone());
    req
}

/// Mutation check: delete the `set_last_target` call after `mark_target` in
/// the walk -> red (no last target).
#[tokio::test]
async fn two_hop_fallback_names_the_second_target_as_last_target() {
    let router = two_seated_entry_chain();
    let kept = RequestObservation::new();

    let dispatched = router
        .complete_with_options(flow_request(None, &kept), RouterOptions::new())
        .await;

    assert!(
        dispatched.result.is_ok(),
        "premise: the second entry serves"
    );
    assert_eq!(dispatched.meta.fallback_count, 1, "premise: one hop");
    let expected = ServedIdentity {
        alias: Some("flow".into()),
        model: Some("entry2".into()),
        upstream: Some("entry2-upstream".into()),
        provider: Some("prov2".into()),
        provider_kind: Some("anthropic-api".into()),
        seat: Some("prov2#work".into()),
    };
    assert_eq!(kept.snapshot().last_target, Some(expected));
}

#[tokio::test]
async fn a_walk_stopped_before_fallback_still_names_the_target_tried() {
    let (router, _first, _second) = two_entry_chain();
    let kept = RequestObservation::new();
    let mut opts = RouterOptions::new();
    opts.disable_fallbacks = true;

    let dispatched = router
        .complete_with_options(flow_request(None, &kept), opts)
        .await;

    assert!(dispatched.result.is_err(), "premise: the first entry fails");
    let last = kept.snapshot().last_target.expect("a target was tried");
    assert_eq!(last.model.as_deref(), Some("entry1"));
}

/// Mutation check: delete the `set_probe` call beside `is_probe_request` in
/// the walk -> red on the probe row; write `true` unconditionally -> red on
/// the non-probe rows.
#[tokio::test]
async fn probe_flag_follows_max_tokens_against_the_probe_threshold() {
    let threshold = RetryPolicy::default().probe_max_tokens;
    let cases = [
        ("at the threshold", Some(threshold), true),
        ("above the threshold", Some(threshold + 1), false),
        ("no max_tokens", None, false),
    ];
    for (name, max_tokens, expected) in cases {
        let (router, _first, _second) = two_entry_chain();
        let kept = RequestObservation::new();

        drop(
            router
                .complete_with_options(flow_request(max_tokens, &kept), RouterOptions::new())
                .await,
        );

        assert_eq!(kept.snapshot().probe, expected, "{name}");
    }
}

#[tokio::test]
async fn responses_cache_breakpoints_survive_the_per_attempt_rebuild() {
    let (router, first, second) = two_entry_chain();
    let recorded = vec![
        ResponsesCacheBreakpoint {
            ordinal: Some(0),
            text_digest: "a".repeat(64),
            value: json!({ "mode": "explicit" }),
            client_pointer: "/input/0/content/0".into(),
        },
        ResponsesCacheBreakpoint {
            ordinal: None,
            text_digest: "b".repeat(64),
            value: json!(true),
            client_pointer: "/input/1/content/0".into(),
        },
    ];
    let mut req = ChatRequest {
        model: "flow".into(),
        ..Default::default()
    };
    req.routectl_internal.responses_cache_breakpoints = recorded.clone();

    Box::pin(router.complete(req))
        .await
        .expect("the second entry serves");

    let first = first.lock();
    let second = second.lock();
    assert_eq!(first.len(), 1, "the first entry is tried once");
    assert_eq!(second.len(), 1, "the chain falls back to the second entry");
    assert_eq!(
        first[0].routectl_internal.responses_cache_breakpoints, recorded,
        "first chain attempt carries the breakpoints",
    );
    assert_eq!(
        second[0].routectl_internal.responses_cache_breakpoints, recorded,
        "second chain attempt carries the breakpoints",
    );
}

#[tokio::test]
async fn responses_namespaces_survive_the_per_attempt_rebuild() {
    let (router, first, second) = two_entry_chain();
    let mut recorded = routectl_core::schema::ResponsesNamespaces::default();
    recorded.members.insert("member_fn".into(), "ns_one".into());
    recorded
        .containers
        .push(routectl_core::schema::ResponsesNamespaceContainer {
            index: 1,
            raw: json!({"type": "namespace", "name": "ns_one", "tools": []}),
        });
    let mut req = ChatRequest {
        model: "flow".into(),
        ..Default::default()
    };
    req.routectl_internal.responses_namespaces = recorded.clone();

    Box::pin(router.complete(req))
        .await
        .expect("the second entry serves");

    let first = first.lock();
    let second = second.lock();
    assert_eq!(first.len(), 1, "the first entry is tried once");
    assert_eq!(second.len(), 1, "the chain falls back to the second entry");
    assert_eq!(
        first[0].routectl_internal.responses_namespaces, recorded,
        "first chain attempt carries the record",
    );
    assert_eq!(
        second[0].routectl_internal.responses_namespaces, recorded,
        "second chain attempt carries the record",
    );
}

#[tokio::test]
async fn responses_developer_turns_survive_the_per_attempt_rebuild() {
    let (router, first, second) = two_entry_chain();
    let recorded = vec![0, 3];
    let mut req = ChatRequest {
        model: "flow".into(),
        ..Default::default()
    };
    req.routectl_internal.responses_developer_turns = recorded.clone();

    Box::pin(router.complete(req))
        .await
        .expect("the second entry serves");

    let first = first.lock();
    let second = second.lock();
    assert_eq!(first.len(), 1, "the first entry is tried once");
    assert_eq!(second.len(), 1, "the chain falls back to the second entry");
    assert_eq!(
        first[0].routectl_internal.responses_developer_turns, recorded,
        "first chain attempt carries the record",
    );
    assert_eq!(
        second[0].routectl_internal.responses_developer_turns, recorded,
        "second chain attempt carries the record",
    );
}

#[tokio::test]
async fn responses_item_members_survive_the_per_attempt_rebuild() {
    let (router, first, second) = two_entry_chain();
    let mut recorded = routectl_core::ResponsesInputItemMembers::default();
    let mut members = serde_json::Map::new();
    members.insert("id".into(), json!("fc_1"));
    recorded.function_call.insert(
        "call_1".into(),
        routectl_core::ResponsesItemMemberEntry {
            client_pointer: "/input/1".into(),
            members,
        },
    );
    let mut req = ChatRequest {
        model: "flow".into(),
        ..Default::default()
    };
    req.routectl_internal.responses_item_members = recorded.clone();

    Box::pin(router.complete(req))
        .await
        .expect("the second entry serves");

    let first = first.lock();
    let second = second.lock();
    assert_eq!(first.len(), 1, "the first entry is tried once");
    assert_eq!(second.len(), 1, "the chain falls back to the second entry");
    assert_eq!(
        first[0].routectl_internal.responses_item_members, recorded,
        "first chain attempt carries the record",
    );
    assert_eq!(
        second[0].routectl_internal.responses_item_members, recorded,
        "second chain attempt carries the record",
    );
}

#[derive(Clone, Copy)]
enum Answer {
    Unreadable,
    Refused,
}

/// Gives `answers` in turn; one that cannot be read is noted on the slot.
struct ReadFailing {
    answers: Mutex<Vec<Answer>>,
}

#[async_trait]
impl Provider for ReadFailing {
    fn id(&self) -> &'static str {
        "read-failing"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("read-failing", "unused"))
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        let answer = self.answers.lock().remove(0);
        let slot = req.routectl_internal.observation.expect("a slot");
        slot.note_translation_drop("lane-a", "class-a");
        match answer {
            Answer::Unreadable => {
                slot.note_reply_read_failure(ReplyReadFailure::Unreadable);
                Err(Error::Streaming("cannot read".into()))
            }
            Answer::Refused => Err(Error::upstream("read-failing", 503, "down")),
        }
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        unreachable!()
    }
}

/// Each attempt starts without the read failure of the one before it, on the
/// next target and on a retry of the same one, and keeps what that attempt
/// lost.
#[tokio::test]
async fn an_attempt_starts_without_the_read_failure_of_the_one_before() {
    use Answer::{Refused, Unreadable};
    let rows = [
        ("last attempt unreadable", Refused, Unreadable, true),
        ("first attempt unreadable", Unreadable, Refused, false),
    ];
    for (name, first, second, noted) in rows {
        for same_target in [true, false] {
            let chain: Vec<Vec<_>> = if same_target {
                vec![vec![first, second]]
            } else {
                vec![vec![first], vec![second]]
            };
            let mut config = Config::default();
            config.retry.max_attempts = if same_target { 2 } else { 1 };
            config.retry.initial_backoff_ms = 0;
            config.retry.jitter_ms = 0;
            let names: Vec<String> = (0..chain.len()).map(|n| format!("entry{n}")).collect();
            config
                .aliases
                .insert("flow".into(), AliasValue::Chain(names.clone()));
            let mut router = Router::new(Arc::new(config));
            router.install_resolved_models(
                names
                    .into_iter()
                    .zip(chain)
                    .map(|(nick, answers)| {
                        let provider = Arc::new(ReadFailing {
                            answers: Mutex::new(answers),
                        });
                        let model = ResolvedModel::new(&nick, "p", provider, "upstream");
                        (nick, Arc::new(model))
                    })
                    .collect(),
            );
            let kept = RequestObservation::new();

            let dispatched = router
                .complete_with_options(flow_request(None, &kept), RouterOptions::new())
                .await;

            assert!(dispatched.result.is_err(), "{name}, {same_target}");
            assert_eq!(dispatched.meta.attempt_count, 2, "{name}, {same_target}");
            let snapshot = kept.snapshot();
            assert_eq!(
                snapshot.reply_read_failure.is_some(),
                noted,
                "{name}, same target: {same_target}"
            );
            assert_eq!(snapshot.translation_drops, 1, "{name}: the loss stays");
        }
    }
}
