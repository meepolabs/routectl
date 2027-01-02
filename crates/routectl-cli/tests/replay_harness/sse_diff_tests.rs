use serde_json::{Value, json};

use crate::common::replay::sse_diff::{assert_sse_equal, parse_sse_events};

fn sse(s: &str) -> Vec<u8> {
    s.as_bytes().to_vec()
}

#[test]
fn sse_equal_passes_on_identical_trivial() {
    let raw =
        sse("event: message_start\ndata: {\"a\":1}\n\nevent: message_stop\ndata: {\"b\":2}\n\n");
    assert!(assert_sse_equal(&raw, &raw).is_ok());
}

#[test]
fn sse_equal_fails_on_event_name_mismatch() {
    let a = sse("event: foo\ndata: {}\n\nevent: bar\ndata: {}\n\n");
    let e = sse("event: foo\ndata: {}\n\nevent: BAZ\ndata: {}\n\n");
    let err = assert_sse_equal(&a, &e).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("name mismatch at index 1"), "got: {msg}");
}

#[test]
fn sse_equal_fails_on_data_mismatch() {
    let a = sse("data: {\"x\":1}\n\ndata: {\"x\":2}\n\n");
    let e = sse("data: {\"x\":1}\n\ndata: {\"x\":3}\n\n");
    let err = assert_sse_equal(&a, &e).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("data mismatch at index 1"), "got: {msg}");
}

#[test]
fn sse_equal_handles_done_sentinel() {
    let a = sse("data: {\"x\":1}\n\ndata: [DONE]\n\n");
    let e = sse("data: {\"x\":1}\n\ndata: [DONE]\n\n");
    assert!(assert_sse_equal(&a, &e).is_ok());
    let parsed = parse_sse_events(&a).unwrap();
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[1].event, None);
    assert_eq!(parsed[1].data_parsed, Value::String("[DONE]".to_string()));
}

#[test]
fn sse_parser_skips_comment_lines() {
    let raw = sse(":heartbeat\n\ndata: {\"x\":1}\n\n: another comment\ndata: {\"x\":2}\n\n");
    let parsed = parse_sse_events(&raw).unwrap();
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].data_parsed, json!({"x": 1}));
    assert_eq!(parsed[1].data_parsed, json!({"x": 2}));
}

#[test]
fn sse_parser_joins_multi_line_data() {
    let raw = sse("data: {\ndata:   \"foo\": \"bar\"\ndata: }\n\n");
    let parsed = parse_sse_events(&raw).unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].data_parsed, json!({"foo": "bar"}));
}

#[test]
fn sse_parser_tolerates_trailing_newlines() {
    let one = sse("data: {\"x\":1}\n");
    let two = sse("data: {\"x\":1}\n\n");
    let none = sse("data: {\"x\":1}");
    let p1 = parse_sse_events(&one).unwrap();
    let p2 = parse_sse_events(&two).unwrap();
    let p3 = parse_sse_events(&none).unwrap();
    assert_eq!(p1, p2);
    assert_eq!(p2, p3);
    assert_eq!(p1.len(), 1);
}

#[test]
fn sse_parser_normalizes_crlf_to_lf() {
    let crlf = sse(
        "event: message_start\r\ndata: {\"x\":1}\r\n\r\nevent: message_stop\r\ndata: {\"y\":2}\r\n\r\n",
    );
    let lf =
        sse("event: message_start\ndata: {\"x\":1}\n\nevent: message_stop\ndata: {\"y\":2}\n\n");
    let p_crlf = parse_sse_events(&crlf).unwrap();
    let p_lf = parse_sse_events(&lf).unwrap();
    assert_eq!(p_crlf, p_lf);
    assert_eq!(p_crlf.len(), 2);
}

#[test]
fn sse_parser_handles_no_space_after_data_colon() {
    let raw = sse("data:{\"x\":1}\n\n");
    let parsed = parse_sse_events(&raw).unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].data_parsed, json!({"x": 1}));
}
