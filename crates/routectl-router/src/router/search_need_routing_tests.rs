//! Which target serves a turn that carries a hosted web search, by what the
//! turn needs of it: a search `tool_choice` requires, a turn that offers
//! nothing but search, and a search offered beside other tools.

use futures::StreamExt as _;
use routectl_core::capability::RECHECK_REFUSED;

use super::forced_choice_evidence_tests::streamed;
use super::*;
use crate::router::DispatchMeta;
use crate::router::bedrock_learn_breadth_tests::{Ledger, persisted_rows};

const OPEN: Restriction = Restriction::None;

/// The refusal of the dated search tool, as the lane's format words it.
fn search_refusal(lane: Lane) -> ResponseTemplate {
    let refused = ResponseTemplate::new(400);
    if lane == Lane::Anthropic {
        return refused.set_body_json(json!({"type": "error", "error": {
            "type": "invalid_request_error",
            "message": format!("'{WIRE}' does not support tool types: web_search_20250305. \
                                Did you mean one of bash_20250124, custom?")}}));
    }
    refused
        .insert_header("x-amzn-ErrorType", "ValidationException")
        .set_body_json(json!({
            "message": "tool type 'web_search_20250305' is not supported for this model"
        }))
}

fn success(lane: Lane, stream: bool) -> ResponseTemplate {
    if stream {
        streamed(lane)
    } else {
        lane.answer()
    }
}

/// Successes for every lane, whole or streamed.
async fn start(lanes: &[(Lane, Restriction)], stream: bool) -> Chain {
    let answers = lanes.iter().map(|(lane, _)| success(*lane, stream));
    Chain::answering(lanes, answers.collect()).await
}

/// Whether the body `sent` carries the search in any form. A choice of a
/// function or of a remote server's tool is none, whatever the tool is called.
fn carries_search(sent: &wiremock::Request) -> bool {
    let mut body: Value = serde_json::from_slice(&sent.body).expect("JSON body");
    if ["function", "mcp"].contains(&body["tool_choice"]["type"].as_str().unwrap_or_default()) {
        body["tool_choice"].take();
    }
    body.to_string().contains("web_search")
}

/// Make `target` answer a body with a search tool with `with_search`, and any
/// other with `without`.
async fn answer_by_search(
    chain: &Chain,
    target: usize,
    with_search: ResponseTemplate,
    without: ResponseTemplate,
) {
    let server = &chain.servers[target];
    server.reset().await;
    Mock::given(method("POST"))
        .respond_with(move |sent: &wiremock::Request| {
            if carries_search(sent) {
                with_search.clone()
            } else {
                without.clone()
            }
        })
        .mount(server)
        .await;
}

/// Make `target` refuse the search tool and serve a body without it.
async fn refuse_search(chain: &Chain, target: usize, lane: Lane, stream: bool) {
    answer_by_search(chain, target, search_refusal(lane), success(lane, stream)).await;
}

async fn send(chain: &Chain, req: ChatRequest, stream: bool) -> (Result<()>, DispatchMeta) {
    let options = RouterOptions::default();
    if !stream {
        let out = chain.router.complete_with_options(req, options).await;
        return (out.result.map(|_| ()), out.meta);
    }
    let out = chain.router.stream_with_options(req, options).await;
    let served = match out.result {
        Ok(mut chunks) => {
            let mut end = Ok(());
            while let Some(chunk) = chunks.next().await {
                end = end.and(chunk.map(|_| ()));
            }
            end
        }
        Err(err) => Err(err),
    };
    (served, out.meta)
}

/// Whether each request `target` received carried a search tool.
async fn searches_sent(chain: &Chain, target: usize) -> Vec<bool> {
    let received = chain.servers[target].received_requests().await;
    received
        .expect("recording")
        .iter()
        .map(carries_search)
        .collect()
}

/// A fresh chain that knows only what `meta` left in the ledger.
async fn restarted(lanes: &[(Lane, Restriction)], stream: bool, meta: &DispatchMeta) -> Chain {
    let chain = start(lanes, stream).await;
    let summary = chain
        .router
        .rebuild_learned_from_ledger(&Ledger(persisted_rows(meta)));
    assert_eq!(summary.replayed_negative, 1, "premise: the row replayed");
    chain
}

fn learned_keys(meta: &DispatchMeta) -> Vec<&str> {
    meta.learned_capabilities
        .iter()
        .map(|event| event.capability_key.as_str())
        .collect()
}

#[tokio::test]
async fn a_required_search_goes_to_a_target_that_is_sent_it() {
    let rows: [(&str, RequestFn, Vec<Lane>, usize); 8] = [
        (
            "codex",
            forced_codex,
            vec![Lane::Invoke, Lane::Responses],
            1,
        ),
        (
            "codex to claude",
            forced_codex,
            vec![Lane::Invoke, Lane::Chat, Lane::Anthropic],
            2,
        ),
        (
            "codex past a claude target its own function shadows",
            || {
                let tools = vec![function_tool("web_search"), hosted()];
                let req = request(RequestProvenance::ResponsesIngress, tools);
                choosing(req, json!({"type": "web_search"}))
            },
            vec![Lane::Anthropic, Lane::Responses],
            1,
        ),
        (
            "codex past every other format",
            forced_codex,
            vec![
                Lane::Chat,
                Lane::Gemini,
                Lane::Invoke,
                Lane::Converse,
                Lane::Responses,
            ],
            4,
        ),
        (
            "claude beside a function",
            forced_claude_code,
            vec![Lane::Chat, Lane::Anthropic],
            1,
        ),
        (
            "claude alone",
            || forced(claude_search()),
            vec![Lane::Gemini, Lane::Invoke],
            1,
        ),
        (
            "any, search alone",
            || choosing(claude_search(), json!({"type": "any"})),
            vec![Lane::ResponsesMantle, Lane::Converse],
            1,
        ),
        (
            "first target is sent it",
            forced_codex,
            vec![Lane::Responses, Lane::Invoke],
            0,
        ),
    ];
    for (name, req, lanes, serving) in rows {
        for restriction in [
            OPEN,
            Restriction::Configured,
            Restriction::Learned,
            Restriction::Lapsed,
        ] {
            for stream in [false, true] {
                // Arrange: the restriction is on the targets that leave it out.
                let lanes: Vec<_> = lanes
                    .iter()
                    .enumerate()
                    .map(|(i, lane)| (*lane, if i == serving { OPEN } else { restriction }))
                    .collect();
                let chain = start(&lanes, stream).await;

                // Act
                let (served, _) = send(&chain, req(), stream).await;

                // Assert
                let row = format!("{name} {restriction:?} stream={stream}");
                assert!(served.is_ok(), "{row}: {served:?}");
                let mut want = vec![0; lanes.len()];
                want[serving] = 1;
                assert_eq!(chain.hits().await, want, "{row}");
                assert_eq!(searches_sent(&chain, serving).await, [true], "{row}");
                assert_eq!(chain.router.metrics.probe_attempts_total(), 0, "{row}");
            }
        }
    }
}

#[tokio::test]
async fn a_required_search_no_target_is_sent_fails_before_any_call() {
    use Restriction::{Configured, Lapsed, Learned};
    type Row = (&'static str, RequestFn, Vec<(Lane, Restriction)>);
    let rows: [Row; 6] = [
        ("single", forced_codex, vec![(Lane::Invoke, OPEN)]),
        ("lapsed", forced_codex, vec![(Lane::Invoke, Lapsed)]),
        ("configured", forced_codex, vec![(Lane::Chat, Configured)]),
        (
            "chain",
            || forced(claude_search()),
            vec![(Lane::Chat, OPEN), (Lane::Gemini, Learned)],
        ),
        (
            "beside a refusing target",
            forced_claude_code,
            vec![(Lane::Chat, OPEN), (Lane::Anthropic, Learned)],
        ),
        (
            "beside a target the operator restricts",
            forced_claude_code,
            vec![(Lane::Chat, OPEN), (Lane::Anthropic, Configured)],
        ),
    ];
    for (name, req, lanes) in rows {
        for stream in [false, true] {
            // Arrange
            let chain = start(&lanes, stream).await;

            // Act
            let (served, meta) = send(&chain, req(), stream).await;

            // Assert
            let Err(err @ Error::CapabilityUnsupportedEverywhere { .. }) = served else {
                panic!("{name} stream={stream}: {served:?}");
            };
            assert_eq!(
                err.to_string(),
                "capability `web_search` is unsupported on every lane",
                "{name}"
            );
            assert_eq!(chain.hits().await, vec![0; lanes.len()], "{name}");
            assert_eq!(chain.router.metrics.probe_attempts_total(), 0, "{name}");
            assert!(meta.learned_capabilities.is_empty(), "{name}");
        }
    }
}

#[tokio::test]
async fn a_token_count_never_fails_or_moves_for_a_search_a_target_is_not_sent() {
    let rows: [(&str, RequestFn); 3] = [
        ("required", forced_codex),
        ("search alone", || {
            request(RequestProvenance::ResponsesIngress, vec![hosted()])
        }),
        ("optional", codex),
    ];
    for (name, req) in rows {
        let lanes = [(Lane::Invoke, OPEN), (Lane::Anthropic, OPEN)];
        let chain = start(&lanes, false).await;

        let counted = chain.router.count_tokens_with_meta(req()).await;

        assert!(counted.result.is_ok(), "{name}: {:?}", counted.result.err());
        assert_eq!(chain.hits().await, [1, 0], "{name}");
    }
}

/// The count comes from the same target; what its own endpoint refuses says
/// nothing about a message.
#[tokio::test]
async fn a_token_count_leaves_out_a_refused_optional_search_and_learns_nothing() {
    for restriction in [OPEN, Restriction::Configured, Restriction::Learned] {
        // Arrange
        let lanes = [(Lane::Anthropic, restriction), (Lane::Invoke, OPEN)];
        let chain = start(&lanes, false).await;
        refuse_search(&chain, 0, Lane::Anthropic, false).await;

        // Act
        let counted = chain.router.count_tokens_with_meta(claude_code()).await;

        // Assert
        let row = format!("{restriction:?}");
        assert!(counted.result.is_ok(), "{row}: {:?}", counted.result.err());
        let want: &[bool] = if restriction == OPEN {
            &[true, false]
        } else {
            &[false]
        };
        assert_eq!(searches_sent(&chain, 0).await, want, "{row}");
        assert_eq!(chain.hits().await[1], 0, "{row}");
        let is_known = restriction == Restriction::Learned;
        assert_eq!(chain.search_entry().is_some(), is_known, "{row}");
    }
}

/// Leaving out an advisor tool the target refuses can leave a demanded call
/// only search can answer; the search is then not left out as well.
#[tokio::test]
async fn a_strip_that_leaves_only_search_to_call_does_not_leave_it_out_too() {
    let advisor = ToolDef::Other(json!({"type": "advisor_20260301", "name": "advisor"}));
    let demanded = || {
        let tools = vec![advisor.clone(), dated()];
        let req = request(RequestProvenance::AnthropicIngress, tools);
        choosing(req, json!({"type": "any"}))
    };
    for (name, search, sent) in [
        ("both refusals known", Restriction::Learned, vec![]),
        ("search refused now", OPEN, vec![true]),
    ] {
        // Arrange
        let chain = start(&[(Lane::Invoke, search), (Lane::Anthropic, OPEN)], false).await;
        seed(
            &chain.router,
            0,
            Lane::Invoke,
            "advisor",
            Restriction::Learned,
        );
        refuse_search(&chain, 0, Lane::Invoke, false).await;

        // Act
        let (served, _) = send(&chain, demanded(), false).await;

        // Assert
        assert!(served.is_ok(), "{name}: {served:?}");
        assert_eq!(searches_sent(&chain, 0).await, sent, "{name}");
        assert_eq!(searches_sent(&chain, 1).await, [true], "{name}");
    }
}

/// A Responses client's choice of the tool a learned refusal removes goes with
/// it, or the entry for it with a list; the rest stays as written.
#[tokio::test]
async fn a_responses_clients_choice_is_left_out_with_the_tool_a_learned_refusal_removes() {
    let advisor = json!({"type": "advisor"});
    let other = json!({"type": "future_tool"});
    let list = |entries: Value| json!({"type": "allowed_tools", "mode": "auto", "tools": entries});
    let (both, rest) = (list(json!([advisor, other])), list(json!([other])));
    for stream in [false, true] {
        for (restriction, choice, sent_choice) in [
            (Restriction::Learned, &advisor, None),
            (Restriction::Learned, &other, Some(&other)),
            (Restriction::Learned, &both, Some(&rest)),
            (OPEN, &advisor, Some(&advisor)),
            (OPEN, &both, Some(&both)),
        ] {
            // Arrange
            let row = format!("{restriction:?} {choice} stream={stream}");
            let lanes = [(Lane::Responses, restriction)];
            let answers = vec![success(Lane::Responses, stream)];
            let chain = Chain::restricting("advisor", &lanes, answers).await;
            let tools = [advisor.clone(), other.clone()];
            let mut req = request(
                RequestProvenance::ResponsesIngress,
                std::iter::once(function_tool("shell"))
                    .chain(tools.iter().cloned().map(ToolDef::Other))
                    .collect(),
            );
            let client = json!({"tools": tools, "tool_choice": choice});
            req.routectl_internal.ingress_wire = Some(routectl_core::wire_check::IngressWire {
                dialect: routectl_core::wire_check::IngressDialect::Responses,
                client_version: None,
                bytes: serde_json::to_vec(&client).expect("client body").into(),
            });

            // Act
            let (served, _) = send(&chain, choosing(req, choice.clone()), stream).await;

            // Assert
            assert!(served.is_ok(), "{row}: {served:?}");
            let received = chain.servers[0].received_requests().await;
            let sent: Value =
                serde_json::from_slice(&received.expect("recording")[0].body).expect("JSON body");
            assert_eq!(sent.get("tool_choice"), sent_choice, "{row}");
        }
    }
}

/// The one that refused is still sent the search, so it stays as a last resort.
#[tokio::test]
async fn a_required_search_tries_a_target_that_refused_it_last() {
    // Arrange: the target with no refusal is down.
    let lanes = [
        (Lane::Invoke, Restriction::Learned),
        (Lane::Chat, OPEN),
        (Lane::Anthropic, OPEN),
    ];
    let mut answers: Vec<_> = lanes.iter().map(|(lane, _)| lane.answer()).collect();
    answers[2] = ResponseTemplate::new(500);
    let chain = Chain::answering(&lanes, answers).await;

    // Act
    let (served, _) = send(&chain, forced(claude_code()), false).await;

    // Assert
    assert!(served.is_ok(), "{served:?}");
    assert_eq!(chain.hits().await, [1, 0, 1]);
    assert_eq!(searches_sent(&chain, 0).await, [true]);
}

#[tokio::test]
async fn a_refused_optional_search_is_left_out_on_the_same_target_and_learned() {
    let clients: [(Lane, RequestFn, RequestFn); 4] = [
        (Lane::Anthropic, claude_code, forced_claude_code),
        (Lane::Anthropic, codex, forced_codex),
        (Lane::Invoke, claude_code, forced_claude_code),
        (Lane::Converse, claude_code, forced_claude_code),
    ];
    for (lane, optional_turn, required_turn) in clients {
        for stream in [false, true] {
            // Arrange
            let client = optional_turn().routectl_internal.provenance;
            let row = format!("{lane:?} {client:?} stream={stream}");
            let lanes = [(lane, OPEN), (Lane::Anthropic, OPEN)];
            let chain = start(&lanes, stream).await;
            refuse_search(&chain, 0, lane, stream).await;

            // Act
            let (first, meta) = send(&chain, optional_turn(), stream).await;
            let (second, _) = send(&chain, optional_turn(), stream).await;
            let (required, _) = send(&chain, required_turn(), stream).await;

            // Assert
            assert!(
                first.is_ok() && second.is_ok(),
                "{row}: {first:?} {second:?}"
            );
            assert_eq!(
                searches_sent(&chain, 0).await,
                [true, false, false],
                "{row}"
            );
            assert_eq!(chain.wire_tools(0).await, ["shell"], "{row}");
            assert_eq!(learned_keys(&meta), [WEB_SEARCH], "{row}");
            assert!(required.is_ok(), "{row}: {required:?}");
            assert_eq!(
                searches_sent(&chain, 1).await,
                [true],
                "{row}: only the required one"
            );

            // Act: the same two turns after a restart.
            let chain = restarted(&lanes, stream, &meta).await;
            let (optional, _) = send(&chain, optional_turn(), stream).await;
            let (required, _) = send(&chain, required_turn(), stream).await;

            // Assert
            assert!(optional.is_ok() && required.is_ok(), "{row}: restarted");
            assert_eq!(searches_sent(&chain, 0).await, [false], "{row}: restarted");
            assert_eq!(searches_sent(&chain, 1).await, [true], "{row}: restarted");
        }
    }
}

#[tokio::test]
async fn an_optional_search_alone_on_a_refusing_target_is_served_without_it() {
    let chain = start(&[(Lane::Anthropic, OPEN)], false).await;
    refuse_search(&chain, 0, Lane::Anthropic, false).await;

    let (first, _) = send(&chain, claude_code(), false).await;
    let (second, _) = send(&chain, claude_code(), false).await;

    assert!(first.is_ok() && second.is_ok(), "{first:?} {second:?}");
    assert_eq!(searches_sent(&chain, 0).await, [true, false, false]);
}

#[tokio::test]
async fn a_failed_retry_without_the_search_teaches_nothing_about_search() {
    for (name, retried) in [
        ("server error", ResponseTemplate::new(500)),
        ("the same refusal", search_refusal(Lane::Invoke)),
    ] {
        // Arrange
        let chain = start(&[(Lane::Invoke, OPEN), (Lane::Anthropic, OPEN)], false).await;
        answer_by_search(&chain, 0, search_refusal(Lane::Invoke), retried).await;

        // Act
        let (served, meta) = send(&chain, claude_code(), false).await;

        // Assert
        assert!(served.is_ok(), "{name}: {served:?}");
        assert_eq!(searches_sent(&chain, 0).await, [true, false], "{name}");
        assert_eq!(chain.hits().await, [2, 1], "{name}");
        assert!(meta.learned_capabilities.is_empty(), "{name}");
        assert!(chain.search_entry().is_none(), "{name}");
    }
}

#[tokio::test]
async fn leaving_a_search_out_draws_on_the_repairs_one_request_may_make() {
    // Arrange: every target refuses the search, then fails without it.
    let lanes = [(Lane::Invoke, OPEN); 6];
    let chain = start(&lanes, false).await;
    for target in 0..lanes.len() {
        let refused = search_refusal(Lane::Invoke);
        answer_by_search(&chain, target, refused.clone(), refused).await;
    }

    // Act
    let (served, _) = send(&chain, claude_code(), false).await;

    // Assert
    assert!(served.is_err());
    assert_eq!(chain.hits().await, [2, 2, 2, 2, 2, 1]);
}

#[tokio::test]
async fn a_lapsed_refusal_is_tested_again_by_an_optional_search() {
    for is_refused in [false, true] {
        // Arrange
        let lanes = [(Lane::Invoke, Restriction::Lapsed), (Lane::Anthropic, OPEN)];
        let chain = start(&lanes, false).await;
        if is_refused {
            refuse_search(&chain, 0, Lane::Invoke, false).await;
        }

        // Act
        let (served, meta) = send(&chain, claude_code(), false).await;

        // Assert
        assert!(served.is_ok(), "refused={is_refused}: {served:?}");
        assert_eq!(chain.router.metrics.probe_attempts_total(), 1);
        let sent = searches_sent(&chain, 0).await;
        assert_eq!(chain.hits().await[1], 0, "refused={is_refused}");
        if is_refused {
            assert_eq!(sent, [true, false]);
            assert_eq!(
                meta.learned_capabilities[0].evidence_class,
                Some(RECHECK_REFUSED)
            );
            let entry = chain.search_entry().expect("the refusal stays");
            assert_eq!(
                (entry.in_flight, entry.consecutive_failed_probes),
                (false, 1)
            );
        } else {
            assert_eq!(sent, [true]);
            assert_eq!(meta.cleared_capabilities.len(), 1);
            assert!(chain.search_entry().is_none());
        }
    }
}

/// `essential` and `force_supported` both ask for the search to be sent, so a
/// refusal of it moves the turn on.
#[tokio::test]
async fn an_operator_who_insists_on_search_has_a_refused_turn_moved() {
    let rows = [
        ("essential", "essential = [\"web_search\"]\n", [1, 2], true),
        (
            "force_supported",
            "[capability.overrides.p0]\nforce_supported = [\"web_search\"]\n",
            [2, 2],
            false,
        ),
    ];
    for (name, extra, hits, is_learned) in rows {
        // Arrange
        let lanes = [(Lane::Invoke, OPEN), (Lane::Anthropic, OPEN)];
        let answers = vec![search_refusal(Lane::Invoke), Lane::Anthropic.answer()];
        let chain = Chain::configured(WEB_SEARCH, &lanes, answers, extra).await;

        // Act
        let (first, meta) = send(&chain, claude_code(), false).await;
        let (second, _) = send(&chain, claude_code(), false).await;

        // Assert
        assert!(
            first.is_ok() && second.is_ok(),
            "{name}: {first:?} {second:?}"
        );
        assert_eq!(chain.hits().await, hits, "{name}");
        assert_eq!(learned_keys(&meta).len(), usize::from(is_learned), "{name}");
        assert_eq!(searches_sent(&chain, 1).await, [true, true], "{name}");
    }
}

#[tokio::test]
async fn an_unsupported_setting_leaves_out_only_a_search_the_turn_can_do_without() {
    let rows: [(&str, RequestFn, usize); 5] = [
        ("optional", claude_code, 0),
        ("optional, codex", codex, 0),
        (
            "choice forbids calls",
            || choosing(claude_search(), json!({"type": "none"})),
            0,
        ),
        ("required", forced_claude_code, 1),
        ("search alone", claude_search, 1),
    ];
    for (name, req, serving) in rows {
        for stream in [false, true] {
            // Arrange
            let lanes = [
                (Lane::Anthropic, Restriction::Configured),
                (Lane::Invoke, OPEN),
            ];
            let chain = start(&lanes, stream).await;

            // Act
            let (served, _) = send(&chain, req(), stream).await;

            // Assert
            assert!(served.is_ok(), "{name}: {served:?}");
            let mut want = [0, 0];
            want[serving] = 1;
            assert_eq!(chain.hits().await, want, "{name}");
            let sent = searches_sent(&chain, serving).await;
            assert_eq!(sent, [serving == 1], "{name}");
        }
    }
}

/// Another refusal moves the target; the operator's setting still holds there.
#[tokio::test]
async fn a_target_moved_for_another_reason_is_still_not_sent_an_unsupported_search() {
    // Arrange
    let lanes = [
        (Lane::Anthropic, Restriction::Configured),
        (Lane::Invoke, OPEN),
    ];
    let answers = vec![Lane::Anthropic.answer(), ResponseTemplate::new(500)];
    let chain = Chain::answering(&lanes, answers).await;
    seed(
        &chain.router,
        0,
        Lane::Anthropic,
        "computer_use",
        Restriction::Learned,
    );
    let mut req = claude_code();
    req.tools.as_mut().expect("tools").push(ToolDef::Other(
        json!({"type": "computer_20250124", "name": "computer"}),
    ));

    // Act
    let (served, _) = send(&chain, req, false).await;

    // Assert
    assert!(served.is_ok(), "{served:?}");
    assert_eq!(chain.hits().await, [1, 1]);
    assert_eq!(chain.wire_tools(0).await, ["shell", "computer_20250124"]);
}

#[tokio::test]
async fn a_turn_that_offers_only_search_prefers_targets_that_are_sent_it() {
    use Restriction::Learned;
    let auto = || choosing(claude_search(), json!({"type": "auto"}));
    // (name, request, targets, targets that are down, calls per target)
    type Row = (
        &'static str,
        ChatRequest,
        Vec<(Lane, Restriction)>,
        Vec<usize>,
        Vec<usize>,
    );
    let rows: Vec<Row> = vec![
        (
            "no choice",
            claude_search(),
            vec![(Lane::Chat, OPEN), (Lane::Anthropic, OPEN)],
            vec![],
            vec![0, 1],
        ),
        (
            "auto",
            auto(),
            vec![(Lane::Gemini, OPEN), (Lane::Invoke, OPEN)],
            vec![],
            vec![0, 1],
        ),
        (
            "codex",
            codex_search(),
            vec![(Lane::Invoke, OPEN), (Lane::Responses, OPEN)],
            vec![],
            vec![0, 1],
        ),
        (
            "codex to claude",
            codex_search(),
            vec![(Lane::Invoke, OPEN), (Lane::Anthropic, OPEN)],
            vec![],
            vec![0, 1],
        ),
        (
            "served without one when none is sent it",
            auto(),
            vec![(Lane::Chat, OPEN), (Lane::Gemini, OPEN)],
            vec![],
            vec![1, 0],
        ),
        (
            "single target that leaves it out",
            auto(),
            vec![(Lane::Chat, OPEN)],
            vec![],
            vec![1],
        ),
        (
            "a refusing target comes after one that leaves it out",
            auto(),
            vec![
                (Lane::Invoke, Learned),
                (Lane::Chat, OPEN),
                (Lane::Anthropic, OPEN),
            ],
            vec![2],
            vec![0, 1, 1],
        ),
        (
            "and is still tried",
            auto(),
            vec![
                (Lane::Invoke, Learned),
                (Lane::Chat, OPEN),
                (Lane::Anthropic, OPEN),
            ],
            vec![1, 2],
            vec![1, 1, 1],
        ),
        (
            "chain order within a group",
            auto(),
            vec![
                (Lane::Chat, OPEN),
                (Lane::Gemini, OPEN),
                (Lane::Anthropic, OPEN),
                (Lane::Converse, OPEN),
            ],
            vec![2, 3],
            vec![1, 0, 1, 1],
        ),
        (
            "unsupported on a target that leaves it out",
            auto(),
            vec![(Lane::Chat, Restriction::Configured), (Lane::Gemini, OPEN)],
            vec![],
            vec![1, 0],
        ),
        (
            "control: a function beside it",
            choosing(claude_code(), json!({"type": "auto"})),
            vec![(Lane::Chat, OPEN), (Lane::Anthropic, OPEN)],
            vec![],
            vec![1, 0],
        ),
        (
            "control: calls forbidden",
            choosing(claude_search(), json!({"type": "none"})),
            vec![(Lane::Chat, OPEN), (Lane::Anthropic, OPEN)],
            vec![],
            vec![1, 0],
        ),
    ];
    for (name, req, lanes, down, want) in rows {
        for stream in [false, true] {
            // Arrange
            let answers = lanes.iter().enumerate().map(|(i, (lane, _))| {
                if down.contains(&i) {
                    ResponseTemplate::new(500)
                } else {
                    success(*lane, stream)
                }
            });
            let chain = Chain::answering(&lanes, answers.collect()).await;

            // Act
            let (served, _) = send(&chain, req.clone(), stream).await;

            // Assert
            assert!(served.is_ok(), "{name} stream={stream}: {served:?}");
            assert_eq!(chain.hits().await, want, "{name} stream={stream}");
        }
    }
}

#[tokio::test]
async fn a_refused_search_only_turn_moves_and_is_never_sent_without_its_search() {
    let rows: [(&str, RequestFn); 3] = [
        ("no choice", claude_search),
        ("auto", || {
            choosing(claude_search(), json!({"type": "auto"}))
        }),
        ("forced", || forced(claude_search())),
    ];
    for (name, req) in rows {
        for stream in [false, true] {
            // Arrange
            let row = format!("{name} stream={stream}");
            let lanes = [(Lane::Invoke, OPEN), (Lane::Anthropic, OPEN)];
            let chain = start(&lanes, stream).await;
            refuse_search(&chain, 0, Lane::Invoke, stream).await;

            // Act
            let (first, meta) = send(&chain, req(), stream).await;
            let (second, _) = send(&chain, req(), stream).await;

            // Assert
            assert!(
                first.is_ok() && second.is_ok(),
                "{row}: {first:?} {second:?}"
            );
            assert_eq!(searches_sent(&chain, 0).await, [true], "{row}");
            assert_eq!(searches_sent(&chain, 1).await, [true, true], "{row}");
            assert_eq!(learned_keys(&meta), [WEB_SEARCH], "{row}");

            // Act: after a restart, in a chain and alone.
            let chain = restarted(&lanes, stream, &meta).await;
            let (served, _) = send(&chain, req(), stream).await;
            let alone = restarted(&lanes[..1], stream, &meta).await;
            let (refused, _) = send(&alone, req(), stream).await;

            // Assert
            assert!(served.is_ok(), "{row}: {served:?}");
            assert_eq!(chain.hits().await, [0, 1], "{row}: restarted");
            assert!(
                matches!(refused, Err(Error::CapabilityUnsupportedEverywhere { .. })),
                "{row}: {refused:?}"
            );
            assert_eq!(alone.hits().await, [0], "{row}: restarted alone");
        }
    }
}

/// An `openai-responses` target is sent a Messages client's search in OpenAI's
/// own form, so it counts as one that can search. Its Bedrock Mantle surface
/// is sent none.
#[tokio::test]
async fn an_openai_target_is_sent_a_messages_clients_search_in_its_own_form() {
    use Restriction::{Configured, Learned};
    type Row = (
        &'static str,
        RequestFn,
        [(Lane, Restriction); 2],
        usize,
        &'static [&'static str],
    );
    let only: &[&str] = &["web_search"];
    let beside: &[&str] = &["shell", "web_search"];
    let dated: &[&str] = &["shell", "web_search_20250305"];
    let auto: RequestFn = || choosing(claude_search(), json!({"type": "auto"}));
    let rows: [Row; 13] = [
        (
            "search alone",
            claude_search,
            [(Lane::Chat, OPEN), (Lane::Responses, OPEN)],
            1,
            only,
        ),
        (
            "search alone, first",
            auto,
            [(Lane::Responses, OPEN), (Lane::Anthropic, OPEN)],
            0,
            only,
        ),
        (
            "search alone, mantle first",
            auto,
            [(Lane::ResponsesMantle, OPEN), (Lane::Responses, OPEN)],
            1,
            only,
        ),
        (
            "search alone, refused",
            auto,
            [(Lane::Responses, Learned), (Lane::Chat, OPEN)],
            1,
            &[],
        ),
        (
            "search alone, unsupported",
            auto,
            [(Lane::Responses, Configured), (Lane::Chat, OPEN)],
            1,
            &[],
        ),
        (
            "required",
            forced_claude_code,
            [(Lane::Gemini, OPEN), (Lane::Responses, OPEN)],
            1,
            beside,
        ),
        (
            "required, first",
            forced_claude_code,
            [(Lane::Responses, OPEN), (Lane::Anthropic, OPEN)],
            0,
            beside,
        ),
        (
            "required, mantle first",
            forced_claude_code,
            [(Lane::ResponsesMantle, OPEN), (Lane::Responses, OPEN)],
            1,
            beside,
        ),
        (
            "required, refused",
            forced_claude_code,
            [(Lane::Responses, Learned), (Lane::Anthropic, OPEN)],
            1,
            dated,
        ),
        (
            "optional",
            claude_code,
            [(Lane::Responses, OPEN), (Lane::Anthropic, OPEN)],
            0,
            beside,
        ),
        (
            "optional, second",
            claude_code,
            [(Lane::Chat, OPEN), (Lane::Responses, OPEN)],
            0,
            &["shell"],
        ),
        (
            "optional, refused",
            claude_code,
            [(Lane::Responses, Learned), (Lane::Anthropic, OPEN)],
            0,
            &["shell"],
        ),
        (
            "optional, unsupported",
            claude_code,
            [(Lane::Responses, Configured), (Lane::Anthropic, OPEN)],
            0,
            &["shell"],
        ),
    ];
    for (name, req, lanes, serving, tools) in rows {
        for stream in [false, true] {
            // Arrange
            let chain = start(&lanes, stream).await;

            // Act
            let (served, _) = send(&chain, req(), stream).await;

            // Assert
            let row = format!("{name} stream={stream}");
            assert!(served.is_ok(), "{row}: {served:?}");
            let mut want = [0, 0];
            want[serving] = 1;
            assert_eq!(chain.hits().await, want, "{row}");
            assert_eq!(chain.wire_tools(serving).await, tools, "{row}");
        }
    }
}

/// A choice of a remote server's tool demands no hosted search, so a target
/// that may not be sent the search still serves the turn, whatever the tool is
/// called.
#[tokio::test]
async fn a_remote_servers_tool_of_the_searchs_name_does_not_move_the_turn() {
    for restriction in [Restriction::Configured, Restriction::Learned] {
        let mut served_by = Vec::new();
        for name in ["find", "web_search"] {
            // Arrange
            let chain = start(
                &[(Lane::Anthropic, restriction), (Lane::Anthropic, OPEN)],
                false,
            )
            .await;
            let choice = json!({"type": "mcp", "server_label": "s", "name": name});
            let mut req = choosing(codex(), choice);
            req.tools.as_mut().expect("tools").push(ToolDef::Other(
                json!({"type": "mcp", "server_label": "s", "server_url": "https://example.com"}),
            ));

            // Act
            let (served, _) = send(&chain, req, false).await;

            // Assert
            assert!(served.is_ok(), "{restriction:?}, {name}: {served:?}");
            served_by.push((chain.hits().await, chain.wire_tools(0).await));
        }
        assert_eq!(
            served_by[0].0,
            [1, 0],
            "{restriction:?}: the first target serves"
        );
        assert_eq!(served_by[1], served_by[0], "{restriction:?}");
    }
}

#[path = "search_unknown_refusal_tests.rs"]
mod search_unknown_refusal_tests;

#[path = "search_result_block_tests.rs"]
mod search_result_block_tests;

#[path = "effort_unknown_refusal_tests.rs"]
mod effort_unknown_refusal_tests;

#[path = "allowed_list_routing_tests.rs"]
mod allowed_list_routing_tests;

/// What a Bedrock refusal of the search teaches, and whether a log line shows
/// the refusal's words.
fn refusal_learned_and_logged() -> (Vec<String>, bool) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let chain = start(&[(Lane::Invoke, OPEN)], false).await;
        refuse_search(&chain, 0, Lane::Invoke, false).await;
        let sending = Box::pin(send(&chain, claude_code(), false));
        let ((_, meta), events) = routectl_testkit::with_capture(sending).await;
        let logged = format!("{events:?}").contains("is not supported for this model");
        let learned = learned_keys(&meta).into_iter().map(str::to_owned);
        (learned.collect(), logged)
    })
}

#[test]
fn a_refusal_teaches_the_same_with_prompt_redaction_on() {
    routectl_testkit::child_process::in_child(
        module_path!(),
        "a_refusal_teaches_the_same_with_prompt_redaction_on",
        &[("ROUTECTL_LOG_REDACT_PROMPTS", "1".to_owned())],
        |_| {
            assert_eq!(
                refusal_learned_and_logged(),
                (vec!["web_search".to_owned()], false)
            );
        },
    );
}

#[test]
fn a_refusal_teaches_the_same_with_prompt_redaction_off() {
    routectl_testkit::child_process::in_child(
        module_path!(),
        "a_refusal_teaches_the_same_with_prompt_redaction_off",
        &[],
        |_| {
            assert_eq!(
                refusal_learned_and_logged(),
                (vec!["web_search".to_owned()], true)
            );
        },
    );
}
