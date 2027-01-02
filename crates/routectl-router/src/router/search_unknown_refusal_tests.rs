//! A turn that offers a web search beside other tools, refused in words
//! nothing recognizes: the same target is asked once more without the search,
//! and neither answer teaches anything about it.

use routectl_core::tool_def::RESPONSES_HOSTED_WEB_SEARCH_TYPES;

use super::*;

const UNKNOWN: &str = "Web search is not enabled for this organization.";

/// A refusal saying `message`, in the envelope of the lane.
fn refused_with(lane: Lane, status: u16, message: &str) -> ResponseTemplate {
    let refused = ResponseTemplate::new(status);
    match lane {
        Lane::Responses => refused.set_body_json(json!({"error": {
            "message": message, "param": "tools",
            "type": "invalid_request_error", "code": null}})),
        Lane::Anthropic => refused.set_body_json(json!({"type": "error", "error": {
            "type": "invalid_request_error", "message": message}})),
        _ => refused
            .insert_header("x-amzn-ErrorType", "ValidationException")
            .set_body_json(json!({ "message": message })),
    }
}

/// A Chat turn that asks for a search by its option and has no tools.
fn chat_option() -> ChatRequest {
    let mut req = request(RequestProvenance::OpenaiIngress, Vec::new());
    routectl_core::tool_def::offer_chat_search(&mut req, &serde_json::Map::new());
    req
}

/// A Codex turn that demands the tool `name` of a remote server.
fn remote_tool_turn(name: &str) -> ChatRequest {
    let choice = json!({"type": "mcp", "server_label": "s", "name": name});
    let mut req = choosing(codex(), choice);
    req.tools.as_mut().expect("tools").push(ToolDef::Other(
        json!({"type": "mcp", "server_label": "s", "server_url": "https://example.com"}),
    ));
    req
}

fn plain_turn() -> ChatRequest {
    request(
        RequestProvenance::AnthropicIngress,
        vec![function_tool("shell")],
    )
}

/// A turn whose transcript answers a call nobody made.
fn defective_turn() -> ChatRequest {
    let mut req = claude_code();
    let mut messages = req.messages.to_vec();
    let mut answer = messages[0].clone();
    answer.role = Role::Tool;
    answer.tool_call_id = Some("call_nobody_made".into());
    messages.push(answer);
    req.messages = messages.into();
    req
}

/// A Responses client's turn with one search tool of each type in `kinds`.
fn codex_searching_as(kinds: &[&str]) -> ChatRequest {
    let mut tools = vec![function_tool("shell")];
    tools.extend(
        kinds
            .iter()
            .map(|kind| ToolDef::Other(json!({ "type": kind }))),
    );
    request(RequestProvenance::ResponsesIngress, tools)
}

/// A turn small enough to count as an availability probe.
fn probe() -> ChatRequest {
    let mut req = claude_code();
    req.max_tokens = Some(1);
    req
}

fn repairs_of(chain: &Chain) -> Vec<u64> {
    chain.router.repairs_per_request()
}

#[tokio::test]
async fn an_unknown_refusal_is_asked_again_without_the_search_on_every_turn() {
    let remote_find: RequestFn = || remote_tool_turn("find");
    let remote_search: RequestFn = || remote_tool_turn("web_search");
    let clients: [(Lane, &str, RequestFn); 13] = [
        (Lane::Anthropic, "codex", codex),
        (Lane::Anthropic, "claude code", claude_code),
        (Lane::Anthropic, "chat option", chat_option),
        (Lane::Anthropic, "availability probe", probe),
        (Lane::Responses, "codex", codex),
        (Lane::Responses, "claude code", claude_code),
        (Lane::Responses, "chat option", chat_option),
        (Lane::Invoke, "claude code", claude_code),
        (Lane::Converse, "claude code", claude_code),
        (Lane::Anthropic, "remote tool find", remote_find),
        (Lane::Anthropic, "remote tool web_search", remote_search),
        (Lane::Responses, "remote tool find", remote_find),
        (Lane::Responses, "remote tool web_search", remote_search),
    ];
    for (lane, client, turn) in clients {
        for (status, stream, is_alone) in [
            (400, false, true),
            (400, true, false),
            (422, false, false),
            (422, true, true),
        ] {
            // Arrange
            let row = format!("{client} on {lane:?}, {status}, stream={stream}, alone={is_alone}");
            let mut lanes = vec![(lane, OPEN)];
            if !is_alone {
                lanes.push((Lane::Invoke, OPEN));
            }
            let chain = start(&lanes, stream).await;
            let refused = refused_with(lane, status, UNKNOWN);
            answer_by_search(&chain, 0, refused, success(lane, stream)).await;

            // Act
            let (first, meta) = send(&chain, turn(), stream).await;
            let (second, _) = send(&chain, turn(), stream).await;

            // Assert
            assert!(
                first.is_ok() && second.is_ok(),
                "{row}: {first:?} {second:?}"
            );
            assert_eq!(
                searches_sent(&chain, 0).await,
                [true, false, true, false],
                "{row}"
            );
            assert!(
                chain.hits().await[1..].iter().all(|hits| *hits == 0),
                "{row}"
            );
            assert_eq!(repairs_of(&chain)[1], 2, "{row}: one repair a turn");
            assert!(meta.learned_capabilities.is_empty(), "{row}");
            assert!(meta.cleared_capabilities.is_empty(), "{row}");
            assert!(persisted_rows(&meta).is_empty(), "{row}: a restart");
            assert!(chain.search_entry().is_none(), "{row}");
        }
    }
}

/// A refusal of the search in the words Claude uses, which routectl knows from
/// a Claude target and from no OpenAI one.
fn named_refusal(lane: Lane) -> ResponseTemplate {
    match lane {
        Lane::Responses => refused_with(
            lane,
            400,
            &format!("'{WIRE}' does not support tool types: web_search_20250305."),
        ),
        _ => search_refusal(lane),
    }
}

/// A Claude target is sent every one of these types as its own search tool, so
/// its refusal names that tool and never the client's.
#[tokio::test]
async fn a_search_is_left_out_whichever_type_the_client_gave_it() {
    let every_turn = &[true, false, true, false][..];
    let rows = [
        (Lane::Anthropic, "unknown words", OPEN, every_turn),
        (Lane::Anthropic, "known words", OPEN, &[true, false, false]),
        (
            Lane::Anthropic,
            "unsupported",
            Restriction::Configured,
            &[false, false],
        ),
        (Lane::Responses, "unknown words", OPEN, every_turn),
        (Lane::Responses, "Claude's words", OPEN, every_turn),
        (
            Lane::Responses,
            "unsupported",
            Restriction::Configured,
            &[false, false],
        ),
    ];
    let mut wrong = Vec::new();
    for kind in RESPONSES_HOSTED_WEB_SEARCH_TYPES {
        for (lane, said, restriction, want) in rows {
            for (stream, is_alone) in [(false, true), (true, true), (false, false), (true, false)] {
                // Arrange
                let mut lanes = vec![(lane, restriction)];
                if !is_alone {
                    lanes.push((Lane::Invoke, OPEN));
                }
                let answers = lanes.iter().map(|(lane, _)| success(*lane, stream));
                let chain = Chain::restricting(kind, &lanes, answers.collect()).await;
                let refused = if said == "unknown words" {
                    refused_with(lane, 400, UNKNOWN)
                } else {
                    named_refusal(lane)
                };
                answer_by_search(&chain, 0, refused, success(lane, stream)).await;

                // Act
                let (first, _) = send(&chain, codex_searching_as(&[kind]), stream).await;
                let (second, _) = send(&chain, codex_searching_as(&[kind]), stream).await;

                // Assert
                let sent = searches_sent(&chain, 0).await;
                let moved: usize = chain.hits().await[1..].iter().sum();
                if first.is_err() || second.is_err() || sent != want || moved != 0 {
                    wrong.push(format!(
                        "{lane:?}, {kind}, {said}, stream={stream}, alone={is_alone}: \
                         sent {sent:?}, moved {moved}"
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The refusal is kept under a key the client's own request looks up: the one
/// it names, else that of the first search tool.
#[tokio::test]
async fn a_refused_search_is_remembered_under_a_type_the_client_sent() {
    let rows: [(&[&str], &str); 3] = [
        (&["web_search_preview"], "web_search_preview"),
        (
            &["web_search_preview", "web_search_2025_08_26"],
            "web_search_preview",
        ),
        (&["web_search_preview", "web_search"], "web_search"),
    ];
    for (kinds, kept) in rows {
        // Arrange
        let lanes = [(Lane::Anthropic, OPEN)];
        let chain = start(&lanes, false).await;
        refuse_search(&chain, 0, Lane::Anthropic, false).await;

        // Act
        let (first, meta) = send(&chain, codex_searching_as(kinds), false).await;
        let (second, _) = send(&chain, codex_searching_as(kinds), false).await;
        let sent = searches_sent(&chain, 0).await;
        let chain = restarted(&lanes, false, &meta).await;
        let (third, _) = send(&chain, codex_searching_as(kinds), false).await;

        // Assert
        assert!(
            first.is_ok() && second.is_ok() && third.is_ok(),
            "{kinds:?}"
        );
        assert_eq!(learned_keys(&meta), [kept], "{kinds:?}");
        assert_eq!(sent, [true, false, false], "{kinds:?}");
        assert_eq!(
            searches_sent(&chain, 0).await,
            [false],
            "{kinds:?}: restarted"
        );
    }
}

#[tokio::test]
async fn a_recheck_settles_whichever_type_the_client_gave_the_search() {
    for kind in RESPONSES_HOSTED_WEB_SEARCH_TYPES {
        // Arrange
        let lanes = [(Lane::Anthropic, Restriction::Lapsed)];
        let chain = Chain::restricting(kind, &lanes, vec![Lane::Anthropic.answer()]).await;
        refuse_search(&chain, 0, Lane::Anthropic, false).await;

        // Act
        let (served, meta) = send(&chain, codex_searching_as(&[kind]), false).await;

        // Assert
        assert!(served.is_ok(), "{kind}: {served:?}");
        assert_eq!(searches_sent(&chain, 0).await, [true, false], "{kind}");
        assert_eq!(meta.learned_capabilities.len(), 1, "{kind}");
        assert_eq!(
            meta.learned_capabilities[0].evidence_class,
            Some(RECHECK_REFUSED),
            "{kind}"
        );
        let entry = chain.entry(kind).expect("the refusal stays");
        assert_eq!(
            (entry.in_flight, entry.consecutive_failed_probes),
            (false, 1),
            "{kind}"
        );
    }
}

/// The refusal is remembered, so the next such turn starts at the next target.
#[tokio::test]
async fn a_turn_that_needs_its_search_moves_whichever_type_the_client_gave_it() {
    for kind in RESPONSES_HOSTED_WEB_SEARCH_TYPES {
        let required = choosing(codex_searching_as(&[kind]), json!({ "type": kind }));
        let mut only = codex_searching_as(&[kind]);
        only.tools.as_mut().expect("tools").remove(0);
        for (name, turn) in [("required", required), ("search alone", only)] {
            // Arrange
            let chain = start(&[(Lane::Anthropic, OPEN), (Lane::Anthropic, OPEN)], false).await;
            refuse_search(&chain, 0, Lane::Anthropic, false).await;

            // Act
            let (first, meta) = send(&chain, turn.clone(), false).await;
            let (second, _) = send(&chain, turn, false).await;

            // Assert
            assert!(first.is_ok() && second.is_ok(), "{name}, {kind}");
            assert_eq!(learned_keys(&meta), [*kind], "{name}, {kind}");
            assert_eq!(searches_sent(&chain, 0).await, [true], "{name}, {kind}");
            assert_eq!(
                searches_sent(&chain, 1).await,
                [true, true],
                "{name}, {kind}"
            );
        }
    }
}

/// Only a refusal of the search is the search's, whatever else the turn has.
#[tokio::test]
async fn a_refusal_of_another_capability_stays_that_capabilitys() {
    for kind in RESPONSES_HOSTED_WEB_SEARCH_TYPES {
        // Arrange
        let chain = start(&[(Lane::Anthropic, OPEN)], false).await;
        let refused = refused_with(
            Lane::Anthropic,
            400,
            crate::capability_matcher::FORCED_TOOL_CHOICE_REJECTION,
        );
        answer_by_search(&chain, 0, refused.clone(), refused).await;
        let choice = json!({"type": "function", "function": {"name": "shell"}});
        let turn = choosing(codex_searching_as(&[kind]), choice);

        // Act
        let (served, _) = send(&chain, turn, false).await;

        // Assert
        assert!(served.is_err(), "{kind}");
        assert_eq!(searches_sent(&chain, 0).await, [true], "{kind}");
        let forced = routectl_core::capability::FORCED_TOOL_CHOICE;
        assert!(chain.entry(forced).is_some(), "{kind}");
        assert!(chain.entry(kind).is_none(), "{kind}");
    }
}

/// Each is asked once and then left to the next target, or fails when there is
/// none, as any refused turn.
#[tokio::test]
async fn a_turn_that_may_not_lose_its_search_gets_no_second_request() {
    const INSISTS: &str = "[capability.overrides.p0]\nforce_supported = [\"web_search\"]\n";
    let rows: [(&str, RequestFn, &str, usize); 7] = [
        ("control: optional", claude_code, "", 2),
        ("no search", plain_turn, "", 1),
        ("required", forced_claude_code, "", 1),
        ("search alone", claude_search, "", 1),
        (
            "essential",
            claude_code,
            "essential = [\"web_search\"]\n",
            1,
        ),
        ("force_supported", claude_code, INSISTS, 1),
        ("defective transcript", defective_turn, "", 1),
    ];
    for (name, turn, settings, asked) in rows {
        for (lane, stream, is_alone) in [
            (Lane::Anthropic, false, false),
            (Lane::Anthropic, true, true),
            (Lane::Responses, true, false),
            (Lane::Responses, false, true),
        ] {
            // Arrange
            let row = format!("{name} on {lane:?}, stream={stream}, alone={is_alone}");
            let mut lanes = vec![(lane, OPEN)];
            let mut answers = vec![refused_with(lane, 400, UNKNOWN)];
            let mut hits = vec![asked];
            if !is_alone {
                lanes.push((Lane::Invoke, OPEN));
                answers.push(success(Lane::Invoke, stream));
                hits.push(1);
            }
            let chain = Chain::configured(WEB_SEARCH, &lanes, answers, settings).await;

            // Act
            let (served, meta) = send(&chain, turn(), stream).await;

            // Assert
            assert_eq!(served.is_err(), is_alone, "{row}: {served:?}");
            assert_eq!(chain.hits().await, hits, "{row}");
            assert!(meta.learned_capabilities.is_empty(), "{row}");
        }
    }
}

/// Refuses each output limit above the next of `limits`, then the search.
async fn refuse_limits_then_search(chain: &Chain, limits: &'static [u64]) {
    let server = &chain.servers[0];
    server.reset().await;
    Mock::given(method("POST"))
        .respond_with(move |sent: &wiremock::Request| {
            let body: Value = serde_json::from_slice(&sent.body).expect("JSON body");
            let asked = body["max_tokens"].as_u64().expect("a limit");
            if let Some(limit) = limits.iter().find(|limit| **limit < asked) {
                let message = format!(
                    "max_tokens: {asked} > {limit}, which is the maximum allowed number of \
                     output tokens for {WIRE}"
                );
                return refused_with(Lane::Anthropic, 400, &message);
            }
            if body["tools"].to_string().contains("web_search") {
                return refused_with(Lane::Anthropic, 400, UNKNOWN);
            }
            Lane::Anthropic.answer()
        })
        .mount(server)
        .await;
}

#[tokio::test]
async fn the_second_request_is_one_of_the_five_repairs() {
    let rows: [(&str, &'static [u64], &[bool], bool); 2] = [
        (
            "one repair left",
            &[90_000, 80_000, 70_000, 60_000],
            &[true, true, true, true, true, false],
            true,
        ),
        (
            "none left",
            &[90_000, 80_000, 70_000, 60_000, 50_000],
            &[true, true, true, true, true, true],
            false,
        ),
    ];
    for (name, limits, sent, is_served) in rows {
        // Arrange
        let chain = start(&[(Lane::Anthropic, OPEN)], false).await;
        refuse_limits_then_search(&chain, limits).await;
        let turn = ChatRequest {
            max_tokens: Some(100_000),
            ..claude_code()
        };

        // Act
        let (served, _) = send(&chain, turn, false).await;

        // Assert
        assert_eq!(served.is_ok(), is_served, "{name}: {served:?}");
        assert_eq!(searches_sent(&chain, 0).await, sent, "{name}");
        assert_eq!(repairs_of(&chain)[5], 1, "{name}");
        let exhausted = chain.router.budget_exhaustions_by_lane().len();
        assert_eq!(exhausted, usize::from(!is_served), "{name}");
    }
}

/// The served answer came without the search, so it says nothing about it.
#[tokio::test]
async fn a_refusal_due_for_a_recheck_is_neither_cleared_nor_confirmed() {
    for stream in [false, true] {
        // Arrange
        let lanes = [(Lane::Invoke, Restriction::Lapsed)];
        let chain = start(&lanes, stream).await;
        let refused = refused_with(Lane::Invoke, 400, UNKNOWN);
        answer_by_search(&chain, 0, refused, success(Lane::Invoke, stream)).await;

        // Act
        let (served, meta) = send(&chain, claude_code(), stream).await;

        // Assert
        assert!(served.is_ok(), "stream={stream}: {served:?}");
        assert_eq!(searches_sent(&chain, 0).await, [true, false]);
        let entry = chain.search_entry().expect("the refusal stays");
        assert_eq!(
            (entry.in_flight, entry.consecutive_failed_probes),
            (false, 0),
            "stream={stream}"
        );
        assert!(meta.learned_capabilities.is_empty(), "stream={stream}");
        assert!(meta.cleared_capabilities.is_empty(), "stream={stream}");

        // Act: the next turn, when the target takes the search.
        let served = success(Lane::Invoke, stream);
        answer_by_search(&chain, 0, served.clone(), served).await;
        let (retested, meta) = send(&chain, claude_code(), stream).await;

        // Assert
        assert!(retested.is_ok(), "stream={stream}: {retested:?}");
        assert_eq!(searches_sent(&chain, 0).await, [true], "stream={stream}");
        assert_eq!(chain.router.metrics.probe_attempts_total(), 2);
        assert_eq!(meta.cleared_capabilities.len(), 1, "stream={stream}");
        assert!(chain.search_entry().is_none(), "stream={stream}");
    }
}

#[tokio::test]
async fn a_token_count_is_asked_again_without_the_search_too() {
    // Arrange
    let lanes = [(Lane::Anthropic, OPEN), (Lane::Invoke, OPEN)];
    let chain = start(&lanes, false).await;
    let refused = refused_with(Lane::Anthropic, 400, UNKNOWN);
    answer_by_search(&chain, 0, refused, Lane::Anthropic.answer()).await;

    // Act
    let counted = chain.router.count_tokens_with_meta(claude_code()).await;

    // Assert
    assert!(counted.result.is_ok(), "{:?}", counted.result.err());
    assert_eq!(searches_sent(&chain, 0).await, [true, false]);
    assert_eq!(chain.hits().await[1], 0);
    assert_eq!(repairs_of(&chain)[1], 1);
    assert!(counted.meta.learned_capabilities.is_empty());
    assert!(chain.search_entry().is_none());
}

/// `turn` with the client body it was parsed from, so the attempt's wire is on
/// record.
fn recorded(mut turn: ChatRequest) -> ChatRequest {
    use routectl_core::RequestProvenance::ResponsesIngress;
    use routectl_core::wire_check::{IngressDialect, IngressWire};
    let is_responses = turn.routectl_internal.provenance == ResponsesIngress;
    let mut client = json!({"model": ALIAS, "max_tokens": 64, "tools": turn.tools,
        "messages": [{"role": "user", "content": "hello"}]});
    if let Some(extras) = turn.provider_extras.as_ref().and_then(Value::as_object) {
        for (key, value) in extras {
            client[key] = value.clone();
        }
    }
    turn.routectl_internal.ingress_wire = Some(IngressWire {
        dialect: if is_responses {
            IngressDialect::Responses
        } else {
            IngressDialect::Anthropic
        },
        client_version: None,
        bytes: serde_json::to_vec(&client).expect("serialize").into(),
    });
    turn
}

/// What a refusal names decides whether routectl knows it: a field named with
/// certainty is known, a place among the tools is where the search sits, and
/// any other wording is unknown.
#[tokio::test]
async fn only_a_refusal_nothing_recognizes_is_asked_again() {
    let messages = |message: &str| refused_with(Lane::Anthropic, 400, message);
    let rows: [(&str, Lane, ResponseTemplate, usize); 10] = [
        (
            "a tool lacks a member",
            Lane::Anthropic,
            messages("tools.1.input_schema: Field required"),
            2,
        ),
        (
            "a tool's member is refused",
            Lane::Anthropic,
            messages("tools.1.name: Extra inputs are not permitted"),
            2,
        ),
        (
            "the tool choice is refused",
            Lane::Anthropic,
            messages("tool_choice.name: Extra inputs are not permitted"),
            2,
        ),
        (
            "an unknown variant",
            Lane::Anthropic,
            messages("unknown variant `web_search_20250305`, expected `custom`"),
            2,
        ),
        (
            "a body that is not JSON",
            Lane::Anthropic,
            ResponseTemplate::new(400).set_body_string("caf\u{e9}: no"),
            2,
        ),
        ("no body", Lane::Anthropic, ResponseTemplate::new(422), 2),
        (
            "a field without a repair",
            Lane::Anthropic,
            messages("metadata.zz_note: Extra inputs are not permitted"),
            1,
        ),
        (
            "beta flags the client did not send",
            Lane::Anthropic,
            messages(
                "Unexpected value(s) `zz-flag` for the `anthropic-beta` header. Please consult \
                 our documentation at platform.claude.com/docs or try again without the header.",
            ),
            1,
        ),
        (
            "tool changes nobody sent",
            Lane::Invoke,
            refused_with(
                Lane::Invoke,
                400,
                crate::router::tool_change_repair::TOOL_CHANGES_REJECTION,
            ),
            1,
        ),
        (
            "another status",
            Lane::Anthropic,
            refused_with(Lane::Anthropic, 413, UNKNOWN),
            1,
        ),
    ];
    for (name, lane, refused, asked) in rows {
        // Arrange
        let chain = Chain::answering(&[(lane, OPEN)], vec![refused]).await;

        // Act
        let (served, meta) = send(&chain, claude_code(), false).await;

        // Assert
        assert!(served.is_err(), "{name}");
        assert_eq!(chain.hits().await, [asked], "{name}");
        assert!(meta.learned_capabilities.is_empty(), "{name}");
    }
}

/// A code that says what went wrong decides, unless the place it names is one
/// the search may have filled; an overlong prompt or refused content never is.
#[tokio::test]
async fn a_refusal_typed_by_its_code_is_not_asked_again() {
    let null = || Some(Value::Null);
    let named = |param: &str| Some(json!(param));
    for (code, param, asked) in [
        ("zz_other", named("zz"), 2),
        ("context_length_exceeded", named("tools"), 1),
        ("content_policy_violation", named("zz"), 1),
        ("unsupported_value", named("zz"), 1),
        ("unsupported_value", named("tools[1].type"), 2),
        ("unsupported_value", null(), 2),
        ("unsupported_value", None, 2),
        ("unsupported_parameter", named("tool_choice"), 2),
        ("unsupported_parameter", named("tools_of_another_kind"), 1),
        ("unsupported_parameter", null(), 2),
        ("unsupported_parameter", None, 2),
        ("unsupported_country_region_territory", null(), 1),
    ] {
        // Arrange
        let mut error = json!({"message": UNKNOWN, "type": "invalid_request_error", "code": code});
        if let Some(param) = &param {
            error["param"] = param.clone();
        }
        let refused = ResponseTemplate::new(400).set_body_json(json!({"error": error}));
        let chain = Chain::answering(&[(Lane::Responses, OPEN)], vec![refused]).await;

        // Act
        let (served, _) = send(&chain, codex(), false).await;

        // Assert
        assert!(served.is_err(), "{code} {param:?}");
        assert_eq!(chain.hits().await, [asked], "{code} {param:?}");
    }
}

/// The search of a converted request brings an `include` entry of routectl's
/// along, so a refusal of that member may be about the search. One the client
/// or the operator wrote is its own.
#[tokio::test]
async fn a_refused_include_is_the_searchs_only_where_routectl_added_its_entry() {
    const SOURCES: &str = "web_search_call.action.sources";
    let template = "Unsupported parameter: 'include' is not supported with this model.";
    let refusal = |message: &str, code: Value| {
        ResponseTemplate::new(400).set_body_json(json!({"error": {
            "message": message, "param": "include",
            "type": "invalid_request_error", "code": code}}))
    };
    let with_own = |mut turn: ChatRequest| {
        turn.provider_extras = Some(json!({"include": [SOURCES]}));
        turn
    };
    let invalid = format!("Invalid value: '{SOURCES}'.");
    let typed = json!("unsupported_parameter");
    let rows = [
        ("value", claude_code(), refusal(&invalid, Value::Null), true),
        (
            "outright",
            claude_code(),
            refusal(template, Value::Null),
            true,
        ),
        (
            "outright, typed",
            claude_code(),
            refusal(template, typed.clone()),
            true,
        ),
        (
            "own, value",
            with_own(claude_code()),
            refusal(&invalid, Value::Null),
            false,
        ),
        (
            "own",
            with_own(claude_code()),
            refusal(template, Value::Null),
            false,
        ),
        (
            "own, typed",
            with_own(claude_code()),
            refusal(template, typed.clone()),
            false,
        ),
        ("codex", with_own(codex()), refusal(template, typed), false),
    ];
    for (name, turn, refused, is_searchs) in rows {
        // Arrange
        let chain = start(&[(Lane::Responses, OPEN)], false).await;
        answer_by_search(&chain, 0, refused, Lane::Responses.answer()).await;

        // Act
        let (served, meta) = send(&chain, recorded(turn), false).await;

        // Assert
        assert_eq!(served.is_ok(), is_searchs, "{name}: {served:?}");
        let received = chain.servers[0]
            .received_requests()
            .await
            .expect("recording");
        let bodies: Vec<Value> = received
            .iter()
            .map(|sent| serde_json::from_slice(&sent.body).expect("JSON body"))
            .collect();
        assert!(bodies[0]["include"].to_string().contains(SOURCES), "{name}");
        let offers = |body: &Value| body["tools"].to_string().contains("web_search");
        assert_eq!(bodies.iter().all(offers), !is_searchs, "{name}");
        if is_searchs {
            assert_eq!(bodies.len(), 2, "{name}");
            assert!(
                !bodies[1]["include"].to_string().contains(SOURCES),
                "{name}"
            );
        }
        let learned = learned_keys(&meta);
        assert!(!learned.contains(&WEB_SEARCH), "{name}: {learned:?}");
    }
}

/// Answer the attempts at `target` with `answers` in turn, then succeed.
async fn answer_in_turn(
    chain: &Chain,
    target: usize,
    answers: Vec<ResponseTemplate>,
    stream: bool,
) {
    let server = &chain.servers[target];
    server.reset().await;
    let left = std::sync::Mutex::new(answers.into_iter());
    Mock::given(method("POST"))
        .respond_with(move |_: &wiremock::Request| {
            let next = left.lock().expect("no poison").next();
            next.unwrap_or_else(|| success(Lane::Anthropic, stream))
        })
        .mount(server)
        .await;
}

/// The attempt without the search is an attempt like any other: its own
/// answer is repaired, refreshed, walked past or returned.
#[tokio::test]
async fn what_follows_the_removed_search_is_handled_as_after_any_repair() {
    const LIMIT: &str = "max_tokens";
    const TOO_LONG: &str = "prompt is too long: 300042 tokens > 200000 maximum";
    const FIELD: &str = "max_tokens: 64000 > 32000, which is the maximum allowed number of \
                         output tokens for us.anthropic.zz-search";
    let said = |message: &str| refused_with(Lane::Anthropic, 400, message);
    let status = ResponseTemplate::new;
    // (name, the second answer, whether each request had the search, hits of
    // the next target, the client's error, learned)
    type Row = (
        &'static str,
        ResponseTemplate,
        &'static [bool],
        usize,
        Option<&'static str>,
        &'static [&'static str],
    );
    const TWICE: &[bool] = &[true, false];
    let rows: [Row; 6] = [
        (
            "the same refusal",
            said(UNKNOWN),
            TWICE,
            1,
            Some(UNKNOWN),
            &[],
        ),
        (
            "another refusal",
            said("zz: no"),
            TWICE,
            1,
            Some("zz: no"),
            &[],
        ),
        (
            "prompt too long",
            said(TOO_LONG),
            TWICE,
            1,
            Some(TOO_LONG),
            &[],
        ),
        ("server error", status(503), TWICE, 1, Some("503"), &[]),
        (
            "refused login",
            status(401),
            &[true, false, false],
            0,
            None,
            &[],
        ),
        (
            "a field",
            said(FIELD),
            &[true, false, false],
            0,
            None,
            &[LIMIT],
        ),
    ];
    for (name, second, sent, next, error, learned) in rows {
        for (is_alone, stream) in [(true, false), (true, true), (false, false), (false, true)] {
            // Arrange
            let row = format!("{name}, alone={is_alone}, stream={stream}");
            let mut lanes = vec![(Lane::Anthropic, OPEN)];
            if !is_alone {
                lanes.push((Lane::Invoke, OPEN));
            }
            let chain = start(&lanes, stream).await;
            answer_in_turn(&chain, 0, vec![said(UNKNOWN), second.clone()], stream).await;
            let turn = ChatRequest {
                max_tokens: Some(64_000),
                ..claude_code()
            };

            // Act
            let (served, meta) = send(&chain, turn, stream).await;

            // Assert
            assert_eq!(searches_sent(&chain, 0).await, sent, "{row}");
            let keys: Vec<String> = learned
                .iter()
                .filter_map(|path| crate::field_capability::field_capability_key(path))
                .collect();
            assert_eq!(learned_keys(&meta), keys, "{row}");
            match (error, is_alone) {
                (Some(error), true) => {
                    let got = served.expect_err("no target is left").to_string();
                    assert!(got.contains(error), "{row}: {got}");
                }
                _ => assert!(served.is_ok(), "{row}: {served:?}"),
            }
            if !is_alone {
                assert_eq!(chain.hits().await[1], next, "{row}");
                let went_on = searches_sent(&chain, 1).await;
                assert!(
                    went_on.iter().all(|had| *had),
                    "{row}: the client's request"
                );
            }
        }
    }
}

/// Every target that refuses the search gets its one more request, and a
/// refusal in known words elsewhere is still learned.
#[tokio::test]
async fn each_target_of_a_chain_is_asked_at_most_once_more() {
    // Arrange
    let lanes = [(Lane::Anthropic, OPEN), (Lane::Invoke, OPEN)];
    let chain = start(&lanes, false).await;
    let unavailable = ResponseTemplate::new(503);
    let unknown = refused_with(Lane::Anthropic, 400, UNKNOWN);
    answer_by_search(&chain, 0, unknown, unavailable).await;
    refuse_search(&chain, 1, Lane::Invoke, false).await;

    // Act
    let (served, meta) = send(&chain, claude_code(), false).await;

    // Assert
    assert!(served.is_ok(), "{served:?}");
    assert_eq!(searches_sent(&chain, 0).await, [true, false]);
    assert_eq!(searches_sent(&chain, 1).await, [true, false]);
    assert_eq!(repairs_of(&chain)[2], 1);
    let learned = &meta.learned_capabilities;
    assert_eq!(learned.len(), 1, "{learned:?}");
    assert!(learned[0].state_key.starts_with("p1#"), "{learned:?}");
}

/// The second entry naming the target is not another target.
#[tokio::test]
async fn a_target_named_twice_in_a_chain_is_asked_once_more_in_all() {
    // Arrange
    let mut chain = start(&[(Lane::Anthropic, OPEN), (Lane::Anthropic, OPEN)], false).await;
    let origin = chain.servers[0].uri();
    let mut models: BTreeMap<String, Arc<ResolvedModel>> = BTreeMap::new();
    for nickname in ["m0", "m1"] {
        let provider = Lane::Anthropic.provider(&origin, &chain._jar).await;
        let model = ResolvedModel::new(nickname, "p0", provider, WIRE);
        models.insert(nickname.into(), Arc::new(model));
    }
    chain.router.install_resolved_models(models);
    let unknown = refused_with(Lane::Anthropic, 400, UNKNOWN);
    answer_by_search(&chain, 0, unknown, ResponseTemplate::new(503)).await;

    // Act
    let (served, _) = send(&chain, claude_code(), false).await;

    // Assert
    assert!(served.is_err());
    assert_eq!(searches_sent(&chain, 0).await, [true, false]);
}

/// The log says which kind of refusal the retry answers, and nothing of what
/// the upstream or the client wrote.
#[tokio::test]
async fn the_retry_logs_whether_the_refusal_named_the_search() {
    for (reason, refused) in [
        ("unrecognized", refused_with(Lane::Anthropic, 400, UNKNOWN)),
        ("named", search_refusal(Lane::Anthropic)),
    ] {
        // Arrange
        let chain = start(&[(Lane::Anthropic, OPEN)], false).await;
        answer_by_search(&chain, 0, refused, Lane::Anthropic.answer()).await;

        // Act
        let turn = send(&chain, claude_code(), false);
        let ((served, _), events) = routectl_testkit::with_capture(turn).await;

        // Assert
        assert!(served.is_ok(), "{reason}: {served:?}");
        let lines: Vec<String> = events
            .iter()
            .filter(|e| e.message == "retrying once without an optional part of the request")
            .map(|e| format!("{e:?}"))
            .collect();
        assert_eq!(lines.len(), 1, "{reason}");
        assert!(lines[0].contains(reason), "{reason}: {}", lines[0]);
        assert!(!lines[0].contains("organization"), "{reason}: {}", lines[0]);
    }
}

/// The words were new to routectl, so the refusal is reported as one, though the
/// client got its answer. One that names the search is not.
#[tokio::test]
async fn a_refusal_in_new_words_is_reported_once_whatever_the_retry_gets() {
    for (lane, bedrock, naming) in [(Lane::Invoke, 1, 0), (Lane::Anthropic, 0, 1)] {
        for (name, refused, retry_is_served, is_new) in [
            ("answered", refused_with(lane, 400, UNKNOWN), true, true),
            (
                "refused again",
                refused_with(lane, 400, UNKNOWN),
                false,
                true,
            ),
            ("named", search_refusal(lane), true, false),
        ] {
            for stream in [false, true] {
                // Arrange
                let row = format!("{name} on {lane:?}, stream={stream}");
                let chain = start(&[(lane, OPEN)], stream).await;
                let retried = if retry_is_served {
                    success(lane, stream)
                } else {
                    refused.clone()
                };
                answer_by_search(&chain, 0, refused.clone(), retried).await;

                // Act
                let turn = send(&chain, claude_code(), stream);
                let ((served, _), events) = routectl_testkit::with_capture(turn).await;

                // Assert
                assert_eq!(served.is_ok(), retry_is_served, "{row}: {served:?}");
                assert_eq!(searches_sent(&chain, 0).await, [true, false], "{row}");
                let text = "bedrock validation rejection matched no capability template";
                let warned = events.iter().filter(|e| e.message == text).count();
                let metrics = &chain.router.metrics;
                let counted = [
                    warned as u64,
                    metrics.bedrock_validation_unmatched_total(),
                    metrics.feature_naming_unmatched_total(),
                    metrics.parser_unlocalized_total(),
                ];
                let want = if is_new {
                    [bedrock, bedrock, naming, 1]
                } else {
                    [0; 4]
                };
                assert_eq!(counted, want, "{row}");
            }
        }
    }
}

/// A Chat target is sent the option itself and no search tool, so there is
/// none to leave out.
#[tokio::test]
async fn a_chat_target_that_refuses_the_option_is_not_asked_again() {
    let refused = refused_with(Lane::Responses, 400, UNKNOWN);
    let chain = Chain::answering(&[(Lane::Chat, OPEN)], vec![refused]).await;

    let (served, _) = send(&chain, chat_option(), false).await;

    assert!(served.is_err());
    assert_eq!(chain.hits().await, [1]);
}

/// A refused parameter is about the model: another model on the same endpoint
/// is still tried, which an untyped refusal rules out.
#[tokio::test]
async fn a_refused_parameter_leaves_the_other_models_of_the_endpoint() {
    for (code, hits) in [
        (json!("unsupported_parameter"), [1, 1]),
        (json!("unsupported_value"), [1, 1]),
        (Value::Null, [2, 0]),
    ] {
        // Arrange: both entries have one base URL.
        let refused = ResponseTemplate::new(400).set_body_json(json!({"error": {
            "message": UNKNOWN, "param": "zz", "type": "invalid_request_error", "code": code}}));
        let answers = vec![refused, Lane::Responses.answer()];
        let lanes = [(Lane::Responses, OPEN), (Lane::Responses, OPEN)];
        let chain = Chain::answering(&lanes, answers).await;

        // Act
        let (served, _) = send(&chain, codex(), false).await;

        // Assert
        assert_eq!(chain.hits().await, hits, "{code}");
        assert_eq!(served.is_ok(), hits[1] == 1, "{code}: {served:?}");
    }
}

/// A ledger can hold refusals kept under the code itself. No known client sends
/// a tool of that type, so they move no request.
#[tokio::test]
async fn a_refusal_remembered_under_its_error_code_moves_no_request() {
    use crate::capability_rebuild::{CapabilityEventRow, FROZEN_CATALOG_VERSION};
    use crate::capability_vocab::CURRENT_VOCAB_VERSION;
    for code in ["unsupported_parameter", "unsupported_value"] {
        // Arrange
        let chain = start(&[(Lane::Responses, OPEN), (Lane::Anthropic, OPEN)], false).await;
        let row = CapabilityEventRow::new(
            1,
            Instant::now(),
            "broken".into(),
            Some("f1".into()),
            "live".into(),
            Some("self-identifying".into()),
            None,
            code.into(),
            format!("p0#{WIRE}"),
            "openai-responses".into(),
            FROZEN_CATALOG_VERSION,
            0,
        )
        .with_vocab_version(Some(CURRENT_VOCAB_VERSION));
        let summary = chain.router.rebuild_learned_from_ledger(&Ledger(vec![row]));
        assert_eq!(summary.replayed_negative, 1, "premise: {code} is loaded");

        // Act
        let (served, _) = send(&chain, codex(), false).await;

        // Assert
        assert!(served.is_ok(), "{code}: {served:?}");
        assert_eq!(searches_sent(&chain, 0).await, [true], "{code}");
        assert_eq!(chain.hits().await, [1, 0], "{code}");
    }
}
