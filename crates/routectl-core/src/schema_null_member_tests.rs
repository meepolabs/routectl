//! A `null` member of a Chat reply reads as an absent one, whole and streamed.

use serde::de::DeserializeOwned;
use serde_json::json;

use super::*;
use crate::read_reply;

fn detail() -> ReasoningDetail {
    ReasoningDetail {
        kind: ReasoningDetailKind::Text,
        id: Some("d".into()),
        format: Some("f".into()),
        index: Some(1),
        payload: json!({}),
    }
}

fn call() -> Value {
    json!({"id": "c", "type": "function", "function": {"name": "f", "arguments": "{}"}})
}

/// Every member set. A literal without `..`, so that a new member of a type
/// has to be added here.
fn full_response() -> Value {
    let response = ChatResponse {
        id: "r".into(),
        model: "m".into(),
        created: 7,
        choices: vec![Choice {
            index: 1,
            message: Message {
                role: Role::Assistant,
                content: MessageContent::Text("t".into()),
                reasoning: Some("r".into()),
                reasoning_details: vec![detail()],
                name: Some("n".into()),
                tool_call_id: Some("c".into()),
                tool_calls: Some(vec![call()]),
                refusal: Some("no".into()),
                extras: Map::new(),
            },
            finish_reason: Some("stop".into()),
            matched_stop_sequence: Some("s".into()),
            logprobs: Some(json!({"content": []})),
        }],
        usage: Some(Usage {
            prompt_tokens: 3,
            completion_tokens: 4,
            total_tokens: 7,
            reasoning_tokens: Some(1),
            cache_creation_input_tokens: Some(1),
            cache_read_input_tokens: Some(1),
            cache_creation: Some(CacheCreation::from_lifetimes([(300, 1)])),
            server_tool_use: Some(json!({"web_search_requests": 1})),
            extras: Map::new(),
        }),
        routectl_provider: None,
        extras: Map::new(),
        upstream_meta: None,
    };
    let mut raw = serde_json::to_value(response).expect("JSON");
    // Read but never written.
    raw["routectl_provider"] = json!("p");
    raw
}

/// As [`full_response`], for a stream chunk.
fn full_chunk() -> Value {
    let chunk = ChatChunk {
        id: "r".into(),
        model: "m".into(),
        choices: vec![ChunkChoice {
            index: 1,
            delta: ChunkDelta {
                role: Some(Role::Assistant),
                content: Some("t".into()),
                refusal: Some("no".into()),
                reasoning: Some("r".into()),
                reasoning_details: vec![detail()],
                tool_calls: Some(vec![call()]),
            },
            finish_reason: Some("stop".into()),
            matched_stop_sequence: Some("s".into()),
        }],
        usage: Some(UsageDelta {
            prompt_tokens: Some(3),
            completion_tokens: Some(4),
            total_tokens: Some(7),
            reasoning_tokens: Some(1),
            cache_creation_input_tokens: Some(1),
            cache_read_input_tokens: Some(1),
            cache_creation: Some(CacheCreation::from_lifetimes([(300, 1)])),
            server_tool_use: Some(json!({"web_search_requests": 1})),
            extras: Map::new(),
        }),
        opaque_events: Vec::new(),
        upstream_meta: None,
    };
    serde_json::to_value(chunk).expect("JSON")
}

/// Sets each member of the objects at `nodes` to `null` in turn: it reads as
/// the reply without the member does, and one that has to be there is refused
/// by its path. Returns how many read, and the paths of the refused.
fn sweep<T: DeserializeOwned + std::fmt::Debug>(
    full: &Value,
    nodes: &[&str],
) -> (usize, Vec<String>) {
    let whole = format!("{:?}", read_reply::<T>(full).expect("the full reply reads"));
    let (mut read, mut refused) = (0, Vec::new());
    for node in nodes {
        let members = full.pointer(node).and_then(Value::as_object);
        for name in members.expect("an object").keys() {
            let row = format!("{node}/{name}");
            let mut null = full.clone();
            null.pointer_mut(node).expect("the node")[name] = Value::Null;
            let mut absent = full.clone();
            let object = absent.pointer_mut(node).and_then(Value::as_object_mut);
            object.expect("an object").remove(name);

            match (read_reply::<T>(&null), read_reply::<T>(&absent)) {
                (Ok(null), Ok(absent)) => {
                    let absent = format!("{absent:?}");
                    assert_eq!(format!("{null:?}"), absent, "{row}");
                    assert_ne!(absent, whole, "{row}: the member is not read");
                    read += 1;
                }
                (Err(null), Err(_)) => refused.push(null.to_string()),
                (null, absent) => panic!("{row}: null {null:?}, absent {absent:?}"),
            }
        }
    }
    (read, refused)
}

#[test]
fn a_null_member_of_a_whole_reply_reads_as_an_absent_one() {
    let nodes = [
        "",
        "/choices/0",
        "/choices/0/message",
        "/choices/0/message/reasoning_details/0",
        "/usage",
    ];

    let (read, refused) = sweep::<ChatResponse>(&full_response(), &nodes);

    assert_eq!(read, 27);
    assert_eq!(
        refused,
        [
            "choices: expected array, found null",
            "choices[0].message: expected object, found null",
            "choices[0].message.role: expected string, found null",
            "choices[0].message.reasoning_details[0].type: expected string, found null",
        ]
    );
}

#[test]
fn a_null_member_of_a_stream_chunk_reads_as_an_absent_one() {
    let nodes = [
        "",
        "/choices/0",
        "/choices/0/delta",
        "/choices/0/delta/reasoning_details/0",
        "/usage",
    ];

    let (read, refused) = sweep::<ChatChunk>(&full_chunk(), &nodes);

    assert_eq!(read, 25);
    assert_eq!(
        refused,
        ["choices[0].delta.reasoning_details[0].type: expected string, found null"]
    );
}

/// The members that take a `null` still take no other type.
#[test]
fn a_member_of_another_type_is_refused_by_its_path() {
    let whole = [
        ("/id", "id: expected string"),
        ("/model", "model: expected string"),
        ("/created", "created: expected i64"),
        ("/choices/0/index", "choices[0].index: expected u32"),
        (
            "/choices/0/message/reasoning_details",
            "choices[0].message.reasoning_details: expected array",
        ),
        ("/usage/prompt_tokens", "usage.prompt_tokens: expected u32"),
        (
            "/usage/completion_tokens",
            "usage.completion_tokens: expected u32",
        ),
        ("/usage/total_tokens", "usage.total_tokens: expected u32"),
    ];
    let streamed = [
        ("/id", "id: expected string"),
        ("/model", "model: expected string"),
        ("/choices", "choices: expected array"),
        ("/choices/0/index", "choices[0].index: expected u32"),
        ("/choices/0/delta", "choices[0].delta: expected object"),
        (
            "/choices/0/delta/reasoning_details",
            "choices[0].delta.reasoning_details: expected array",
        ),
    ];
    let planted = |full: Value, place: &str| {
        let mut raw = full;
        *raw.pointer_mut(place).expect("a member") = json!(true);
        raw
    };
    for (place, expected) in whole {
        let defect = read_reply::<ChatResponse>(&planted(full_response(), place));
        let defect = defect.expect_err(place).to_string();
        assert_eq!(defect, format!("{expected}, found boolean"));
    }
    for (place, expected) in streamed {
        let defect = read_reply::<ChatChunk>(&planted(full_chunk(), place));
        let defect = defect.expect_err(place).to_string();
        assert_eq!(defect, format!("{expected}, found boolean"));
    }
}
