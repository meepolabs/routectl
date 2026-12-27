//! What a read-only surface says a learned refusal does, against what each lane
//! was really sent and which target served.

use super::freeform_routing_tests::flat_freeform_alone;
use super::*;
use routectl_core::ContentPart;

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
