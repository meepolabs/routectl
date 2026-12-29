//! What a read-only surface says a learned refusal does, against what each lane
//! was really sent and which target served.

use super::freeform_routing_tests::flat_freeform_alone;
use super::*;
use crate::router::class_observe::DispatchSurface;
use crate::state_key::StateKey;
use routectl_core::ContentPart;
use routectl_core::wire_check::EgressKind;

const LANES: [Lane; 8] = [
    Lane::Anthropic,
    Lane::Invoke,
    Lane::Converse,
    Lane::ConverseOther,
    Lane::Chat,
    Lane::Gemini,
    Lane::Responses,
    Lane::ResponsesMantle,
];

/// One refused capability: requests that use it in the forms clients send, a
/// text that is on the wire exactly when a lane was sent it, and the lanes the
/// surface must confirm an effect on.
struct Refusal {
    name: &'static str,
    key: String,
    uses: Vec<ChatRequest>,
    mark: &'static str,
    effect: &'static str,
    confirmed: &'static [Lane],
    /// Lanes that are sent a form and still get no effect: the tool type could
    /// be another client's, whose form they are not sent.
    undecided: &'static [Lane],
    /// Whether a lane that is not sent the capability keeps its place, so a
    /// confirmed move there would be false.
    stays_unsent: bool,
}

fn from_anthropic(tool: Value) -> ChatRequest {
    request(
        RequestProvenance::AnthropicIngress,
        vec![function_tool("shell"), ToolDef::Other(tool)],
    )
}

fn from_responses(tool: Value) -> ChatRequest {
    request(
        RequestProvenance::ResponsesIngress,
        vec![function_tool("shell"), ToolDef::Other(tool)],
    )
}

fn plain(provenance: RequestProvenance) -> ChatRequest {
    ChatRequest {
        tools: None,
        ..request(provenance, vec![])
    }
}

fn with_format() -> ChatRequest {
    ChatRequest {
        response_format: Some(json!({"type": "json_schema", "json_schema": {
            "name": "r", "schema": {"type": "object", "properties": {}}}})),
        ..plain(RequestProvenance::OpenaiIngress)
    }
}

fn with_tool_change() -> ChatRequest {
    let parts: Vec<ContentPart> = serde_json::from_value(json!([
        {"type": "tool_addition", "tools": [{"name": "lookup"}]},
        {"type": "text", "text": "lookup is available"},
    ]))
    .expect("client blocks decode");
    let base = plain(RequestProvenance::AnthropicIngress);
    let turn = |role, content| Message {
        role,
        content,
        ..base.messages[0].clone()
    };
    ChatRequest {
        messages: vec![
            turn(Role::User, MessageContent::Text("first".into())),
            turn(Role::System, MessageContent::Parts(parts)),
            turn(Role::User, MessageContent::Text("second".into())),
        ]
        .into(),
        ..base
    }
}

fn with_flag() -> ChatRequest {
    ChatRequest {
        anthropic_beta: vec!["some-flag-2026-01-01".into()],
        ..plain(RequestProvenance::AnthropicIngress)
    }
}

const MOVES: &str = "may_move";
const REMOVES: &str = "removed";

fn refusals() -> Vec<Refusal> {
    use Lane::{Anthropic, Chat, Converse, Gemini, Invoke, Responses};
    let row = |name, key: &str, uses, mark, confirmed| Refusal {
        name,
        key: key.into(),
        uses,
        mark,
        effect: MOVES,
        confirmed,
        undecided: &[],
        stays_unsent: false,
    };
    vec![
        // A search offered beside other tools is left out and moves nothing.
        row(
            "web search",
            WEB_SEARCH,
            vec![claude_search(), codex_search()],
            "\"web_search",
            &[Anthropic, Invoke, Converse, Responses],
        ),
        row(
            "dated Responses web search",
            "web_search_2025_08_26",
            vec![request(
                RequestProvenance::ResponsesIngress,
                vec![ToolDef::Other(json!({"type": "web_search_2025_08_26"}))],
            )],
            "\"web_search",
            &[Anthropic, Responses],
        ),
        Refusal {
            stays_unsent: true,
            ..row(
                "freeform tool",
                "custom",
                vec![request(
                    RequestProvenance::ResponsesIngress,
                    vec![function_tool("shell"), flat_freeform_alone()],
                )],
                "\"free\"",
                &[Responses],
            )
        },
        row(
            "computer use",
            "computer_use",
            vec![
                from_anthropic(json!({"type": "computer_20250124", "name": "computer"})),
                from_responses(json!({"type": "computer"})),
            ],
            "\"computer",
            &[Anthropic, Invoke, Converse, Gemini, Responses],
        ),
        Refusal {
            undecided: &[Converse, Gemini],
            ..row(
                "an Anthropic tool type",
                "bash",
                vec![from_anthropic(
                    json!({"type": "bash_20250124", "name": "bash"}),
                )],
                "\"bash",
                &[Anthropic, Invoke, Responses],
            )
        },
        row(
            "a Responses tool type",
            "file_search",
            vec![from_responses(
                json!({"type": "file_search", "vector_store_ids": ["v"]}),
            )],
            "\"file_search",
            &[Anthropic, Invoke, Responses],
        ),
        row(
            "forced tool choice",
            "forced_tool_choice",
            vec![choosing(
                request(
                    RequestProvenance::OpenaiIngress,
                    vec![function_tool("shell")],
                ),
                json!("required"),
            )],
            "\"tool_choice\"|\"toolChoice\"|\"ANY\"",
            &LANES,
        ),
        row(
            "structured output",
            "structured_output",
            vec![with_format()],
            "\"json_schema\"|\"responseMimeType\"",
            &[
                Anthropic,
                Invoke,
                Converse,
                Chat,
                Gemini,
                Responses,
                Lane::ResponsesMantle,
            ],
        ),
        Refusal {
            effect: REMOVES,
            ..row(
                "advisor",
                "advisor",
                vec![from_anthropic(
                    json!({"type": "advisor_20260301", "name": "advisor"}),
                )],
                "\"advisor",
                &[Anthropic, Invoke, Converse, Gemini, Responses],
            )
        },
        Refusal {
            effect: REMOVES,
            ..row(
                "tool changes",
                "tool_changes",
                vec![with_tool_change()],
                "tool_addition",
                &[Anthropic, Invoke],
            )
        },
        Refusal {
            effect: REMOVES,
            ..row(
                "beta flag",
                &crate::beta_capability::beta_capability_key("some-flag-2026-01-01")
                    .expect("a well-formed flag"),
                vec![with_flag()],
                "some-flag",
                &[Anthropic, Invoke, Converse],
            )
        },
    ]
}

/// Whether the last request to `target` carried one of the `|`-separated texts
/// of `mark`, in its body or its beta header.
async fn carried(chain: &Chain, target: usize, mark: &str) -> bool {
    let received = chain.servers[target].received_requests().await;
    let received = received.expect("recording");
    let last = received.last().expect("one request");
    let flags = last
        .headers
        .get("anthropic-beta")
        .map_or("", |value| value.to_str().expect("an ASCII header"));
    let sent = format!("{flags} {}", String::from_utf8_lossy(&last.body));
    mark.split('|').any(|text| sent.contains(text))
}

/// The surface confirms a move, or a removal, exactly on the lanes that are
/// sent the capability in some form, bar the undecided ones named in the table;
/// there a refused target yields to the next one, or serves without what was
/// removed.
///
/// Mutation checks: drop the `lane_sends` call from `resolution_holds` -> red on
/// the chat lane's web search; drop `sends_beta_flags` there -> red on the chat
/// lane's beta flag; read the forced choice arm of `lane_sends` as `false`, or any
/// other arm as `true` -> red on its row.
#[tokio::test]
async fn a_shown_effect_is_what_the_lane_was_sent_and_which_target_served() {
    for refusal in refusals() {
        for lane in LANES {
            let row = format!("{} on {lane:?}", refusal.name);
            let mut is_sent = false;
            for (form, req) in refusal.uses.iter().enumerate() {
                // Arrange
                let open = Chain::start(&[(lane, Restriction::None)]).await;
                let lanes = [
                    (lane, Restriction::Learned),
                    (Lane::Anthropic, Restriction::None),
                ];
                let answers = vec![lane.answer(), Lane::Anthropic.answer()];
                let chain = Chain::restricting(&refusal.key, &lanes, answers).await;

                // Act
                let control = open.complete(req.clone()).await;
                let out = chain.complete(req.clone()).await;
                let lane_key = format!("p0#{}", lane.upstream());
                let (_, effect) = chain
                    .router
                    .shown_refusal_for_tests(&lane_key, &refusal.key);

                // Assert
                let row = format!("{row}, form {form}");
                assert!(control.result.is_ok(), "{row}: {:?}", control.result.err());
                assert!(out.result.is_ok(), "{row}: {:?}", out.result.err());
                let is_form_sent = carried(&open, 0, refusal.mark).await;
                let hits = chain.hits().await;
                let want = refusal.confirmed.contains(&lane).then_some(refusal.effect);
                assert_eq!(effect, want, "{row}");
                if is_form_sent && refusal.effect == MOVES {
                    assert_eq!(hits, [0, 1], "{row}: the next target serves");
                }
                if is_form_sent && refusal.effect == REMOVES {
                    assert_eq!(hits, [1, 0], "{row}: the target keeps its place");
                    assert!(!carried(&chain, 0, refusal.mark).await, "{row}: left out");
                }
                if !is_form_sent && refusal.stays_unsent {
                    assert_eq!(hits, [1, 0], "{row}: nothing to move for");
                }
                is_sent |= is_form_sent;
            }
            let is_shown = refusal.confirmed.contains(&lane) || refusal.undecided.contains(&lane);
            assert_eq!(is_sent, is_shown, "{row}: what the lane was sent");
        }
    }
}

/// Once a refusal is due, the surface says that and nothing else, for every
/// capability on every lane, whether or not the lane is ever sent it. Nothing
/// is removed for it and no target is passed over, so what an acting refusal
/// does is no longer said. While another request holds the re-test nothing is
/// said. The one exception is a lane that cannot carry a beta flag at all.
///
/// Mutation check: leave `is_due` out of `LearnedRefusalAnswers::collect` -> red.
#[tokio::test]
async fn a_due_refusal_says_only_that_it_is_due_and_removes_or_moves_nothing() {
    for refusal in refusals() {
        for lane in LANES {
            let lane_key = format!("p0#{}", lane.upstream());
            let is_flag = refusal.name == "beta flag";
            let want = if is_flag && lane == Lane::ConverseOther {
                ("withhold", None)
            } else {
                ("reprobe", Some("due"))
            };
            for (form, req) in refusal.uses.iter().enumerate() {
                // Arrange
                let row = format!("{} on {lane:?}, form {form}", refusal.name);
                let open = Chain::start(&[(lane, Restriction::None)]).await;
                let chain = |restriction| {
                    let lanes = [(lane, restriction), (Lane::Anthropic, Restriction::None)];
                    let answers = vec![lane.answer(), Lane::Anthropic.answer()];
                    let key = refusal.key.clone();
                    async move { Chain::restricting(&key, &lanes, answers).await }
                };
                let due = chain(Restriction::Lapsed).await;
                let held = chain(Restriction::LapsedHeld).await;
                let shown = |chain: &Chain| {
                    chain
                        .router
                        .shown_refusal_for_tests(&lane_key, &refusal.key)
                };

                // Act
                let said = [&due, &held].map(shown);
                let control = open.complete(req.clone()).await;
                let out = due.complete(req.clone()).await;

                // Assert
                assert_eq!(said, [want, (want.0, None)], "{row}");
                assert!(control.result.is_ok(), "{row}: {:?}", control.result.err());
                assert!(out.result.is_ok(), "{row}: {:?}", out.result.err());
                if carried(&open, 0, refusal.mark).await {
                    assert_eq!(due.hits().await, [1, 0], "{row}: keeps its place");
                    assert!(carried(&due, 0, refusal.mark).await, "{row}: sent");
                }
            }
        }
    }
}

// ---- what a tier other than the learned one decides ------------------------

/// The provider entry of each kind a request can go out on, `None` for the one
/// that sends nothing. A new kind does not compile until it has one.
fn entry_of(kind: EgressKind) -> Option<String> {
    let managed = |format: &str| {
        format!(
            "format = \"{format}\"\ncloud = {{ name = \"aws\", region = \"us-east-1\" }}\n\
             credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n"
        )
    };
    match kind {
        EgressKind::AnthropicApi => Some(Lane::Anthropic.entry().into()),
        EgressKind::AnthropicApiMantle => Some(managed("anthropic-messages")),
        EgressKind::BedrockInvoke => Some(Lane::Invoke.entry().into()),
        EgressKind::BedrockConverse => Some(Lane::Converse.entry().into()),
        EgressKind::OpenaiCompat => Some(Lane::Chat.entry().into()),
        EgressKind::OpenaiCompatMantle => Some(managed("openai-chat")),
        EgressKind::OpenaiResponses => Some(Lane::Responses.entry().into()),
        EgressKind::OpenaiResponsesMantle => Some(Lane::ResponsesMantle.entry().into()),
        EgressKind::Gemini => Some(Lane::Gemini.entry().into()),
        EgressKind::Local => None,
    }
}

/// A chain of `entry` then `next`, built but never dialed, with a key listed as
/// `unsupported` on the first entry when `restricted` names one.
async fn undialed(entry: &str, upstream: &str, next: Lane, restricted: Option<&str>) -> Router {
    let limit = restricted.map_or_else(String::new, |key| {
        format!("[capability.overrides.p0]\nunsupported = [\"{key}\"]\n")
    });
    let text = format!(
        "[providers.p0]\n{entry}[providers.p1]\n{}{limit}\
         [aliases]\n\"{ALIAS}\" = [\"m0\", \"m1\"]\n",
        next.entry()
    );
    let config: Config = toml::from_str(&text).expect("valid test toml");
    let mut router = Router::new(Arc::new(config));
    let jar = ScratchJar::new();
    let provider = Lane::Chat.provider("http://127.0.0.1:1", &jar).await;
    let model = |i: usize, upstream: &str| {
        let nickname = format!("m{i}");
        let model = ResolvedModel::new(
            nickname.clone(),
            format!("p{i}"),
            Arc::clone(&provider),
            upstream,
        );
        (nickname, Arc::new(model))
    };
    router.install_resolved_models([model(0, upstream), model(1, next.upstream())].into());
    router
}

/// Whether the chain `router` dispatches `req` on drops the first entry, or
/// leaves the capability out for it.
fn acts_on_first(router: &Router, req: &ChatRequest) -> bool {
    let (chain, _) = router
        .dispatch_chain_for_request(req, DispatchSurface::Complete)
        .expect("a chain");
    chain
        .iter()
        .find(|target| target.provider_name == "p0")
        .is_none_or(|first| !first.strip_capabilities.is_empty())
}

/// Whether the read-only surfaces are told that the first entry's own policy
/// restricts `key`: some tier acts on it, and dispatch carries that out there.
fn is_told_restricted(router: &Router, upstream: &str, key: &str) -> bool {
    use crate::capability_precedence::{
        CellContext, DisplayInputs, Routing, Wire, resolve_display,
    };
    let lane = StateKey::parse(&format!("p0#{upstream}")).expect("a lane key");
    let kind = router.config.providers["p0"].kind_str();
    let shown = resolve_display(DisplayInputs {
        pinned: false,
        override_verdict: router.override_registry().resolve("p0", "m0", key, kind),
        learned: None,
        refusal_answer: None,
        seed: crate::beta_seed::seed_state_for_key(
            router.learned_capabilities.seed_scope(),
            kind,
            key,
            || false,
        ),
        ctx: CellContext::for_lane(&router.config, "p0", upstream, key),
    });
    (shown.routing() != Routing::Keep || shown.wire() != Wire::Send)
        && crate::router::dispatch_carries_out(&router.config, &lane, key, &shown)
}

/// An `unsupported` override on every capability a request can carry to the
/// chain filter, on every kind of entry: the surfaces call the entry restricted
/// exactly when the filter drops it, or leaves the capability out for it, on
/// some form of a request that uses the capability. The next entry is sent
/// neither a search nor a freeform tool.
///
/// Mutation checks: drop the `must_support` arm of `dispatch_carries_out` -> red
/// on computer use on a chat entry; answer yes there for every yieldable key ->
/// red on web search on a chat entry.
#[tokio::test]
async fn an_override_restricts_exactly_the_lanes_the_filter_applies_it_to() {
    // Arrange
    let rows = refusals();
    let known = routectl_core::capability::WELL_KNOWN_CAPABILITY_KEYS
        .iter()
        .copied()
        .chain(crate::capability_strip::strippable_keys())
        .chain(crate::feature_keys::FREEFORM_KEYS)
        .chain([crate::feature_keys::TOOL_CHANGES]);
    for key in known.filter(|key| crate::feature_keys::request_can_yield(key)) {
        assert!(rows.iter().any(|row| row.key == key), "no row for {key}");
    }
    let mut lanes: Vec<(String, String, &str)> = EgressKind::ALL
        .into_iter()
        .filter_map(|kind| Some((kind.label().to_string(), entry_of(kind)?, WIRE)))
        .collect();
    let other = Lane::ConverseOther;
    lanes.push((
        "converse, not Claude".into(),
        other.entry().into(),
        other.upstream(),
    ));
    let (mut restricted, mut free) = (0, 0);

    for row in rows.iter().filter(|row| row.name != "beta flag") {
        for (kind, entry, upstream) in &lanes {
            let open = undialed(entry, upstream, Lane::Chat, None).await;
            let limited = undialed(entry, upstream, Lane::Chat, Some(&row.key)).await;

            // Act
            let is_told = is_told_restricted(&limited, upstream, &row.key);
            let acts = row.uses.iter().any(|req| acts_on_first(&limited, req));

            // Assert
            let at = format!("{} on {kind}", row.name);
            assert!(
                !row.uses.iter().any(|req| acts_on_first(&open, req)),
                "{at}: control"
            );
            assert_eq!(is_told, acts, "{at}");
            if acts {
                restricted += 1;
            } else {
                free += 1;
            }
        }
    }
    assert!(restricted > 0 && free > 0, "{restricted} and {free}");
}

/// A key no request carries to the filter restricts nothing, a request setting
/// the filter reads does, and one it does not read does not.
#[tokio::test]
async fn an_override_no_request_meets_restricts_nothing() {
    let thinking = ChatRequest {
        reasoning: Some(routectl_core::ReasoningConfig {
            enabled: Some(true),
            ..Default::default()
        }),
        ..plain(RequestProvenance::AnthropicIngress)
    };
    let one_call = ChatRequest {
        provider_extras: Some(json!({"parallel_tool_calls": false})),
        ..request(
            RequestProvenance::OpenaiIngress,
            vec![function_tool("shell")],
        )
    };
    assert!(
        routectl_providers::openai_compat::chat_states_one_call(&one_call),
        "premise: the request carries the setting"
    );
    let field = |path| crate::field_capability::field_capability_key(path).expect("a path");
    for (key, req, is_restricted) in [
        ("thinking".to_string(), thinking, false),
        (field("parallel_tool_calls"), one_call, false),
        (field("max_tokens"), codex(), true),
    ] {
        // Arrange
        let router = undialed(Lane::Chat.entry(), WIRE, Lane::Chat, Some(&key)).await;

        // Act
        let is_told = is_told_restricted(&router, WIRE, &key);

        // Assert
        assert_eq!(acts_on_first(&router, &req), is_restricted, "{key}");
        assert_eq!(is_told, is_restricted, "{key}");
    }
}

/// An override on model access acts on an entry with a stored Codex login only.
#[tokio::test]
async fn an_override_on_model_access_restricts_a_codex_login_only() {
    let login = "format = \"openai-responses\"\n\
                 base_url = \"https://chatgpt.com/backend-api/codex\"\n\
                 credential = \"oauth://codex#one\"\nauth = \"bearer\"\n";
    let key = routectl_core::capability::MODEL_ACCESS;
    for (entry, is_restricted) in [(login, true), (Lane::Responses.entry(), false)] {
        // Arrange
        let router = undialed(entry, WIRE, Lane::Chat, Some(key)).await;

        // Act
        let is_told = is_told_restricted(&router, WIRE, key);

        // Assert
        assert_eq!(acts_on_first(&router, &codex()), is_restricted, "{entry}");
        assert_eq!(is_told, is_restricted, "{entry}");
    }
}

/// The known limit: whether an entry that leaves a freeform tool out is dropped
/// depends on whether the next entry is sent the tool, which one lane does not
/// know, so it is told free either way.
#[tokio::test]
async fn a_freeform_override_on_a_lane_that_leaves_the_tool_out_is_told_free() {
    let req = request(
        RequestProvenance::ResponsesIngress,
        vec![function_tool("shell"), flat_freeform_alone()],
    );
    for (next, is_dropped) in [(Lane::Chat, false), (Lane::Responses, true)] {
        // Arrange
        let router = undialed(Lane::Chat.entry(), WIRE, next, Some("custom")).await;

        // Act
        let is_told = is_told_restricted(&router, WIRE, "custom");

        // Assert
        assert_eq!(acts_on_first(&router, &req), is_dropped, "{next:?}");
        assert!(!is_told, "{next:?}");
    }
}

/// A beta flag an override or the shipped seed withholds, against the bytes each
/// lane was sent: told restricted exactly where the flag goes out without the
/// policy and stays off with it. A model that takes no flags is restricted
/// whatever the policy, and a flag the egress adds back is not.
///
/// Mutation check: answer yes for every beta key in `dispatch_carries_out` -> red
/// on the chat lane and on the flag added back.
#[tokio::test]
async fn a_withheld_flag_is_told_restricted_exactly_where_it_stays_off_the_wire() {
    const FLAG: &str = "some-flag-2026-01-01";
    let structured = routectl_core::identity::anthropic::STRUCTURED_OUTPUTS_BETA;
    let formatted = ChatRequest {
        anthropic_beta: vec![structured.into()],
        ..with_format()
    };
    let mut rows: Vec<(Lane, &str, ChatRequest, bool)> = Vec::new();
    for lane in LANES {
        rows.push((lane, FLAG, with_flag(), false));
        rows.push((lane, FLAG, with_flag(), true));
    }
    rows.push((Lane::Anthropic, structured, formatted, false));
    let mut told = Vec::new();

    for (lane, flag, req, is_seeded) in rows {
        // Arrange
        let key = crate::beta_capability::beta_capability_key(flag).expect("a flag");
        let mut open = Chain::start(&[(lane, Restriction::None)]).await;
        open.router.set_beta_seed_for_tests(&[]);
        let policy = if is_seeded {
            Restriction::None
        } else {
            Restriction::Configured
        };
        let mut limited = Chain::restricting(&key, &[(lane, policy)], vec![lane.answer()]).await;
        limited
            .router
            .set_beta_seed_for_tests(if is_seeded { &[FLAG] } else { &[] });

        // Act
        let control = open.complete(req.clone()).await;
        let out = limited.complete(req).await;
        let is_told = is_told_restricted(&limited.router, lane.upstream(), &key);

        // Assert
        let at = format!("{flag} on {lane:?}, seeded {is_seeded}");
        assert!(control.result.is_ok(), "{at}: {:?}", control.result.err());
        assert!(out.result.is_ok(), "{at}: {:?}", out.result.err());
        let is_kept_off = carried(&open, 0, flag).await && !carried(&limited, 0, flag).await;
        assert_eq!(is_told, is_kept_off || lane == Lane::ConverseOther, "{at}");
        if is_told {
            told.push((lane, is_seeded));
        }
    }
    assert_eq!(
        told,
        [
            (Lane::Anthropic, false),
            (Lane::Invoke, false),
            (Lane::Invoke, true),
            (Lane::Converse, false),
            (Lane::Converse, true),
            (Lane::ConverseOther, false),
            (Lane::ConverseOther, true),
        ]
    );
}
