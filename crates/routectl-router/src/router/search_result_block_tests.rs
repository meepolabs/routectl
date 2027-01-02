//! A client's search results in a tool result, sent to Bedrock Converse as its
//! own block and refused: the same target is asked once more with them as JSON
//! data. The refusal routectl reads is remembered; any other teaches nothing.

use std::sync::Arc;

use routectl_core::wire_check::{IngressDialect, IngressWire};

use super::*;

const KNOWN: &str = "This model doesn't support the searchResult field for user messages. \
                     Remove searchResult and try again.";

/// The key a learned refusal of the block is stored under.
fn key() -> String {
    crate::field_capability::field_capability_key("searchResult").expect("a path")
}

/// Refusals no reader knows, in the forms Converse and the model behind it use.
const UNKNOWN: [&str; 5] = [
    "Search results are not enabled for this account.",
    "SearchResult title cannot be empty at message 2, content block 0, tool result 0.",
    "The model returned the following errors: messages.2.content.0.tool_result: all content must \
     be type `text` if `is_error` is true",
    "messages.2.content.0.toolResult.content.0.searchResult.title: Extra inputs are not permitted",
    "The model returned the following errors: messages: Citations must be either enabled or \
     disabled on all `search_result` blocks.",
];

const CONVERSE: [(Lane, Restriction); 1] = [(Lane::Converse, OPEN)];

fn found() -> Value {
    json!({"type": "search_result", "source": "https://example.com/a", "title": "A",
           "content": [{"type": "text", "text": "Open daily."}]})
}

/// A Messages client's turn of `tools` whose history ends in a call answered by
/// `last`.
fn turn_of(tools: Vec<ToolDef>, last: Value) -> ChatRequest {
    let messages = json!([
        {"role": "user", "content": "when?"},
        {"role": "assistant", "content": [
            {"type": "tool_use", "id": "t1", "name": "look", "input": {}}]},
        {"role": "user", "content": last},
    ]);
    let mut req = request(RequestProvenance::AnthropicIngress, tools);
    let body = json!({"model": ALIAS, "max_tokens": 64, "messages": messages});
    req.messages = serde_json::from_value::<Vec<Message>>(messages)
        .expect("messages parse")
        .into();
    req.routectl_internal.ingress_wire = Some(IngressWire {
        dialect: IngressDialect::Anthropic,
        client_version: None,
        bytes: serde_json::to_vec(&body).expect("bytes").into(),
    });
    req
}

fn result_of(content: Value) -> Value {
    json!({"type": "tool_result", "tool_use_id": "t1", "content": content})
}

fn searched() -> ChatRequest {
    turn_of(
        vec![function_tool("look")],
        json!([result_of(json!([found()]))]),
    )
}

fn refusal(status: u16, message: &str) -> ResponseTemplate {
    ResponseTemplate::new(status)
        .insert_header("x-amzn-ErrorType", "ValidationException")
        .set_body_json(json!({ "message": message }))
}

/// `(form, whether a web search tool is offered)` of a body: "block" for a
/// `searchResult`, "json" for the data form, "none" for neither.
fn form_of(sent: &wiremock::Request) -> (&'static str, bool) {
    let body: Value = serde_json::from_slice(&sent.body).expect("JSON body");
    let messages = body["messages"].to_string();
    let form = if messages.contains("\"searchResult\"") {
        "block"
    } else if messages.contains(&json!({"json": found()}).to_string()) {
        "json"
    } else {
        "none"
    };
    (form, carries_search(sent))
}

async fn sent(chain: &Chain, target: usize) -> Vec<(&'static str, bool)> {
    let received = chain.servers[target].received_requests().await;
    received.expect("recording").iter().map(form_of).collect()
}

async fn forms(chain: &Chain, target: usize) -> Vec<&'static str> {
    let sent = sent(chain, target).await;
    sent.into_iter().map(|(form, _)| form).collect()
}

/// Make `target` answer what `refuses` says of a body with that refusal, and
/// serve every other.
async fn refusing(
    chain: &Chain,
    target: usize,
    stream: bool,
    refuses: impl Fn((&'static str, bool)) -> Option<ResponseTemplate> + Send + Sync + 'static,
) {
    let server = &chain.servers[target];
    server.reset().await;
    Mock::given(method("POST"))
        .respond_with(move |sent: &wiremock::Request| {
            refuses(form_of(sent)).unwrap_or_else(|| success(Lane::Converse, stream))
        })
        .mount(server)
        .await;
}

async fn refusing_block(chain: &Chain, target: usize, stream: bool, refused: ResponseTemplate) {
    refusing(chain, target, stream, move |(form, _)| {
        (form == "block").then(|| refused.clone())
    })
    .await;
}

/// A chain whose learned refusals act before sending, as with a ledger.
async fn durable(lanes: &[(Lane, Restriction)], stream: bool) -> Chain {
    let mut chain = start(lanes, stream).await;
    chain.router = chain
        .router
        .with_capability_writes_assumed_durable_for_tests();
    chain
}

/// Report each refusal `meta` learned as written, as the daemon does.
fn acknowledge(chain: &Chain, meta: &DispatchMeta) {
    for event in &meta.learned_capabilities {
        assert!(chain.router.acknowledge_durable_field_confirmation(
            &event.state_key,
            &event.capability_key,
            &event.provider_kind,
            event.persistence_generation,
            event.incarnation,
            event.observations,
        ));
    }
}

#[tokio::test]
async fn the_known_refusal_is_answered_with_json_and_remembered_for_that_target() {
    for stream in [false, true] {
        // Arrange
        let lanes = [(Lane::Converse, OPEN), (Lane::ConverseOther, OPEN)];
        let chain = durable(&lanes, stream).await;
        refusing_block(&chain, 0, stream, refusal(400, KNOWN)).await;

        // Act
        let (first, meta) = send(&chain, searched(), stream).await;
        acknowledge(&chain, &meta);
        let (second, again) = send(&chain, searched(), stream).await;

        // Assert
        assert!(first.is_ok() && second.is_ok(), "{first:?} {second:?}");
        assert_eq!(forms(&chain, 0).await, ["block", "json", "json"]);
        assert_eq!(learned_keys(&meta), [key()], "stream={stream}");
        assert!(again.learned_capabilities.is_empty(), "stream={stream}");
        let lane = &meta.learned_capabilities[0].state_key;
        assert_eq!(
            chain.router.shown_refusal_for_tests(lane, &key()),
            ("adjust", Some("changed")),
            "stream={stream}"
        );

        // Act: the first target fails, so the next one is asked.
        refusing(&chain, 0, stream, |_| Some(ResponseTemplate::new(503))).await;
        let (moved, _) = send(&chain, searched(), stream).await;

        // Assert
        assert!(moved.is_ok(), "{moved:?}");
        assert_eq!(forms(&chain, 1).await, ["block"], "stream={stream}");

        // Act: a start that knows only the ledger. The first whole request after
        // one tests every such refusal again.
        let mut chain = restarted(&lanes, stream, &meta).await;
        chain.router = chain
            .router
            .with_capability_writes_assumed_durable_for_tests();
        refusing_block(&chain, 0, stream, refusal(400, KNOWN)).await;
        let (served, _) = send(&chain, searched(), stream).await;
        let (next, _) = send(&chain, searched(), stream).await;

        // Assert
        assert!(served.is_ok() && next.is_ok(), "{served:?} {next:?}");
        let want: &[&str] = if stream {
            &["json", "json"]
        } else {
            &["block", "json", "json"]
        };
        assert_eq!(forms(&chain, 0).await, want, "stream={stream}: restarted");
    }
}

#[tokio::test]
async fn an_unknown_refusal_is_answered_with_json_and_teaches_nothing() {
    for message in UNKNOWN {
        for (status, stream) in [(400, false), (400, true), (422, false)] {
            // Arrange
            let row = format!("{message}, {status}, stream={stream}");
            let chain = durable(&CONVERSE, stream).await;
            refusing_block(&chain, 0, stream, refusal(status, message)).await;

            // Act
            let turn = send(&chain, searched(), stream);
            let ((first, meta), events) = routectl_testkit::with_capture(turn).await;
            let (second, _) = send(&chain, searched(), stream).await;

            // Assert
            assert!(first.is_ok() && second.is_ok(), "{row}: {first:?}");
            assert_eq!(
                forms(&chain, 0).await,
                ["block", "json", "block", "json"],
                "{row}"
            );
            let lines: Vec<String> = events
                .iter()
                .filter(|e| e.message == "retrying once without an optional part of the request")
                .map(|e| format!("{e:?}"))
                .collect();
            assert_eq!(lines.len(), 1, "{row}");
            for said in ["unrecognized", key().as_str()] {
                assert!(lines[0].contains(said), "{row}: {said}: {}", lines[0]);
            }
            assert!(meta.learned_capabilities.is_empty(), "{row}");
            assert!(meta.cleared_capabilities.is_empty(), "{row}");
            assert!(chain.entry(&key()).is_none(), "{row}");
            assert_eq!(chain.router.repairs_per_request()[1], 2, "{row}");
        }
    }
}

/// The second refusal reaches the client as the provider wrote it.
#[tokio::test]
async fn a_refusal_of_the_json_too_is_the_clients() {
    for (first, second) in [(KNOWN, "Still no."), ("No.", "Still no."), ("No.", KNOWN)] {
        for stream in [false, true] {
            // Arrange
            let chain = durable(&CONVERSE, stream).await;
            refusing(&chain, 0, stream, move |(form, _)| {
                Some(refusal(400, if form == "block" { first } else { second }))
            })
            .await;

            // Act
            let (served, meta) = send(&chain, searched(), stream).await;

            // Assert
            let err = served.expect_err("both are refused").to_string();
            assert!(err.contains(second), "{first} / {second}: {err}");
            assert_eq!(forms(&chain, 0).await, ["block", "json"], "{first}");
            assert!(meta.learned_capabilities.is_empty(), "{first}");
        }
    }
}

#[tokio::test]
async fn a_refusal_that_is_not_about_a_sent_block_costs_no_second_request() {
    let tools = || vec![function_tool("look")];
    let text = json!({"type": "text", "text": "t"});
    let plain: RequestFn = || {
        turn_of(
            vec![function_tool("look")],
            json!([result_of(json!("open"))]),
        )
    };
    let rows = [
        ("no search result", plain(), 400, "No."),
        ("no search result, known words", plain(), 400, KNOWN),
        (
            "one that stayed data",
            turn_of(tools(), json!([result_of(json!([found(), text]))])),
            400,
            "No.",
        ),
        (
            "in a message",
            turn_of(tools(), json!([result_of(json!("open")), found()])),
            400,
            "No.",
        ),
        (
            "in both places",
            turn_of(tools(), json!([result_of(json!([found()])), found()])),
            400,
            "No.",
        ),
        (
            "in both places, known words",
            turn_of(tools(), json!([result_of(json!([found()])), found()])),
            400,
            KNOWN,
        ),
        ("rate limit", searched(), 429, "No."),
        ("server error", searched(), 500, "No."),
        ("login", searched(), 401, "No."),
        ("access", searched(), 403, "No."),
        (
            "another block",
            searched(),
            400,
            "messages.0.content.0.image.source.bytes: The PDF specified was not valid.",
        ),
        (
            "another field",
            searched(),
            400,
            "zz_top: Extra inputs are not permitted",
        ),
    ];
    for (name, req, status, message) in rows {
        for stream in [false, true] {
            // Arrange
            let chain = durable(&CONVERSE, stream).await;
            refusing(&chain, 0, stream, move |_| Some(refusal(status, message))).await;

            // Act
            let (served, meta) = send(&chain, req.clone(), stream).await;

            // Assert
            assert!(served.is_err(), "{name}");
            // A refused login is tried once more with the same body.
            let asked = 1 + usize::from(status == 401);
            assert_eq!(chain.hits().await, [asked], "{name}, stream={stream}");
            let sent = chain.servers[0].received_requests().await;
            let sent = sent.expect("recording");
            assert!(sent.iter().all(|one| one.body == sent[0].body), "{name}");
            assert!(meta.learned_capabilities.is_empty(), "{name}");
        }
    }
}

/// Nothing the client sent is lost with the block, so it goes before a web
/// search the turn can do without.
#[tokio::test]
async fn the_block_goes_before_an_optional_web_search() {
    let both = || {
        let mut tools = claude_code().tools.expect("tools");
        tools.push(function_tool("look"));
        turn_of(tools, json!([result_of(json!([found()]))]))
    };
    type Body = (&'static str, bool);
    type Row = (&'static str, fn(Body) -> bool, &'static [Body]);
    let rows: [Row; 2] = [
        (
            "the block is refused",
            |(form, _)| form == "block",
            &[("block", true), ("json", true)],
        ),
        (
            "the search is refused",
            |(_, searches)| searches,
            &[("block", true), ("json", true), ("json", false)],
        ),
    ];
    for (name, refuses, want) in rows {
        for stream in [false, true] {
            // Arrange
            let chain = durable(&CONVERSE, stream).await;
            refusing(&chain, 0, stream, move |body| {
                refuses(body).then(|| refusal(400, "No."))
            })
            .await;

            // Act
            let (served, meta) = send(&chain, both(), stream).await;

            // Assert
            assert!(served.is_ok(), "{name}: {served:?}");
            assert_eq!(sent(&chain, 0).await, want, "{name}, stream={stream}");
            assert!(meta.learned_capabilities.is_empty(), "{name}");
        }
    }
}

#[tokio::test]
async fn each_target_of_a_chain_is_sent_the_block_first() {
    for message in [KNOWN, UNKNOWN[0]] {
        // Arrange: the first target fails once it gets the data form.
        let lanes = [(Lane::Converse, OPEN), (Lane::ConverseOther, OPEN)];
        let chain = durable(&lanes, false).await;
        refusing(&chain, 0, false, move |(form, _)| {
            Some(if form == "block" {
                refusal(400, message)
            } else {
                ResponseTemplate::new(503)
            })
        })
        .await;

        // Act
        let (served, meta) = send(&chain, searched(), false).await;

        // Assert
        assert!(served.is_ok(), "{message}: {served:?}");
        assert_eq!(forms(&chain, 0).await, ["block", "json"], "{message}");
        assert_eq!(forms(&chain, 1).await, ["block"], "{message}");
        assert!(meta.learned_capabilities.is_empty(), "{message}");
    }
}

#[tokio::test]
async fn learning_switched_off_still_answers_and_stores_nothing() {
    for message in [KNOWN, UNKNOWN[0]] {
        // Arrange
        let mut chain = durable(&CONVERSE, false).await;
        let mut config = (*chain.router.config).clone();
        config.capability.enabled = false;
        chain.router.config = Arc::new(config);
        refusing_block(&chain, 0, false, refusal(400, message)).await;

        // Act
        let (first, meta) = send(&chain, searched(), false).await;
        let (second, _) = send(&chain, searched(), false).await;

        // Assert
        assert!(first.is_ok() && second.is_ok(), "{message}");
        assert_eq!(
            forms(&chain, 0).await,
            ["block", "json", "block", "json"],
            "{message}"
        );
        assert!(meta.learned_capabilities.is_empty(), "{message}");
        assert!(chain.entry(&key()).is_none(), "{message}");
    }
}

/// A token count is answered the same way, and teaches what it does of any other
/// refused field.
#[tokio::test]
async fn a_refused_token_count_is_answered_with_json() {
    for (message, is_learned) in [(KNOWN, true), (UNKNOWN[0], false)] {
        // Arrange
        let chain = durable(&CONVERSE, false).await;
        let server = &chain.servers[0];
        server.reset().await;
        Mock::given(method("POST"))
            .respond_with(move |sent: &wiremock::Request| {
                if String::from_utf8_lossy(&sent.body).contains("\"searchResult\"") {
                    refusal(400, message)
                } else {
                    ResponseTemplate::new(200).set_body_json(json!({"inputTokens": 3}))
                }
            })
            .mount(server)
            .await;

        // Act
        let counted = chain.router.count_tokens_with_meta(searched()).await;

        // Assert
        assert!(counted.result.is_ok(), "{message}");
        assert_eq!(chain.hits().await, [2], "{message}");
        assert_eq!(chain.entry(&key()).is_some(), is_learned, "{message}");
    }
}

/// The learned refusal is tested again by a whole request that sends the block:
/// taken, it is forgotten; refused, in whatever words, it stays.
#[tokio::test]
async fn a_learned_refusal_is_tested_again() {
    for (name, answer) in [
        ("taken", None),
        ("refused in the known words", Some(KNOWN)),
        ("refused in other words", Some("No.")),
    ] {
        // Arrange
        let chain = durable(&CONVERSE, false).await;
        refusing_block(&chain, 0, false, refusal(400, KNOWN)).await;
        let (_, meta) = send(&chain, searched(), false).await;
        acknowledge(&chain, &meta);
        refusing(&chain, 0, false, move |(form, _)| {
            answer
                .filter(|_| form == "block")
                .map(|message| refusal(400, message))
        })
        .await;

        // Act
        let mut blocks = 0;
        for _ in 0..=crate::config::CANARY_INTERVAL {
            let before = forms(&chain, 0).await.len();
            let (served, _) = send(&chain, searched(), false).await;
            assert!(served.is_ok(), "{served:?}");
            blocks += forms(&chain, 0).await[before..]
                .iter()
                .filter(|form| **form == "block")
                .count();
            if blocks > 0 {
                break;
            }
        }

        // Assert
        assert_eq!(blocks, 1, "{name}: one request tested it");
        assert_eq!(chain.entry(&key()).is_none(), answer.is_none(), "{name}");
    }
}
