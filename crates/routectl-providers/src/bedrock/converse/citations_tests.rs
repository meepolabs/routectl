//! Which Converse citations have a Claude form, and what counts as lost when
//! one has none.

use aws_smithy_types::event_stream::{Header, HeaderValue, Message};
use bytes::Bytes;
use futures::StreamExt;
use routectl_core::{ChatRequest, OpaqueSseEvent, Provider, RequestObservation, RequestProvenance};
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::claude_citation;
use crate::anthropic_api::sse_opaque::{
    MAX_OPAQUE_BYTES_PER_BLOCK, MAX_TOTAL_OPAQUE_BYTES_PER_STREAM,
};
use crate::bedrock::converse::{LANE, eventstream};
use crate::bedrock::{BedrockApiShape, BedrockConfig, BedrockCreds, BedrockProvider, auth};
use crate::translation_drop_metrics::translation_drop_snapshot;

fn found() -> Value {
    json!({"title": "Hours", "source": "doc-a", "sourceContent": [{"text": "Open "}, {"text": "daily."}],
           "location": {"searchResultLocation": {"searchResultIndex": 1, "start": 0, "end": 4}}})
}

fn of_web() -> Value {
    json!({"title": "Hours", "source": "doc-a", "sourceContent": [{"text": "Open"}],
           "location": {"web": {"url": "https://example.com/a", "domain": "example.com"}}})
}

fn at_a_negative_start() -> Value {
    let mut citation = found();
    citation["location"]["searchResultLocation"]["start"] = json!(-1);
    citation
}

fn without(mut citation: Value, parent: &str, member: &str) -> Value {
    let parent = citation.pointer_mut(parent).expect("parent");
    parent.as_object_mut().expect("object").remove(member);
    citation
}

/// A citation missing what Claude's form requires has no form at all; only the
/// title may be absent, and is then null.
#[test]
fn a_citation_is_mapped_whole_or_not_at_all() {
    const AT: &str = "/location/searchResultLocation";
    let whole = json!({"type": "search_result_location", "cited_text": "Open daily.",
        "search_result_index": 1, "start_block_index": 0, "end_block_index": 4,
        "title": "Hours", "source": "doc-a"});
    let mut untitled = whole.clone();
    untitled["title"] = Value::Null;
    let mut no_quote = found();
    no_quote["sourceContent"] = json!([]);
    let rows = [
        ("whole", found(), Some(whole)),
        ("no title", without(found(), "", "title"), Some(untitled)),
        ("no source", without(found(), "", "source"), None),
        ("no quote", without(found(), "", "sourceContent"), None),
        ("an empty quote", no_quote, None),
        ("no location", without(found(), "", "location"), None),
        ("no index", without(found(), AT, "searchResultIndex"), None),
        ("no start", without(found(), AT, "start"), None),
        ("no end", without(found(), AT, "end"), None),
        ("a web page", of_web(), None),
        ("no object", json!("x"), None),
    ];
    for (name, citation, expected) in rows {
        assert_eq!(claude_citation(&citation), expected, "{name}");
    }
}

/// Each kind of document location keeps its numbers as Converse sent them, and
/// one without all three has no form.
#[test]
fn a_document_citation_keeps_the_positions_converse_sent() {
    let rows = [
        (
            "documentChar",
            "char_location",
            "start_char_index",
            "end_char_index",
        ),
        (
            "documentPage",
            "page_location",
            "start_page_number",
            "end_page_number",
        ),
        (
            "documentChunk",
            "content_block_location",
            "start_block_index",
            "end_block_index",
        ),
    ];
    for (converse, claude, start, end) in rows {
        for (from, to) in [(0, 0), (3, 3), (7, 2), (2, 9)] {
            // Arrange
            let citation = json!({"title": "Notes", "sourceContent": [{"text": "Open"}],
                "location": {converse: {"documentIndex": 1, "start": from, "end": to}}});

            // Act
            let mapped = claude_citation(&citation);

            // Assert
            let expected = json!({"type": claude, "cited_text": "Open", "document_index": 1,
                "document_title": "Notes", "file_id": null, start: from, end: to});
            assert_eq!(mapped, Some(expected), "{converse} {from}..{to}");
            for member in ["documentIndex", "start", "end"] {
                let at = format!("/location/{converse}");
                let partial = without(citation.clone(), &at, member);
                assert_eq!(
                    claude_citation(&partial),
                    None,
                    "{converse} without {member}"
                );
            }
        }
    }
}

/// Converse documents each position as an integer of 0 or more. One that is not
/// leaves the citation out, whichever member holds it.
#[test]
fn a_position_is_a_whole_number_of_zero_or_more() {
    let rows = [
        ("zero", json!(0), true),
        ("very large", json!(u64::MAX), true),
        ("negative", json!(-1), false),
        ("fractional", json!(1.5), false),
        ("past the largest integer", json!(1e300), false),
        ("a number in a string", json!("1"), false),
        ("null", Value::Null, false),
    ];
    let document = json!({"sourceContent": [{"text": "Open"}],
        "location": {"documentPage": {"documentIndex": 1, "start": 2, "end": 3}}});
    let kinds = [
        (found(), "searchResultLocation", "searchResultIndex"),
        (document, "documentPage", "documentIndex"),
    ];
    for (whole, kind, index) in kinds {
        for member in [index, "start", "end"] {
            for (name, position, is_kept) in &rows {
                // Arrange
                let mut citation = whole.clone();
                citation["location"][kind][member] = position.clone();

                // Act
                let mapped = claude_citation(&citation);

                // Assert
                assert_eq!(mapped.is_some(), *is_kept, "{kind}.{member}: {name}");
                if let Some(mapped) = mapped {
                    let members = mapped.as_object().expect("object");
                    assert!(members.values().any(|v| v == position), "{name}: {mapped}");
                }
            }
        }
    }
}

fn frame(kind: &str, payload: &Value) -> Vec<u8> {
    let header = |name: &'static str, value: &str| {
        Header::new(name, HeaderValue::String(value.to_owned().into()))
    };
    let message = Message::new(Bytes::from(payload.to_string()))
        .add_header(header(":message-type", "event"))
        .add_header(header(":event-type", kind));
    let mut wire = Vec::new();
    aws_smithy_eventstream::frame::write_message_to(&message, &mut wire).expect("encode frame");
    wire
}

fn upstream(text: &str, citations: &[Value], streamed: bool) -> ResponseTemplate {
    if !streamed {
        return ResponseTemplate::new(200).set_body_json(json!({
            "output": {"message": {"role": "assistant", "content": [
                {"citationsContent": {"content": [{"text": text}], "citations": citations}}]}},
            "stopReason": "end_turn"}));
    }
    let delta = |delta: Value| {
        frame(
            "contentBlockDelta",
            &json!({"contentBlockIndex": 0, "delta": delta}),
        )
    };
    let mut wire: Vec<u8> = citations
        .iter()
        .flat_map(|citation| delta(json!({"citation": citation})))
        .collect();
    if !text.is_empty() {
        wire.extend(delta(json!({"text": text})));
    }
    wire.extend(frame("contentBlockStop", &json!({"contentBlockIndex": 0})));
    wire.extend(frame("messageStop", &json!({"stopReason": "end_turn"})));
    ResponseTemplate::new(200).set_body_raw(wire, "application/vnd.amazon.eventstream")
}

async fn provider(server: &MockServer) -> BedrockProvider {
    let creds = BedrockCreds::BearerKey {
        key: "citations-test-key".into(),
    };
    let cfg = BedrockConfig {
        id: "bedrock-citations".into(),
        region: "us-east-1".into(),
        model_id: "us.anthropic.claude-opus-5-5".into(),
        api_shape: BedrockApiShape::Converse,
        creds: creds.clone(),
        user_agent: None,
        header_extras: Vec::new(),
    };
    let resolved = auth::resolve(&creds, "us-east-1").await.expect("resolve");
    let mut provider = BedrockProvider::new(cfg, resolved).expect("canonical region");
    provider.client =
        crate::http_client::build_no_redirect(None, &server.uri()).expect("loopback client");
    provider.runtime_origin = server.uri();
    provider
}

/// The losses one request left: what the counter gained, what the request
/// noted, and the number of citations each log line names.
#[derive(Debug, PartialEq)]
struct Losses {
    counted: u64,
    noted: u64,
    logged: Vec<String>,
}

/// Send one request that is answered by a cited block of `text`.
async fn losses(
    provenance: RequestProvenance,
    is_probe: bool,
    text: &str,
    citations: &[Value],
    streamed: bool,
) -> Losses {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(upstream(text, citations, streamed))
        .mount(&server)
        .await;
    let provider = provider(&server).await;
    let slot = RequestObservation::new();
    let mut req = ChatRequest {
        model: "us.anthropic.claude-opus-5-5".into(),
        messages: vec![routectl_core::test_utils::user_msg("hi")].into(),
        max_tokens: Some(16),
        ..Default::default()
    };
    req.routectl_internal.provenance = provenance;
    req.routectl_internal.background_probe = is_probe;
    req.routectl_internal.observation = Some(slot.clone());
    let before = counted();
    let exchange = async {
        if streamed {
            let chunks: Vec<_> = provider.stream(req).await.expect("stream").collect().await;
            assert!(chunks.iter().all(Result::is_ok), "{chunks:?}");
        } else {
            provider.complete(req).await.expect("reply");
        }
    };
    let ((), events) = routectl_testkit::with_capture(exchange).await;
    let lines = events
        .iter()
        .filter(|event| event.message.contains("dropping citations"));
    Losses {
        counted: counted() - before,
        noted: slot.snapshot().translation_drops,
        logged: lines
            .flat_map(|event| &event.fields)
            .filter(|(name, _)| name == "citations")
            .map(|(_, value)| value.clone())
            .collect(),
    }
}

fn counted() -> u64 {
    translation_drop_snapshot()
        .iter()
        .filter(|row| row.lane == LANE && row.drop_class == "citation_unrepresentable")
        .map(|row| row.drop_count)
        .sum()
}

#[tokio::test]
async fn citations_a_client_is_not_sent_count_once_a_reply() {
    use RequestProvenance::{AnthropicIngress, OpenaiIngress, ResponsesIngress};
    let rows = [
        ("mapped", AnthropicIngress, "a", vec![found()], 0),
        (
            "no form, twice",
            AnthropicIngress,
            "a",
            vec![of_web(), of_web()],
            2,
        ),
        (
            "one of two",
            AnthropicIngress,
            "a",
            vec![found(), of_web()],
            1,
        ),
        (
            "a position below 0",
            AnthropicIngress,
            "a",
            vec![found(), at_a_negative_start()],
            1,
        ),
        ("on no text", AnthropicIngress, "", vec![found()], 1),
        ("a Chat client", OpenaiIngress, "a", vec![found()], 1),
        (
            "a Responses client",
            ResponsesIngress,
            "a",
            vec![found()],
            1,
        ),
        ("no citation", OpenaiIngress, "a", vec![], 0),
    ];
    for (name, provenance, text, citations, lost) in rows {
        for streamed in [false, true] {
            // Act
            let left = losses(provenance, false, text, &citations, streamed).await;

            // Assert
            let expected = Losses {
                counted: u64::from(lost > 0),
                noted: u64::from(lost > 0),
                logged: (lost > 0).then(|| lost.to_string()).into_iter().collect(),
            };
            assert_eq!(left, expected, "{name}, streamed={streamed}");
        }
    }
}

/// A background probe loses the same citations, but counts and logs none.
#[tokio::test]
async fn citations_a_background_probe_loses_are_neither_counted_nor_logged() {
    // Act
    let mut left = Vec::new();
    for streamed in [false, true] {
        let provenance = RequestProvenance::Library;
        left.push(losses(provenance, true, "a", &[of_web()], streamed).await);
    }

    // Assert
    let none = || Losses {
        counted: 0,
        noted: 0,
        logged: Vec::new(),
    };
    assert_eq!(left, [none(), none()], "whole, then streamed");
}

/// A citation whose Claude form is `bytes` of JSON, most of its characters two
/// bytes long.
fn of_size(bytes: usize) -> Value {
    let quoting = |quote: String| {
        let mut citation = found();
        citation["sourceContent"] = json!([{"text": quote}]);
        citation
    };
    let written = |citation: &Value| claude_citation(citation).expect("form").to_string().len();
    let rest = bytes - written(&quoting("x".to_owned()));
    let citation = quoting("x".repeat(1 + rest % 2) + &"\u{e9}".repeat(rest / 2));
    assert_eq!(written(&citation), bytes);
    citation
}

/// Stream `blocks` to a Messages client, each block's text right after its
/// citations when `in_turn`, else after the citations of all of them, then one
/// more citation on the first: how many citations arrived on each block, and how
/// many the log says were left out.
async fn streamed_to_blocks(blocks: &[Vec<Value>], in_turn: bool) -> (Vec<usize>, Vec<String>) {
    let delta = |index: usize, delta: Value| {
        let payload = json!({"contentBlockIndex": index, "delta": delta});
        frame("contentBlockDelta", &payload)
    };
    let mut wire = Vec::new();
    for (index, citations) in blocks.iter().enumerate() {
        for citation in citations {
            wire.extend(delta(index, json!({"citation": citation})));
        }
        if in_turn {
            wire.extend(delta(index, json!({"text": "Open"})));
        }
    }
    if !in_turn {
        for index in 0..blocks.len() {
            wire.extend(delta(index, json!({"text": "Open"})));
        }
    }
    wire.extend(delta(0, json!({"citation": found()})));
    wire.extend(frame("messageStop", &json!({"stopReason": "end_turn"})));
    let upstream = futures::stream::iter([Ok(Bytes::from(wire))]);
    let reply = eventstream::stream_from("p".into(), upstream, true, true, false, None);
    let (chunks, events) = routectl_testkit::with_capture(reply.collect::<Vec<_>>()).await;

    let mut arrived = vec![0; blocks.len()];
    let mut text = String::new();
    for chunk in chunks {
        let chunk = chunk.expect("chunk");
        for choice in &chunk.choices {
            text.push_str(choice.delta.content.as_deref().unwrap_or_default());
        }
        for event in chunk.opaque_events {
            if let OpaqueSseEvent::UnknownBlockDelta { upstream_index, .. } = event {
                arrived[upstream_index as usize] += 1;
            }
        }
    }
    assert_eq!(text, "Open".repeat(blocks.len()));
    let logged = events
        .iter()
        .filter(|event| event.message.contains("dropping citations"))
        .flat_map(|event| &event.fields)
        .filter(|(name, _)| name == "citations")
        .map(|(_, value)| value.clone());
    (arrived, logged.collect())
}

/// Citations wait for a block's first text up to a size, per block and per
/// reply, where those that no longer wait still count. The ones past it are left out and counted; the ones within it and the
/// text arrive, and so does a citation that need not wait.
#[tokio::test]
async fn citations_wait_for_text_within_a_limit() {
    const FULL_BLOCKS: usize = MAX_TOTAL_OPAQUE_BYTES_PER_STREAM / MAX_OPAQUE_BYTES_PER_BLOCK - 1;
    let half = MAX_OPAQUE_BYTES_PER_BLOCK / 2;
    let small = claude_citation(&found()).expect("form").to_string().len();
    let most = MAX_OPAQUE_BYTES_PER_BLOCK / small;
    let nearly_full = |last: Vec<Value>| {
        let mut blocks = vec![vec![of_size(half), of_size(half)]; FULL_BLOCKS];
        blocks.extend([vec![of_size(half)], last]);
        blocks
    };
    let rows = [
        ("as many as fit", vec![vec![found(); most]], 0),
        ("one more than fit", vec![vec![found(); most + 1]], 1),
        ("a full block", vec![vec![of_size(half), of_size(half)]], 0),
        (
            "a byte past a full block",
            vec![vec![of_size(half), of_size(half + 1)]],
            1,
        ),
        ("a full reply", nearly_full(vec![of_size(half)]), 0),
        (
            "a byte past a full reply",
            nearly_full(vec![of_size(half + 1)]),
            1,
        ),
    ];
    for (name, blocks, lost) in rows {
        for in_turn in [false, true] {
            // Act
            let (arrived, logged) = streamed_to_blocks(&blocks, in_turn).await;

            // Assert
            let mut expected: Vec<usize> = blocks.iter().map(Vec::len).collect();
            *expected.last_mut().expect("a block") -= lost;
            expected[0] += 1;
            assert_eq!(arrived, expected, "{name}, in_turn={in_turn}");
            let named: Vec<String> = (lost > 0).then(|| lost.to_string()).into_iter().collect();
            assert_eq!(logged, named, "{name}, in_turn={in_turn}");
        }
    }
}
