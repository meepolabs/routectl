//! What a [`ReplyDefect`] says about a reply that does not read, and that it
//! never says a value of it.

use serde::Deserialize;
use serde_json::{Value, json};

use super::*;
use crate::Error;

const MARKER: &str = "zq-reply-value";

#[derive(Debug, Deserialize, PartialEq)]
struct Reply {
    id: String,
    #[serde(default)]
    count: Option<u32>,
    #[serde(default)]
    parts: Vec<Part>,
    #[serde(default)]
    kind: Option<Kind>,
    #[serde(default)]
    usage: Option<Usage>,
    #[serde(default)]
    custom: Option<Custom>,
    #[serde(default)]
    either: Option<Either>,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Part {
    Text {
        text: String,
        #[serde(default)]
        notes: Vec<Value>,
        #[serde(default)]
        index: u32,
    },
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(untagged)]
enum Either {
    Left { left: u32 },
    Right { right: u32 },
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Plain,
}

#[derive(Debug, Deserialize, PartialEq)]
struct Usage {
    total: u32,
    #[serde(flatten)]
    extras: Map<String, Value>,
}

/// Reads through a second, nested read, as the output items do.
#[derive(Debug, PartialEq)]
struct Custom(Usage);

impl<'de> Deserialize<'de> for Custom {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(de)?;
        if value.get("quote").is_some() {
            return Err(de::Error::custom(format!("no {value}")));
        }
        read_reply(&value).map(Self).map_err(de::Error::custom)
    }
}

fn defect_of(raw: &Value) -> String {
    read_reply::<Reply>(raw)
        .expect_err("the reply does not read")
        .to_string()
}

#[test]
fn a_defect_names_the_member_and_the_mismatch_and_quotes_no_value() {
    let text = |part: Value| json!({"id": "a", "parts": [{"type": "text", "text": "b"}, part]});
    let rows = [
        (json!({"count": 1}), "id: missing"),
        (json!({"id": 5}), "id: expected string, found integer"),
        (json!({"id": null}), "id: expected string, found null"),
        (json!([5, MARKER]), "expected object, found array"),
        (json!(MARKER), "expected object, found string"),
        (
            json!({"id": "a", "count": MARKER}),
            "count: expected u32, found string",
        ),
        (
            json!({"id": "a", "count": -7_654_321}),
            "count: expected u32, found negative integer out of range",
        ),
        (
            json!({"id": "a", "count": 7.654_321}),
            "count: expected u32, found decimal",
        ),
        (
            json!({"id": "a", "parts": MARKER}),
            "parts: expected array, found string",
        ),
        (
            json!({"id": "a", "kind": MARKER}),
            "kind: not one of the accepted values",
        ),
        (
            json!({"id": "a", "usage": {"total": MARKER, "x": MARKER}}),
            "usage.total: expected u32, found string",
        ),
        (
            json!({"id": "a", "custom": {"total": MARKER}}),
            "custom.total: expected u32, found string",
        ),
        (
            json!({"id": "a", "custom": {"quote": MARKER}}),
            "custom.*: unexpected shape",
        ),
        (text(json!({"text": MARKER})), "parts[1].type: missing"),
        (text(json!({"type": "text"})), "parts[1].text: missing"),
        (
            text(json!({"type": MARKER})),
            "parts[1].type: not one of the accepted values",
        ),
        // A tagged enum judges its members itself, and which one is lost.
        (
            text(json!({"type": "text", "text": "c", "notes": MARKER})),
            "parts[1].*: expected array, found string",
        ),
        (
            text(json!({"type": "text", "text": {"deep": MARKER}})),
            "parts[1].*: expected string, found object",
        ),
        (
            text(json!({"type": "text", "text": "c", "index": 7_654_321_000_u64})),
            "parts[1].*: expected u32, found integer out of range",
        ),
        // So does an untagged one, unless it was given no members.
        (
            json!({"id": "a", "either": {"left": MARKER}}),
            "either.*: unexpected shape",
        ),
        (
            json!({"id": "a", "either": MARKER}),
            "either: unexpected shape, found string",
        ),
        // A nested read that names the value itself is taken at its word.
        (
            json!({"id": "a", "custom": [MARKER]}),
            "custom: expected object, found array",
        ),
    ];
    for (raw, expected) in rows {
        let quoted = serde_json::from_value::<Reply>(raw.clone()).expect_err("not a reply");

        let defect = defect_of(&raw);

        assert_eq!(defect, expected, "{quoted}");
        assert!(!defect.contains(MARKER) && !defect.contains("7654321"));
    }
}

/// The control of the rows above: the text a defect replaces does quote.
#[test]
fn a_serde_error_quotes_the_value_a_defect_leaves_out() {
    let raw = json!({"id": "a", "count": MARKER});

    let quoted = serde_json::from_value::<Reply>(raw).expect_err("not a reply");

    assert!(quoted.to_string().contains(MARKER), "{quoted}");
}

#[test]
fn a_reply_that_reads_is_the_one_serde_json_reads() {
    let raw = json!({
        "id": "a", "count": 4, "kind": "plain", "usage": {"total": 1, "more": [1, "x"]},
        "parts": [{"type": "text", "text": "b", "notes": [{"n": 1}]}],
        "custom": {"total": 2}, "either": {"right": 3}, "unknown": MARKER
    });

    let read = read_reply::<Reply>(&raw).expect("a reply");

    assert_eq!(read, serde_json::from_value::<Reply>(raw).expect("a reply"));
}

#[test]
fn a_member_name_is_cleaned_and_bounded_and_so_is_a_path() {
    type Named = std::collections::BTreeMap<String, u32>;
    let long = "n".repeat(500);
    let rows = [
        (json!({"a\u{1b}[31m\nb": MARKER}), "a?[31m?b: expected"),
        (json!({long: MARKER}), &format!("{}: ", "n".repeat(64))),
    ];
    for (raw, lead) in rows {
        let defect = read_reply::<Named>(&raw)
            .expect_err("not numbers")
            .to_string();
        assert!(defect.starts_with(lead), "{defect}");
    }

    let nested = (0..50).fold(ReplyDefect::whole("bad"), |d, _| d.within(&"m".repeat(60)));

    let text = nested.to_string();
    assert!(text.starts_with(PATH_CUT) && text.len() < 200, "{text}");
}

#[test]
fn text_that_is_not_json_is_placed_by_line_and_column() {
    for (raw, expected) in [
        (format!("{{\"id\":\"{MARKER}"), "incomplete JSON at line 1"),
        (format!("{MARKER}\n"), "invalid JSON at line 1 column"),
    ] {
        let error = serde_json::from_str::<Reply>(&raw).expect_err("not JSON");

        let defect = ReplyDefect::in_json::<Reply>(raw.as_bytes(), &error).to_string();

        assert!(defect.starts_with(expected), "{defect}");
        assert!(!defect.contains(MARKER), "{defect}");
    }
}

/// The logs render an error by Debug, a client is sent the Display of a
/// stream error: the defect takes the place of the text in the first alone.
#[test]
fn an_error_shows_its_defect_in_debug_and_keeps_its_text_in_display() {
    let defect = || ReplyDefect::at("a.b", "missing");

    let error = Error::stream_rejected(format!("bad {MARKER}"), defect());

    assert_eq!(error.to_string(), format!("streaming: bad {MARKER}"));
    assert_eq!(format!("{error:?}"), r#"Streaming("a.b: missing")"#);
    assert_eq!(error.reply_defect(), Some(&defect()));
    let plain = Error::streaming(format!("bad {MARKER}"));
    assert!(format!("{plain:?}").contains(MARKER), "the control quotes");
}

#[test]
fn the_ways_a_stream_fails_are_told_apart() {
    let defect = || ReplyDefect::whole("bad");
    let rows = [
        (Error::stream_rejected("t", defect()), "rejected_chunk"),
        (Error::normalize_response("p", defect()), "rejected_chunk"),
        (
            Error::upstream_rejected("p", "t", defect()),
            "rejected_chunk",
        ),
        (Error::stream_cut("t"), "connection_cut"),
        (Error::upstream_cut("p", "t"), "connection_cut"),
        (
            Error::normalize_response("p", ReplyFault::cut("t")),
            "connection_cut",
        ),
        (
            Error::upstream_cut_after_refusal("p", "t", defect()),
            "rejected_chunk",
        ),
        (Error::upstream("p", 0, "t"), "provider_error"),
        (Error::upstream("p", 529, "t"), "provider_error"),
        (Error::unreachable("p", "t"), "other"),
        (Error::streaming("t"), "other"),
        (Error::Internal("t".into()), "other"),
    ];
    for (error, kind) in rows {
        assert_eq!(error.stream_failure_kind().as_str(), kind, "{error:?}");
    }
}

/// The client envelope reads the plain error, and only the logs the defect.
#[test]
fn a_known_cause_does_not_change_the_text() {
    let defect = || ReplyDefect::whole("bad");
    let plain = Error::upstream("p", 0, "t");
    for error in [
        Error::upstream_cut("p", "t"),
        Error::upstream_rejected("p", "t", defect()),
        Error::upstream_cut_after_refusal("p", "t", defect()),
    ] {
        assert_eq!(error.to_string(), plain.to_string());
        let logged = format!("{error:?}");
        assert_eq!(
            logged.contains("reply_defect: bad"),
            error.reply_defect().is_some(),
            "{logged}"
        );
    }
    let plain = Error::streaming("t");
    for error in [
        Error::stream_cut("t"),
        Error::stream_rejected("t", defect()),
    ] {
        assert_eq!(error.to_string(), plain.to_string());
    }
}
