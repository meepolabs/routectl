//! A restriction on a freeform tool, or on a forced `tool_choice`, governs a
//! target only when that target's body carries the tool or the choice.

use super::*;

const CUSTOM: &str = "custom";
pub(super) const FORCED: &str = "forced_tool_choice";

pub(super) const EVERY_LANE: [Lane; 6] = [
    Lane::Anthropic,
    Lane::Invoke,
    Lane::Converse,
    Lane::Chat,
    Lane::Gemini,
    Lane::Responses,
];

/// A Codex turn: a function tool and its freeform one.
fn flat_freeform() -> ChatRequest {
    let free = json!({"type": "custom", "name": "free", "format": {"type": "text"}});
    request(
        RequestProvenance::ResponsesIngress,
        vec![function_tool("shell"), ToolDef::Other(free)],
    )
}

/// A Chat client forcing `name`, beside a function `shell` and a freeform
/// tool `free`.
fn forcing(name: &str) -> ChatRequest {
    let free = json!({"type": "custom", "custom": {"name": "free"}});
    let req = request(
        RequestProvenance::OpenaiIngress,
        vec![function_tool("shell"), ToolDef::Other(free)],
    );
    choosing(req, json!({"type": "function", "function": {"name": name}}))
}

/// Send `req` to one restricted target and return whether it was served.
async fn is_served(key: &str, lane: Lane, restriction: Restriction, req: ChatRequest) -> bool {
    let chain = Chain::restricting(key, &[(lane, restriction)], vec![lane.answer()]).await;
    let out = chain.complete(req).await;
    let hits = chain.hits().await;
    assert_eq!(hits, [usize::from(out.result.is_ok())], "{lane:?}");
    out.result.is_ok()
}

#[tokio::test]
async fn a_target_restricted_on_freeform_tools_serves_a_turn_it_is_not_sent_one_of() {
    for lane in EVERY_LANE {
        for restriction in RESTRICTIONS {
            let served = is_served(CUSTOM, lane, restriction, flat_freeform()).await;

            assert_eq!(served, lane != Lane::Responses, "{lane:?} {restriction:?}");
        }
    }
}

/// A Chat target is sent the nested form alone, which the key does not name.
#[tokio::test]
async fn a_freeform_tool_the_key_does_not_name_leaves_the_restriction_aside() {
    let mut req = flat_freeform();
    req.routectl_internal.provenance = RequestProvenance::Library;
    let nested = json!({"type": "custom", "custom": {"name": "nested"}});
    req.tools
        .as_mut()
        .expect("tools")
        .push(ToolDef::Other(nested));

    assert!(is_served(CUSTOM, Lane::Chat, Restriction::Learned, req).await);
}

#[tokio::test]
async fn a_target_restricted_on_forced_choices_serves_a_turn_whose_choice_it_withholds() {
    for lane in EVERY_LANE {
        for restriction in RESTRICTIONS {
            let withheld = is_served(FORCED, lane, restriction, forcing("free")).await;
            let sent = is_served(FORCED, lane, restriction, forcing("shell")).await;

            assert_eq!(withheld, lane != Lane::Chat, "{lane:?} {restriction:?}");
            assert!(!sent, "control, {lane:?} {restriction:?}");
        }
    }
}

#[tokio::test]
async fn a_success_clears_no_restriction_on_what_the_target_was_not_sent() {
    let lapsed = Restriction::Lapsed;
    for (key, lane, req, clears) in [
        (CUSTOM, Lane::Anthropic, flat_freeform(), false),
        (CUSTOM, Lane::Converse, flat_freeform(), false),
        (CUSTOM, Lane::Responses, flat_freeform(), true),
        (FORCED, Lane::Anthropic, forcing("free"), false),
        (FORCED, Lane::Converse, forcing("free"), false),
        (FORCED, Lane::Anthropic, forcing("shell"), true),
        (FORCED, Lane::Converse, forcing("shell"), true),
    ] {
        let chain = Chain::restricting(key, &[(lane, lapsed)], vec![lane.answer()]).await;

        let out = chain.complete(req).await;

        assert!(out.result.is_ok(), "{key} {lane:?}: {:?}", out.result.err());
        let entry = chain.entry(key);
        let resident = entry
            .as_ref()
            .is_some_and(|e| matches!(e.verdict, EntryVerdict::Negative));
        assert_eq!(resident, !clears, "{key} {lane:?}: {entry:?}");
        assert!(
            !resident || !entry.is_some_and(|e| e.in_flight),
            "{key} {lane:?}"
        );
    }
}

#[tokio::test]
async fn a_rejection_teaches_nothing_about_a_choice_the_target_was_not_sent() {
    for (name, teaches) in [("free", false), ("shell", true)] {
        let rejection = ResponseTemplate::new(400).set_body_json(json!({
            "type": "error",
            "error": {"type": "invalid_request_error",
                      "message": crate::capability_matcher::FORCED_TOOL_CHOICE_REJECTION}}));
        let open = [(Lane::Anthropic, Restriction::None)];
        let chain = Chain::restricting(FORCED, &open, vec![rejection]).await;

        let out = chain.complete(forcing(name)).await;

        assert!(out.result.is_err(), "{name}");
        assert_eq!(chain.hits().await, [1], "{name}");
        assert_eq!(chain.entry(FORCED).is_some(), teaches, "{name}");
    }
}

/// A `custom` tool with a schema mints the same key and is sent.
#[tokio::test]
async fn a_rejection_teaches_nothing_about_a_freeform_tool_the_target_was_not_sent() {
    let schema = ToolDef::Other(json!({
        "type": "custom", "name": "sc", "input_schema": {"type": "object"}}));
    for (tool, teaches) in [(flat_freeform_alone(), false), (schema, true)] {
        let rejection = ResponseTemplate::new(400)
            .insert_header("x-amzn-errortype", "ValidationException")
            .set_body_json(json!({
                "message": "tool type 'custom' is not supported for this model"}));
        let open = [(Lane::Invoke, Restriction::None)];
        let chain = Chain::restricting(CUSTOM, &open, vec![rejection]).await;
        let row = format!("{tool:?}");

        let out = chain
            .complete(request(RequestProvenance::AnthropicIngress, vec![tool]))
            .await;

        assert!(out.result.is_err(), "{row}");
        assert_eq!(chain.hits().await, [1], "{row}");
        assert_eq!(chain.entry(CUSTOM).is_some(), teaches, "{row}");
    }
}

/// A freeform tool that shares the name of a hosted one is the client's own.
#[tokio::test]
async fn a_choice_naming_a_flat_freeform_tool_called_web_search_requires_no_search() {
    let own = json!({"type": "custom", "name": "web_search", "format": {"type": "text"}});
    let req = || {
        choosing(
            request(
                RequestProvenance::ResponsesIngress,
                vec![
                    function_tool("shell"),
                    ToolDef::Other(own.clone()),
                    hosted(),
                ],
            ),
            json!({"type": "custom", "name": "web_search"}),
        )
    };
    for lane in [Lane::Anthropic, Lane::Chat, Lane::Gemini] {
        let served = is_served(WEB_SEARCH, lane, Restriction::Learned, req()).await;

        assert!(served, "{lane:?}");
    }
}

/// A Chat client demanding some tool call, with a freeform tool and maybe a
/// function to call.
fn demanding(tools: Vec<ToolDef>, choice: Value) -> ChatRequest {
    choosing(request(RequestProvenance::OpenaiIngress, tools), choice)
}

fn nested_freeform() -> ToolDef {
    ToolDef::Other(json!({"type": "custom", "custom": {"name": "free"}}))
}

#[tokio::test]
async fn a_demand_for_any_call_governs_only_a_target_left_with_a_tool() {
    for lane in EVERY_LANE {
        for choice in [
            json!("required"),
            json!({"type": "any"}),
            json!({"any": {}}),
        ] {
            for restriction in RESTRICTIONS {
                let alone = demanding(vec![nested_freeform()], choice.clone());
                let beside = demanding(
                    vec![nested_freeform(), function_tool("shell")],
                    choice.clone(),
                );

                let withheld = is_served(FORCED, lane, restriction, alone).await;
                let sent = is_served(FORCED, lane, restriction, beside).await;

                let row = format!("{lane:?} {choice} {restriction:?}");
                assert_eq!(withheld, lane != Lane::Chat, "{row}");
                assert!(!sent, "control, {row}");
            }
        }
    }
}

#[tokio::test]
async fn a_success_clears_a_forced_choice_only_where_the_demand_was_sent() {
    for lane in EVERY_LANE {
        for (choice, sent_beside, sent_alone) in [
            (json!("required"), true, lane == Lane::Chat),
            (json!({"any": {}}), lane == Lane::Converse, false),
        ] {
            let alone = vec![nested_freeform()];
            let beside = vec![nested_freeform(), function_tool("shell")];
            for (tools, clears) in [(alone, sent_alone), (beside, sent_beside)] {
                let lapsed = [(lane, Restriction::Lapsed)];
                let chain = Chain::restricting(FORCED, &lapsed, vec![lane.answer()]).await;

                let out = chain.complete(demanding(tools, choice.clone())).await;

                assert!(out.result.is_ok(), "{lane:?}: {:?}", out.result.err());
                let entry = chain.entry(FORCED);
                let resident = entry.is_some_and(|e| matches!(e.verdict, EntryVerdict::Negative));
                assert_eq!(resident, !clears, "{lane:?} {choice}");
            }
        }
    }
}

/// Two replies without a search are evidence only when the target was sent a
/// choice that forced one.
#[tokio::test]
async fn a_choice_left_out_with_its_freeform_tool_forces_no_search() {
    let freeform = |name: &str| ToolDef::Other(json!({"type": "custom", "custom": {"name": name}}));
    let unnamed = ToolDef::Other(json!({"type": "web_search_20250305"}));
    for (row, tools, teaches) in [
        (
            "names the freeform tool",
            vec![freeform("web_search"), unnamed],
            false,
        ),
        ("names search", vec![freeform("free"), dated()], true),
    ] {
        let open = [(Lane::Anthropic, Restriction::None)];
        let chain = Chain::start(&open).await;
        let req = || {
            choosing(
                request(RequestProvenance::AnthropicIngress, tools.clone()),
                json!({"type": "function", "function": {"name": "web_search"}}),
            )
        };

        let first = chain.complete(req()).await;
        let second = chain.complete(req()).await;

        assert!(first.result.is_ok() && second.result.is_ok(), "{row}");
        assert_eq!(chain.hits().await, [2], "{row}");
        assert!(
            chain
                .wire_tools(0)
                .await
                .contains(&"web_search_20250305".to_string()),
            "{row}: search was sent"
        );
        assert_eq!(chain.search_entry().is_some(), teaches, "{row}");
    }
}

/// A restricted first target that would drop a demand for some call passes the
/// turn to a second that honors it, and keeps one whose freeform tool the
/// second has no form for either.
#[tokio::test]
async fn a_restricted_target_yields_a_demand_it_drops_only_to_a_target_that_sends_it() {
    let bash = || ToolDef::Other(json!({"type": "bash_20250124", "name": "bash"}));
    for first in [Lane::Converse, Lane::Chat] {
        for restriction in RESTRICTIONS {
            for choice in [json!("required"), json!({"type": "any"})] {
                for (tools, serving, sent_tools) in [
                    (vec![bash()], 1, 1),
                    (vec![flat_freeform_alone()], 0, 0),
                    (vec![flat_freeform_alone(), bash()], 1, 1),
                    (vec![], 1, 0),
                ] {
                    let lanes = [(first, restriction), (Lane::Anthropic, Restriction::None)];
                    let answers = vec![first.answer(), Lane::Anthropic.answer()];
                    let chain = Chain::restricting(FORCED, &lanes, answers).await;

                    let row = format!("{first:?} {restriction:?} {choice} {tools:?}");
                    let req = request(RequestProvenance::AnthropicIngress, tools);

                    let out = chain.complete(choosing(req, choice.clone())).await;

                    assert!(out.result.is_ok(), "{row}: {:?}", out.result.err());
                    let mut hits = [0, 0];
                    hits[serving] = 1;
                    assert_eq!(chain.hits().await, hits, "{row}");
                    if serving == 1 {
                        let received = chain.servers[1].received_requests().await;
                        let received = received.expect("recording");
                        let body: Value =
                            serde_json::from_slice(&received[0].body).expect("a JSON body");
                        let sent = body["tools"].as_array().map_or(&[][..], Vec::as_slice);
                        assert_eq!(sent.len(), sent_tools, "{row}");
                        assert!(sent.iter().all(|tool| tool["name"] == "bash"), "{row}");
                        assert_eq!(body["tool_choice"], json!({"type": "any"}), "{row}");
                    }
                }
            }
        }
    }
}

pub(super) fn flat_freeform_alone() -> ToolDef {
    ToolDef::Other(json!({"type": "custom", "name": "free", "format": {"type": "text"}}))
}

/// The restriction governs a target that drops the demand with its builtins,
/// yet the reply still says nothing about a choice that was not sent.
#[tokio::test]
async fn a_success_without_the_demanded_choice_clears_nothing_when_only_builtins_are_lost() {
    let bash = ToolDef::Other(json!({"type": "bash_20250124", "name": "bash"}));
    for lane in [Lane::Anthropic, Lane::Invoke, Lane::Converse, Lane::Chat] {
        let lapsed = [(lane, Restriction::Lapsed)];
        let chain = Chain::restricting(FORCED, &lapsed, vec![lane.answer()]).await;
        let req = request(RequestProvenance::ResponsesIngress, vec![bash.clone()]);

        let out = chain.complete(choosing(req, json!("required"))).await;

        assert!(out.result.is_ok(), "{lane:?}: {:?}", out.result.err());
        let entry = chain.entry(FORCED).expect("the restriction stays");
        assert!(
            matches!(entry.verdict, EntryVerdict::Negative),
            "{lane:?}: {entry:?}"
        );
        assert!(
            !entry.in_flight,
            "{lane:?}: a later request can check again"
        );
    }
}

/// A turn with a freeform tool, the lane that speaks its client's format, and
/// the key a restriction on it or its choice is stored under.
struct FreeformTurn {
    name: &'static str,
    req: ChatRequest,
    native: Lane,
    key: &'static str,
}

fn inline_tools(tools: &[Value]) -> ChatRequest {
    let mut req = request(RequestProvenance::ResponsesIngress, vec![]);
    req.tools = None;
    req.routectl_internal.responses_input_passthrough =
        vec![routectl_core::schema::ResponsesPassthroughItem {
            modeled_prefix: 0,
            item: json!({"type": "additional_tools", "tools": tools}),
        }];
    req
}

/// A demanded call that hosted search answers where the freeform tool is unsent.
const SEARCH_DEMANDED: &str = "flat beside hosted search, demanded";

fn freeform_turns() -> Vec<FreeformTurn> {
    let responses = |tools| request(RequestProvenance::ResponsesIngress, tools);
    let naming = || json!({"type": "function", "function": {"name": "free"}});
    let free = json!({"type": "custom", "name": "free", "format": {"type": "text"}});
    let search = json!({"type": "web_search"});
    let turn = |name, req, native, key| FreeformTurn {
        name,
        req,
        native,
        key,
    };
    vec![
        turn(
            "flat, demanded",
            choosing(responses(vec![flat_freeform_alone()]), json!("required")),
            Lane::Responses,
            FORCED,
        ),
        turn(
            "flat, named",
            choosing(responses(vec![flat_freeform_alone()]), naming()),
            Lane::Responses,
            FORCED,
        ),
        turn(
            "flat, no choice",
            responses(vec![flat_freeform_alone()]),
            Lane::Responses,
            CUSTOM,
        ),
        turn(
            "flat beside a function, no choice",
            flat_freeform(),
            Lane::Responses,
            CUSTOM,
        ),
        turn(
            "nested, demanded",
            demanding(vec![nested_freeform()], json!("required")),
            Lane::Chat,
            FORCED,
        ),
        turn(
            "nested, named",
            demanding(vec![nested_freeform()], naming()),
            Lane::Chat,
            FORCED,
        ),
        turn(
            SEARCH_DEMANDED,
            choosing(
                responses(vec![flat_freeform_alone(), hosted()]),
                json!("required"),
            ),
            Lane::Responses,
            FORCED,
        ),
        turn(
            "both declared inside the input, demanded",
            choosing(inline_tools(&[free, search]), json!("required")),
            Lane::Responses,
            FORCED,
        ),
    ]
}

/// The body the last request to `target` carried.
async fn sent_body(chain: &Chain, target: usize) -> Value {
    let received = chain.servers[target].received_requests().await;
    let received = received.expect("recording");
    serde_json::from_slice(&received.last().expect("one request").body).expect("a JSON body")
}

const fn chosen(turn: &FreeformTurn) -> bool {
    turn.req.tool_choice.is_some()
}

#[tokio::test]
async fn a_restricted_target_yields_a_freeform_turn_to_a_target_that_sends_it() {
    for restriction in RESTRICTIONS {
        for turn in freeform_turns() {
            let row = format!("{} {restriction:?}", turn.name);
            let lanes = [
                (Lane::Anthropic, restriction),
                (turn.native, Restriction::None),
            ];
            let answers = vec![Lane::Anthropic.answer(), turn.native.answer()];
            let chain = Chain::restricting(turn.key, &lanes, answers).await;

            let out = chain.complete(turn.req.clone()).await;

            assert!(out.result.is_ok(), "{row}: {:?}", out.result.err());
            assert_eq!(chain.hits().await, [0, 1], "{row}");
            let body = sent_body(&chain, 1).await;
            assert!(
                body.to_string().contains(r#""name":"free""#),
                "{row}: {body}"
            );
            assert_eq!(
                body.get("tool_choice").is_some(),
                chosen(&turn),
                "{row}: {body}"
            );
        }
    }
}

/// With no target to send it to, the turn runs without the freeform tool. One
/// whose demanded call only a hosted search could answer is refused instead.
#[tokio::test]
async fn a_restricted_target_serves_a_freeform_turn_no_other_target_can_take() {
    for restriction in RESTRICTIONS {
        for turn in freeform_turns() {
            if turn.name == SEARCH_DEMANDED {
                continue;
            }
            let first = (Lane::Anthropic, restriction);
            let mut chains = vec![vec![first], vec![first, (Lane::Gemini, Restriction::None)]];
            for other in RESTRICTIONS {
                chains.push(vec![first, (turn.native, other)]);
            }
            for lanes in chains {
                let row = format!("{} {lanes:?}", turn.name);
                let answers = lanes.iter().map(|(lane, _)| lane.answer()).collect();
                let chain = Chain::restricting(turn.key, &lanes, answers).await;

                let out = chain.complete(turn.req.clone()).await;

                assert!(out.result.is_ok(), "{row}: {:?}", out.result.err());
                let mut hits = vec![0; lanes.len()];
                hits[0] = 1;
                assert_eq!(chain.hits().await, hits, "{row}");
                let body = sent_body(&chain, 0).await;
                assert!(!body.to_string().contains(r#""free""#), "{row}: {body}");
                assert_eq!(body.get("tool_choice"), None, "{row}: {body}");
            }
        }
    }
}

/// A restricted target passes the turn to the next target in the chain, even
/// when only a later one would send the tool: the target in between serves the
/// turn without it, and its success clears no refusal, its own included.
#[tokio::test]
async fn a_restricted_target_moves_a_freeform_turn_on_to_the_next_target_in_the_chain() {
    let turn = || {
        request(
            RequestProvenance::ResponsesIngress,
            vec![flat_freeform_alone()],
        )
    };
    for restriction in RESTRICTIONS {
        for between in [Restriction::None, Restriction::Lapsed] {
            for (key, req) in [
                (CUSTOM, turn()),
                (FORCED, choosing(turn(), json!("required"))),
                (FORCED, choosing(turn(), json!("any"))),
            ] {
                let row = format!("{key} {:?} {restriction:?} {between:?}", req.tool_choice);
                let lanes = [
                    (Lane::Anthropic, restriction),
                    (Lane::Gemini, between),
                    (Lane::Responses, Restriction::None),
                ];
                let answers = lanes.iter().map(|(lane, _)| lane.answer()).collect();
                let chain = Chain::restricting(key, &lanes, answers).await;
                let refusals = chain.router.learned_capabilities.export_entries().len();

                let out = chain.complete(req).await;

                assert!(out.result.is_ok(), "{row}: {:?}", out.result.err());
                assert_eq!(chain.hits().await, [0, 1, 0], "{row}");
                let body = sent_body(&chain, 1).await;
                assert!(!body.to_string().contains(r#""free""#), "{row}: {body}");
                assert_eq!(body.get("toolConfig"), None, "{row}: {body}");
                assert!(out.meta.cleared_capabilities.is_empty(), "{row}");
                let entries = chain.router.learned_capabilities.export_entries();
                assert_eq!(entries.len(), refusals, "{row}: {entries:?}");
            }
        }
    }
}

/// The builtin travels in the body's extra fields while the demand is dropped.
#[tokio::test]
async fn a_restricted_target_yields_a_demand_it_drops_beside_a_builtin_it_carries() {
    let bash = ToolDef::Other(json!({"type": "bash_20250124", "name": "bash"}));
    let req = choosing(
        request(RequestProvenance::AnthropicIngress, vec![bash]),
        json!({"type": "any"}),
    );
    for restriction in RESTRICTIONS {
        let lanes = [
            (Lane::Converse, restriction),
            (Lane::Anthropic, Restriction::None),
        ];
        let answers = vec![Lane::Converse.answer(), Lane::Anthropic.answer()];
        let chain = Chain::restricting(FORCED, &lanes, answers).await;

        let out = chain.complete(req.clone()).await;

        assert!(
            out.result.is_ok(),
            "{restriction:?}: {:?}",
            out.result.err()
        );
        assert_eq!(chain.hits().await, [0, 1], "{restriction:?}");
        let body = sent_body(&chain, 1).await;
        assert_eq!(body["tools"][0]["name"], "bash", "{restriction:?}");
        assert_eq!(
            body["tool_choice"],
            json!({"type": "any"}),
            "{restriction:?}"
        );

        let alone = is_served(FORCED, Lane::Converse, restriction, req.clone()).await;
        assert!(!alone, "{restriction:?}");
    }
}

/// A `custom` tool with a schema is a function, not a freeform tool, so a
/// restriction governs a target that leaves it out as it always did.
#[tokio::test]
async fn a_restriction_governs_a_left_out_custom_tool_that_is_not_freeform() {
    let schema = ToolDef::Other(json!({
        "type": "custom", "name": "sc", "input_schema": {"type": "object"}}));
    for restriction in RESTRICTIONS {
        let req = request(RequestProvenance::ResponsesIngress, vec![schema.clone()]);

        assert!(
            !is_served(CUSTOM, Lane::Chat, restriction, req).await,
            "{restriction:?}"
        );
    }
}

/// A target that is not sent the tool or the choice cannot settle a re-check,
/// so it leaves the slot to a turn that can.
#[tokio::test]
async fn a_turn_that_leaves_out_what_a_lapsed_restriction_names_claims_no_recheck() {
    let bash = ToolDef::Other(json!({"type": "bash_20250124", "name": "bash"}));
    let builtin = choosing(
        request(RequestProvenance::ResponsesIngress, vec![bash]),
        json!("required"),
    );
    let sends = choosing(
        request(
            RequestProvenance::ResponsesIngress,
            vec![function_tool("shell")],
        ),
        json!("required"),
    );
    for lane in [Lane::Anthropic, Lane::Invoke, Lane::Converse, Lane::Chat] {
        let lapsed = [(lane, Restriction::Lapsed)];
        let chain = Chain::restricting(FORCED, &lapsed, vec![lane.answer()]).await;
        let resolve = |req| {
            let surface = crate::router::class_observe::DispatchSurface::Complete;
            chain.router.dispatch_chain_for_request(req, surface)
        };

        let (_, first) = resolve(&builtin).expect("served");
        let (_, second) = resolve(&builtin).expect("served beside the first");
        let (_, control) = resolve(&sends).expect("the slot is free");

        assert!(first.is_empty() && second.is_empty(), "{lane:?}");
        assert_eq!(control.len(), 1, "{lane:?}");
    }
}
