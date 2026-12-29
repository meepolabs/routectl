//! A turn sent with an effort of "none", refused in words nothing recognizes:
//! the same target is asked once more without it, before a web search the turn
//! runs without is left out as well, and neither answer teaches anything.

use routectl_core::ReasoningConfig;
use routectl_core::wire_check::{IngressDialect, IngressWire};

use super::*;

const UNKNOWN: &str = "Reasoning cannot be configured here.";
const WARNED: &str = "effort of none refused in unknown words; retried without it";

/// An OpenAI refusal naming `param`, or no place.
fn refusal(status: u16, message: &str, param: Value, code: Value) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(json!({"error": {
        "message": message, "type": "invalid_request_error", "param": param, "code": code}}))
}

fn unknown(status: u16) -> ResponseTemplate {
    refusal(status, UNKNOWN, Value::Null, Value::Null)
}

fn turning_off(mut req: ChatRequest, reasoning: ReasoningConfig) -> ChatRequest {
    req.reasoning = Some(reasoning);
    req
}

/// `req` with the body its client sent, `said` being what that body states
/// beside the turn. An attempt has a wire record only for such a request.
fn as_sent(mut req: ChatRequest, said: Value) -> ChatRequest {
    let (dialect, mut body) = match req.routectl_internal.provenance {
        RequestProvenance::AnthropicIngress => (
            IngressDialect::Anthropic,
            json!({"messages": [{"role": "user", "content": "hello"}], "max_tokens": 64}),
        ),
        RequestProvenance::ResponsesIngress => (
            IngressDialect::Responses,
            json!({"input": "hello", "max_output_tokens": 64}),
        ),
        _ => (
            IngressDialect::Chat,
            json!({"messages": [{"role": "user", "content": "hello"}], "max_tokens": 64}),
        ),
    };
    let members = body.as_object_mut().expect("an object");
    members.insert("model".into(), ALIAS.into());
    members.extend(said.as_object().expect("an object").clone());
    req.routectl_internal.ingress_wire = Some(IngressWire {
        dialect,
        client_version: None,
        bytes: serde_json::to_vec(&body).expect("serialize").into(),
    });
    req
}

fn effort(level: &str) -> ReasoningConfig {
    ReasoningConfig {
        effort: Some(level.into()),
        ..Default::default()
    }
}

fn plain(provenance: RequestProvenance) -> ChatRequest {
    request(provenance, vec![function_tool("shell")])
}

fn chat_off() -> ChatRequest {
    let req = turning_off(plain(RequestProvenance::OpenaiIngress), effort("none"));
    as_sent(req, json!({"reasoning_effort": "none"}))
}

fn responses_off() -> ChatRequest {
    let req = turning_off(plain(RequestProvenance::ResponsesIngress), effort("none"));
    as_sent(req, json!({"reasoning": {"effort": "none"}}))
}

fn messages_off() -> ChatRequest {
    let disabled = ReasoningConfig {
        enabled: Some(false),
        ..Default::default()
    };
    let req = turning_off(plain(RequestProvenance::AnthropicIngress), disabled);
    as_sent(req, json!({"thinking": {"type": "disabled"}}))
}

/// Thinking off beside a web search the turn runs without.
fn searching_off() -> ChatRequest {
    let req = turning_off(codex(), effort("none"));
    as_sent(req, json!({"reasoning": {"effort": "none"}}))
}

fn body_of(sent: &wiremock::Request) -> Value {
    serde_json::from_slice(&sent.body).expect("JSON body")
}

/// The effort `body` states on either OpenAI format.
fn effort_in(body: &Value) -> Option<&str> {
    body.get("reasoning_effort")
        .or_else(|| body.pointer("/reasoning/effort"))
        .and_then(Value::as_str)
}

/// The effort and the presence of a search in each request `target` received.
async fn sent(chain: &Chain, target: usize) -> Vec<(Option<String>, bool)> {
    let received = chain.servers[target].received_requests().await;
    received
        .expect("recording")
        .iter()
        .map(|sent| {
            let effort = effort_in(&body_of(sent)).map(str::to_string);
            (effort, carries_search(sent))
        })
        .collect()
}

fn off(has_search: bool) -> (Option<String>, bool) {
    (Some("none".into()), has_search)
}

const fn silent(has_search: bool) -> (Option<String>, bool) {
    (None, has_search)
}

/// Make `target` answer `with_none` to a body that states "none", `with_search`
/// to another that carries a search, and `otherwise` to the rest.
async fn answer(
    chain: &Chain,
    target: usize,
    with_none: ResponseTemplate,
    with_search: ResponseTemplate,
    otherwise: ResponseTemplate,
) {
    let server = &chain.servers[target];
    server.reset().await;
    Mock::given(method("POST"))
        .respond_with(move |sent: &wiremock::Request| {
            if effort_in(&body_of(sent)) == Some("none") {
                with_none.clone()
            } else if carries_search(sent) {
                with_search.clone()
            } else {
                otherwise.clone()
            }
        })
        .mount(server)
        .await;
}

async fn answer_by_none(
    chain: &Chain,
    target: usize,
    with_none: ResponseTemplate,
    without: ResponseTemplate,
) {
    answer(chain, target, with_none, without.clone(), without).await;
}

/// Every client format on both OpenAI formats, whole and streamed. The next
/// target of the chain is never needed, and the next turn starts over.
#[tokio::test]
async fn an_unknown_refusal_is_asked_again_without_the_none_on_every_turn() {
    let clients: [(&str, RequestFn); 3] = [
        ("chat", chat_off),
        ("messages", messages_off),
        ("responses", responses_off),
    ];
    for lane in [Lane::Chat, Lane::Responses] {
        for (client, turn) in clients {
            for (status, stream) in [(400, false), (400, true), (422, false), (422, true)] {
                // Arrange
                let row = format!("{client} on {lane:?}, {status}, stream={stream}");
                let chain = start(&[(lane, OPEN), (lane, OPEN)], stream).await;
                answer_by_none(&chain, 0, unknown(status), success(lane, stream)).await;

                // Act
                let (first, meta) = send(&chain, turn(), stream).await;
                let (second, _) = send(&chain, turn(), stream).await;

                // Assert
                assert!(
                    first.is_ok() && second.is_ok(),
                    "{row}: {first:?} {second:?}"
                );
                assert_eq!(
                    sent(&chain, 0).await,
                    [off(false), silent(false), off(false), silent(false)],
                    "{row}"
                );
                assert_eq!(chain.hits().await[1], 0, "{row}");
                assert_eq!(chain.router.repairs_per_request()[1], 2, "{row}");
                assert!(meta.learned_capabilities.is_empty(), "{row}");
                assert!(meta.cleared_capabilities.is_empty(), "{row}");
                assert!(persisted_rows(&meta).is_empty(), "{row}: a restart");
            }
        }
    }
}

/// "none" goes first and the search after it, so a turn with both is asked at
/// most three times, whatever the last answer. A refusal that points at the
/// tools is about the search alone.
#[tokio::test]
async fn a_turn_with_both_loses_the_none_first_and_is_asked_three_times_at_most() {
    let at_tools = refusal(400, UNKNOWN, json!("tools"), Value::Null);
    let served = || success(Lane::Responses, false);
    let rows = [
        (
            "the none was refused",
            [unknown(400), served(), served()],
            vec![off(true), silent(true)],
            true,
        ),
        (
            "the search was refused",
            [unknown(400), unknown(400), served()],
            vec![off(true), silent(true), silent(false)],
            true,
        ),
        (
            "neither was the cause",
            [unknown(400), unknown(400), unknown(400)],
            vec![off(true), silent(true), silent(false)],
            false,
        ),
        (
            "the tools are named",
            [at_tools.clone(), at_tools, served()],
            vec![off(true), off(false)],
            false,
        ),
    ];
    for (name, [with_none, with_search, otherwise], asked, is_served) in rows {
        // Arrange
        let chain = start(&[(Lane::Responses, OPEN)], false).await;
        answer(&chain, 0, with_none, with_search, otherwise).await;

        // Act
        let (served, meta) = send(&chain, searching_off(), false).await;

        // Assert
        assert_eq!(served.is_ok(), is_served, "{name}: {served:?}");
        assert_eq!(sent(&chain, 0).await, asked, "{name}");
        assert!(meta.learned_capabilities.is_empty(), "{name}");
    }
}

/// A refusal that points at the effort and says nothing routectl can act on is
/// answered like one that names no place; one that points elsewhere is not.
#[tokio::test]
async fn only_a_refusal_that_may_be_about_the_none_costs_a_second_request() {
    let at = |param: &str, code: Value| refusal(400, UNKNOWN, json!(param), code);
    let coded = || json!("unsupported_value");
    let rows = [
        ("no place", Lane::Chat, unknown(400), 2),
        (
            "the chat setting",
            Lane::Chat,
            at("reasoning_effort", Value::Null),
            2,
        ),
        (
            "the chat setting, coded",
            Lane::Chat,
            at("reasoning_effort", coded()),
            2,
        ),
        (
            "the responses setting",
            Lane::Responses,
            at("reasoning.effort", Value::Null),
            2,
        ),
        (
            "the responses setting, coded",
            Lane::Responses,
            at("reasoning.effort", coded()),
            2,
        ),
        (
            "the reasoning object",
            Lane::Responses,
            at("reasoning", Value::Null),
            2,
        ),
        (
            "a coded refusal of no place",
            Lane::Chat,
            refusal(400, UNKNOWN, Value::Null, coded()),
            2,
        ),
        ("no body", Lane::Chat, ResponseTemplate::new(400), 2),
        ("another field", Lane::Chat, at("messages", Value::Null), 1),
        (
            "another field, coded",
            Lane::Chat,
            at("messages", coded()),
            1,
        ),
        (
            "another field on responses",
            Lane::Responses,
            at("input", Value::Null),
            1,
        ),
        (
            "the responses setting, from a chat host",
            Lane::Chat,
            at("reasoning.effort", Value::Null),
            2,
        ),
        (
            "the chat setting, from a responses host",
            Lane::Responses,
            at("reasoning_effort", Value::Null),
            2,
        ),
        (
            "another member of the reasoning object",
            Lane::Responses,
            at("reasoning.summary", Value::Null),
            1,
        ),
        (
            "another member of the reasoning object, coded",
            Lane::Responses,
            at("reasoning.context", coded()),
            1,
        ),
        ("another status", Lane::Chat, unknown(413), 1),
        (
            "an overlong prompt",
            Lane::Chat,
            refusal(400, UNKNOWN, Value::Null, json!("context_length_exceeded")),
            1,
        ),
    ];
    for (name, lane, refused, asked) in rows {
        // Arrange
        let chain = Chain::answering(&[(lane, OPEN)], vec![refused]).await;

        // Act
        let (served, meta) = send(&chain, chat_off(), false).await;

        // Assert
        assert!(served.is_err(), "{name}");
        assert_eq!(chain.hits().await, [asked], "{name}");
        assert!(meta.learned_capabilities.is_empty(), "{name}");
    }
}

/// A Responses client's turn at `level` with a summary and a context beside it.
fn reasoning_at(level: &str) -> ChatRequest {
    let mut req = turning_off(plain(RequestProvenance::ResponsesIngress), effort(level));
    let beside = json!({"summary": "auto", "context": "all_turns"});
    req.provider_extras = Some(json!({ "reasoning": beside }));
    let said = json!({"effort": level, "summary": "auto", "context": "all_turns"});
    as_sent(req, json!({ "reasoning": said }))
}

/// A host may refuse the members a Responses client sends beside its effort. A
/// "none" goes out without them, so such a turn is answered at once; one that
/// asks for a level carries them.
#[tokio::test]
async fn a_none_is_sent_without_the_members_a_host_may_refuse() {
    for stream in [false, true] {
        // Arrange
        let chain = start(&[(Lane::Responses, OPEN)], stream).await;
        let server = &chain.servers[0];
        server.reset().await;
        let ok = success(Lane::Responses, stream);
        Mock::given(method("POST"))
            .respond_with(move |sent: &wiremock::Request| {
                let reasoning = body_of(sent)["reasoning"].clone();
                ["summary", "context"]
                    .iter()
                    .find(|member| reasoning.get(**member).is_some())
                    .map_or_else(
                        || ok.clone(),
                        |member| {
                            let named = format!("reasoning.{member}");
                            let message = format!(
                                "Unsupported parameter: '{named}' is not supported with this model."
                            );
                            refusal(400, &message, json!(named), json!("unsupported_parameter"))
                        },
                    )
            })
            .mount(server)
            .await;

        // Act
        let (off, meta) = send(&chain, reasoning_at("none"), stream).await;
        let (high, _) = send(&chain, reasoning_at("high"), stream).await;

        // Assert
        assert!(off.is_ok(), "stream={stream}: {off:?}");
        assert!(
            high.is_err(),
            "stream={stream}: control: the host refuses them"
        );
        assert!(meta.learned_capabilities.is_empty(), "stream={stream}");
        let received = chain.servers[0].received_requests().await;
        let sent: Vec<Value> = received
            .expect("recording")
            .iter()
            .map(|sent| body_of(sent)["reasoning"].clone())
            .collect();
        assert_eq!(
            sent,
            [
                json!({"effort": "none"}),
                json!({"effort": "high", "summary": "auto", "context": "all_turns"}),
            ],
            "stream={stream}"
        );
    }
}

/// Without a "none" on the wire there is nothing to leave out: a turn that says
/// nothing, one that asks for a level, and a target of another format.
#[tokio::test]
async fn a_turn_sent_without_a_none_is_asked_once() {
    let silent_turn: RequestFn = || as_sent(plain(RequestProvenance::OpenaiIngress), json!({}));
    let level: RequestFn = || {
        let req = turning_off(plain(RequestProvenance::OpenaiIngress), effort("high"));
        as_sent(req, json!({"reasoning_effort": "high"}))
    };
    let rows: [(Lane, RequestFn); 8] = [
        (Lane::Chat, silent_turn),
        (Lane::Responses, silent_turn),
        (Lane::Chat, level),
        (Lane::Responses, level),
        (Lane::Anthropic, messages_off),
        (Lane::Invoke, messages_off),
        (Lane::Converse, messages_off),
        (Lane::Gemini, messages_off),
    ];
    for (index, (lane, turn)) in rows.into_iter().enumerate() {
        let chain = Chain::answering(&[(lane, OPEN)], vec![unknown(400)]).await;

        let (served, _) = send(&chain, turn(), false).await;

        assert!(served.is_err(), "row {index}");
        assert_eq!(chain.hits().await, [1], "row {index} on {lane:?}");
    }
}

/// A retry that fails leaves the turn to the next target, which is sent the
/// client's own "none" and may need the same retry.
#[tokio::test]
async fn each_target_of_a_chain_is_asked_again_once() {
    // Arrange
    let chain = start(&[(Lane::Chat, OPEN), (Lane::Responses, OPEN)], false).await;
    answer_by_none(&chain, 0, unknown(400), ResponseTemplate::new(503)).await;
    answer_by_none(&chain, 1, unknown(400), Lane::Responses.answer()).await;

    // Act
    let (served, _) = send(&chain, chat_off(), false).await;

    // Assert
    assert!(served.is_ok(), "{served:?}");
    for target in 0..2 {
        assert_eq!(
            sent(&chain, target).await,
            [off(false), silent(false)],
            "target {target}"
        );
    }
}

/// The second entry naming the target is not another target.
#[tokio::test]
async fn a_target_named_twice_is_asked_again_once_in_all() {
    // Arrange
    let mut chain = start(&[(Lane::Chat, OPEN), (Lane::Chat, OPEN)], false).await;
    let origin = chain.servers[0].uri();
    let mut models: BTreeMap<String, Arc<ResolvedModel>> = BTreeMap::new();
    for nickname in ["m0", "m1"] {
        let provider = Lane::Chat.provider(&origin, &chain._jar).await;
        let model = ResolvedModel::new(nickname, "p0", provider, WIRE);
        models.insert(nickname.into(), Arc::new(model));
    }
    chain.router.install_resolved_models(models);
    answer_by_none(&chain, 0, unknown(400), ResponseTemplate::new(503)).await;

    // Act
    let (served, _) = send(&chain, chat_off(), false).await;

    // Assert
    assert!(served.is_err());
    assert_eq!(sent(&chain, 0).await, [off(false), silent(false)]);
}

/// One line at the default level names the setting, whatever the retry gets,
/// and holds nothing the upstream wrote. The next turn adds none.
#[tokio::test]
async fn a_none_refused_in_unknown_words_is_warned_about_once() {
    for (lane, setting) in [
        (Lane::Chat, "reasoning_effort"),
        (Lane::Responses, "reasoning.effort"),
    ] {
        for (retried, is_served) in [(lane.answer(), true), (unknown(400), false)] {
            // Arrange
            let chain = start(&[(lane, OPEN)], false).await;
            answer_by_none(&chain, 0, unknown(400), retried).await;

            // Act
            let turns = async {
                let (first, _) = send(&chain, chat_off(), false).await;
                let (second, _) = send(&chain, chat_off(), false).await;
                [first.is_ok(), second.is_ok()]
            };
            let (served, events) = routectl_testkit::with_capture(turns).await;

            // Assert
            assert_eq!(served, [is_served; 2], "{setting}");
            let lines: Vec<_> = events.iter().filter(|e| e.message == WARNED).collect();
            assert_eq!(lines.len(), 1, "{setting}");
            let line = lines[0];
            assert_eq!(line.level, tracing::Level::WARN, "{setting}");
            for (field, want) in [
                ("provider", "p0"),
                ("model", "m0"),
                ("setting", setting),
                ("remembered", "false"),
            ] {
                assert_eq!(line.field(field), Some(want), "{setting}: {field}");
            }
            assert!(!format!("{line:?}").contains("configured"), "{line:?}");
        }
    }
}

/// A "none" routectl can read the refusal of is not in unknown words.
#[tokio::test]
async fn a_readable_refusal_of_a_none_writes_no_such_line() {
    let chain = start(&[(Lane::Chat, OPEN)], false).await;
    let readable = refusal(
        400,
        "Unsupported parameter: 'reasoning_effort' is not supported with this model.",
        json!("reasoning_effort"),
        json!("unsupported_parameter"),
    );
    answer_by_none(&chain, 0, readable, Lane::Chat.answer()).await;

    let turn = send(&chain, chat_off(), false);
    let ((served, meta), events) = routectl_testkit::with_capture(turn).await;

    assert!(served.is_ok(), "{served:?}");
    assert_eq!(meta.learned_capabilities.len(), 1);
    assert!(events.iter().all(|event| event.message != WARNED));
}
