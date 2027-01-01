//! Unit tests for `log_safe`. Split out so `log_safe.rs` stays under
//! the 800-line file budget. Loaded via
//! `#[cfg(test)] #[path = "log_safe_tests.rs"] mod tests;` from
//! `log_safe.rs`. `super::*` resolves to the `log_safe` module since
//! this file is the body of `mod tests` declared inside `log_safe`.

use super::{
    MAX, MAX_DEBUG_BODY_BYTES, clean_upstream_error_body, extract_upstream_message,
    redact_prompts_with_flag, sanitize_capped, sanitize_detail_with_flag, sanitize_for_log,
    sanitize_for_log_with_cap, sanitize_upstream_body,
};
use serde_json::json;

#[test]
fn detail_unredacted_truncates_and_strips_but_keeps_short_content() {
    // Default (no prompt redaction): a short detail passes through, control
    // chars are filtered, and the length cap bounds the field.
    assert_eq!(
        sanitize_detail_with_flag("tool_use block missing `id`", false),
        "tool_use block missing `id`"
    );
    assert_eq!(sanitize_detail_with_flag("a\nb", false), "a?b");
    let long = "x".repeat(MAX + 500);
    assert_eq!(sanitize_detail_with_flag(&long, false).chars().count(), MAX);
}

#[test]
fn detail_redacted_collapses_to_length_marker() {
    // With prompt redaction on, a detail that embedded a raw request fragment
    // never reaches the log line -- only the char count survives.
    let detail = "tool_use block is not an object: {\"input\":\"sk-live-LEAKED-SECRET\"}";
    let redacted = sanitize_detail_with_flag(detail, true);
    assert!(!redacted.contains("LEAKED"), "{redacted}");
    assert!(!redacted.contains("sk-live"), "{redacted}");
    assert_eq!(
        redacted,
        format!("<redacted len={}>", detail.chars().count())
    );
}

const ENVELOPE_FIXTURES: &[&str] = &[
    r#"{"error":{"type":"invalid_request_error","message":"x"}}"#,
    "<html>gateway timeout</html>",
    "plain text error",
    r#"{"detail":"tenant-7 trace"}"#,
    r#"{"error":{"message":"Incorrect API key provided","type":"invalid_request_error","code":"invalid_api_key"}}"#,
    r#"{"detail":"tenant-7 trace","status":503}"#,
    r#"{"error":{"message":123}}"#,
    r#"{"error":{"message":"bad","param":"temperature","code":429}}"#,
];

fn pointer_str(body: &str, path: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()?
        .pointer(path)
        .and_then(|v| match v {
            serde_json::Value::String(s) => Some(s.clone()),
            serde_json::Value::Number(n) if path == "/error/code" => Some(n.to_string()),
            _ => None,
        })
}

#[test]
fn parsed_body_helpers_agree_with_string_helpers() {
    for body in ENVELOPE_FIXTURES {
        let parsed = crate::ParsedErrorBody::parse(body);
        let p = parsed.as_ref();

        assert_eq!(
            p.is_some_and(crate::ParsedErrorBody::is_error_envelope),
            serde_json::from_str::<serde_json::Value>(body).is_ok_and(|v| v.get("error").is_some()),
            "envelope: {body}"
        );
        assert_eq!(
            crate::upstream_message_or_excerpt(body, p),
            extract_upstream_message(body),
            "message: {body}"
        );
        let read = |f: fn(&crate::ParsedErrorBody) -> Option<String>| p.and_then(f);
        assert_eq!(
            read(|v| v.error_type().map(str::to_string)),
            pointer_str(body, "/error/type"),
            "type: {body}"
        );
        assert_eq!(
            read(crate::ParsedErrorBody::error_code),
            pointer_str(body, "/error/code"),
            "code: {body}"
        );
        assert_eq!(
            read(|v| v.error_param().map(str::to_string)),
            pointer_str(body, "/error/param"),
            "param: {body}"
        );
    }
}

#[test]
fn ascii_printable_passes_through_unchanged() {
    let s = "claude-sonnet-4-5-20250929";
    assert_eq!(sanitize_for_log(s), s);
}

#[test]
fn space_is_preserved() {
    assert_eq!(sanitize_for_log("a b c"), "a b c");
}

#[test]
fn newline_is_replaced_with_placeholder() {
    // Embedded `\n` would forge fake log lines on text-format
    // tracing subscribers. Must be filtered.
    assert_eq!(sanitize_for_log("a\nb"), "a?b");
}

#[test]
fn ansi_escape_is_replaced_with_placeholder() {
    // ANSI escape sequences could re-color terminal output and
    // hide subsequent log content. Each non-printable byte
    // becomes `?`.
    assert_eq!(sanitize_for_log("\x1b[31mred\x1b[0m"), "?[31mred?[0m");
}

#[test]
fn multibyte_utf8_emoji_replaced_per_char() {
    // Non-ASCII chars are not in the printable set; one
    // placeholder per char regardless of byte width.
    assert_eq!(sanitize_for_log("hi-rocket"), "hi-rocket");
    assert_eq!(sanitize_for_log("hi\u{1F680}rocket"), "hi?rocket");
}

#[test]
fn truncates_at_max_chars() {
    let long = "a".repeat(300);
    let got = sanitize_for_log(&long);
    assert_eq!(got.chars().count(), 256);
    assert!(got.chars().all(|c| c == 'a'));
}

#[test]
fn truncation_happens_before_filter() {
    // `take(256).chars()` runs before the printable filter, so
    // the cap counts EVERY input char including ones that will
    // be replaced. Documents the actual behavior.
    let mut s = String::new();
    for _ in 0..300 {
        s.push('\n');
    }
    let got = sanitize_for_log(&s);
    assert_eq!(got.chars().count(), 256);
    assert!(got.chars().all(|c| c == '?'));
}

#[test]
fn upstream_body_html_collapsed_to_marker() {
    // A misconfigured base_url often lands on a CDN error page.
    // Don't dump multi-KB markup into our error envelope.
    let html = "<!DOCTYPE html><html><head><title>404</title></head>...";
    let got = sanitize_upstream_body(html);
    assert!(got.starts_with("<html error page"), "got: {got}");
}

#[test]
fn upstream_body_short_passes_through_trimmed() {
    let body = "  rate limited, retry in 5s  ";
    assert_eq!(sanitize_upstream_body(body), "rate limited, retry in 5s");
}

#[test]
fn upstream_body_long_truncated_with_marker() {
    let long = "x".repeat(crate::MAX_LOG_BODY_EXCERPT + 100);
    let got = sanitize_upstream_body(&long);
    assert!(
        got.ends_with("... [truncated]"),
        "expected truncation marker; got tail: ...{}",
        &got[got.len().saturating_sub(20)..]
    );
}

/// The cap-aware variant lets callers pick a larger limit
/// (4 KB for the debug-level full-body log) while reusing the
/// same HTML collapse + trim logic. Pin the cap behavior so
/// debug_upstream_error_body's 4 KB ceiling can't silently drift.
#[test]
fn upstream_body_with_cap_respects_explicit_limit() {
    use super::sanitize_upstream_body_with_cap;
    let body = "y".repeat(10_000);
    let got = sanitize_upstream_body_with_cap(&body, super::MAX_DEBUG_BODY_BYTES);
    // 4096 chars + "... [truncated]" tail (15 chars) = 4111
    assert_eq!(
        got.len(),
        super::MAX_DEBUG_BODY_BYTES + "... [truncated]".len()
    );
    assert!(got.ends_with("... [truncated]"));

    // Short bodies pass through unchanged.
    let short = "tiny";
    assert_eq!(
        sanitize_upstream_body_with_cap(short, super::MAX_DEBUG_BODY_BYTES),
        "tiny"
    );

    // HTML collapse still applies regardless of cap.
    let html = "<!DOCTYPE html><html>...500 lines...</html>";
    let got = sanitize_upstream_body_with_cap(html, super::MAX_DEBUG_BODY_BYTES);
    assert!(got.starts_with("<html error page"));
}

/// Over the byte cap, the excerpt ends at the last ASCII space (a byte no
/// scrub span takes) before the budget, so the TOTAL output (excerpt plus
/// marker) stays within `cap` bytes and valid UTF-8; multi-byte text with
/// no such byte before the budget is dropped whole, leaving the marker.
/// A char-count cap would emit up to `4 * cap` bytes for 4-byte-char input.
#[test]
fn upstream_body_byte_cap_cuts_at_a_space_or_leaves_only_the_marker() {
    use super::sanitize_upstream_body_with_byte_cap;
    const MARKER: &str = "... [truncated]";
    let cap = crate::MAX_ERROR_BODY_BYTES;
    let head = "\u{1F600}".repeat(16_000);
    let rows = [
        (
            "four-byte text with no ascii byte",
            "\u{1F600}".repeat(20_000),
            MARKER.to_owned(),
        ),
        (
            "four-byte text with a space before the budget",
            format!("{head} {}", "\u{1F600}".repeat(2_000)),
            format!("{head}{MARKER}"),
        ),
    ];
    for (name, input, expected) in &rows {
        assert!(input.len() > cap, "{name}: sanity, input exceeds the cap");

        let got = sanitize_upstream_body_with_byte_cap(input, cap);

        assert_eq!(got, *expected, "{name}");
        assert!(got.len() <= cap, "{name}: {} bytes", got.len());
    }
}

/// A body exactly at the byte cap passes through whole, with no marker.
#[test]
fn upstream_body_at_the_byte_cap_passes_through_whole() {
    use super::sanitize_upstream_body_with_byte_cap;
    let cap = crate::MAX_ERROR_BODY_BYTES;
    let at = "\u{1F600}".repeat(cap / 4);
    assert_eq!(at.len(), cap, "sanity: input is exactly at the byte cap");

    let got = sanitize_upstream_body_with_byte_cap(&at, cap);

    assert_eq!(got, at);
}

// -----------------------------------------------------------------
// Redaction tests (ROUTECTL_LOG_REDACT_PROMPTS=1)
// -----------------------------------------------------------------

#[test]
fn redact_disabled_returns_clone_unchanged() {
    let body = json!({
        "model": "claude-sonnet-4-5",
        "messages": [{"role":"user","content":"secret"}],
    });
    let got = redact_prompts_with_flag(&body, false);
    assert_eq!(got, body);
}

#[test]
fn redact_openai_chat_string_content_replaces_user_text() {
    // OpenAI Chat Completions request shape: messages[].content
    // is a plain string. Redaction must replace the string and
    // preserve sibling structural fields (role, model).
    let body = json!({
        "model": "gpt-5",
        "temperature": 0.7,
        "messages": [
            {"role": "system", "content": "You are a helpful assistant."},
            {"role": "user", "content": "secret prompt"},
        ],
        "tools": [{"type": "function", "function": {"name": "foo"}}],
    });
    let got = redact_prompts_with_flag(&body, true);
    assert_eq!(got["model"], "gpt-5");
    assert_eq!(got["temperature"], 0.7);
    assert_eq!(got["messages"][0]["role"], "system");
    assert_eq!(got["messages"][0]["content"], "<redacted len=28>");
    assert_eq!(got["messages"][1]["role"], "user");
    assert_eq!(got["messages"][1]["content"], "<redacted len=13>");
    // Tool defs preserve structure (function.name is structural).
    assert_eq!(got["tools"][0]["function"]["name"], "foo");
}

#[test]
fn redact_openai_chat_array_content_replaces_text_blocks() {
    // OpenAI Chat Completions also accepts array-of-parts content.
    let body = json!({
        "messages": [{
            "role": "user",
            "content": [
                {"type": "text", "text": "alpha"},
                {"type": "image_url", "image_url": {"url": "https://x"}},
            ],
        }],
    });
    let got = redact_prompts_with_flag(&body, true);
    assert_eq!(got["messages"][0]["content"][0]["type"], "text");
    assert_eq!(got["messages"][0]["content"][0]["text"], "<redacted len=5>");
    // image_url is not text; preserve.
    assert_eq!(
        got["messages"][0]["content"][1]["image_url"]["url"],
        "https://x"
    );
}

#[test]
fn redact_anthropic_messages_replaces_text_thinking_and_tool_input() {
    // Anthropic Messages: top-level system, content array of parts
    // (text/thinking/tool_use/tool_result).
    let body = json!({
        "model": "claude-sonnet-4-5",
        "system": "You are helpful.",
        "messages": [{
            "role": "assistant",
            "content": [
                {"type": "text", "text": "answer"},
                {"type": "thinking", "thinking": "let me think"},
                {"type": "tool_use", "id": "t1", "name": "calc",
                 "input": {"x": 1, "expr": "secret"}},
                {"type": "tool_result", "tool_use_id": "t1",
                 "content": "result body"},
            ],
        }],
        "tools": [{"name": "calc", "input_schema": {"type": "object"}}],
    });
    let got = redact_prompts_with_flag(&body, true);
    // Structural preservation.
    assert_eq!(got["model"], "claude-sonnet-4-5");
    assert_eq!(got["messages"][0]["role"], "assistant");
    assert_eq!(got["messages"][0]["content"][2]["id"], "t1");
    assert_eq!(got["messages"][0]["content"][2]["name"], "calc");
    assert_eq!(got["messages"][0]["content"][3]["tool_use_id"], "t1");
    // Tool definition structure preserved (name, schema type).
    assert_eq!(got["tools"][0]["name"], "calc");
    assert_eq!(got["tools"][0]["input_schema"]["type"], "object");
    // Redactions.
    assert_eq!(got["system"], "<redacted len=16>");
    assert_eq!(got["messages"][0]["content"][0]["text"], "<redacted len=6>");
    assert_eq!(
        got["messages"][0]["content"][1]["thinking"],
        "<redacted len=12>"
    );
    // tool_use input replaced wholesale.
    assert_eq!(
        got["messages"][0]["content"][2]["input"],
        json!({"redacted": true})
    );
    // tool_result content (string variant).
    assert_eq!(
        got["messages"][0]["content"][3]["content"],
        "<redacted len=11>"
    );
}

#[test]
fn redact_anthropic_system_array_form_recurses_into_blocks() {
    // Anthropic system can be an array of {type:"text", text:...}
    // blocks; ensure recursion hits the inner text fields.
    let body = json!({
        "system": [
            {"type": "text", "text": "block one", "cache_control": {"type": "ephemeral"}},
            {"type": "text", "text": "block two"},
        ],
    });
    let got = redact_prompts_with_flag(&body, true);
    assert_eq!(got["system"][0]["type"], "text");
    assert_eq!(got["system"][0]["text"], "<redacted len=9>");
    // cache_control is structural; preserve.
    assert_eq!(got["system"][0]["cache_control"]["type"], "ephemeral");
    assert_eq!(got["system"][1]["text"], "<redacted len=9>");
}

#[test]
fn debug_upstream_error_body_redacts_reasoning_artifacts_from_json_envelope() {
    // An upstream error envelope can echo the request's reasoning-replay
    // carry artifacts. The DEBUG-body path must strip all four shapes
    // (encrypted_content, a thinking signature, redacted_thinking data, a
    // reasoning item id) unconditionally -- independent of the prompt knob --
    // by routing parseable bodies through the shared redaction entry point
    // before serialization.
    let redacted_thinking_blob = format!("SECRET-REDACTED-THINKING-BLOB-{}", "X".repeat(300));
    let body = json!({
        "error": {
            "message": "bad request",
            "echoed_input": [
                {"type": "reasoning", "id": "rs_SECRET_ITEM_ID",
                 "encrypted_content": "SECRET-REASONING-BLOB"},
                {"type": "redacted_thinking", "data": redacted_thinking_blob},
                {"type": "thinking", "thinking": "chain of thought",
                 "signature": "SECRET-THINKING-SIGNATURE"},
            ],
        },
    })
    .to_string();

    let cleaned = clean_upstream_error_body(&body);

    assert!(!cleaned.contains("SECRET-REASONING-BLOB"), "{cleaned}");
    assert!(!cleaned.contains("rs_SECRET_ITEM_ID"), "{cleaned}");
    assert!(
        !cleaned.contains("SECRET-REDACTED-THINKING-BLOB"),
        "{cleaned}"
    );
    assert!(!cleaned.contains("SECRET-THINKING-SIGNATURE"), "{cleaned}");
    // The operator-facing error message stays visible for triage.
    assert!(cleaned.contains("bad request"), "{cleaned}");
}

#[test]
fn debug_upstream_error_body_falls_back_for_non_json() {
    // A non-JSON body (HTML error page, control chars) keeps the
    // HTML-collapse + control-char-strip fallback so log injection stays
    // impossible and the log does not fill with markup.
    let html = "<!DOCTYPE html><html>\r\n\x1b[31mboom</html>";
    let cleaned = clean_upstream_error_body(html);
    assert!(!cleaned.contains('\r'), "{cleaned}");
    assert!(!cleaned.contains('\n'), "{cleaned}");
    assert!(!cleaned.contains('\x1b'), "{cleaned}");
    assert!(cleaned.starts_with("<html error page"), "{cleaned}");
}

#[test]
fn redact_reasoning_carry_blobs_encrypted_content_and_data() {
    // Reasoning-replay carry payloads must never reach a trace body: the
    // OpenAI Responses reasoning item's `encrypted_content`, its upstream
    // `id`, and a `redacted_thinking` blob (on `data`) all collapse to a
    // length marker. (Bedrock `reasoningText.signature` is a
    // deliberately-kept triage signal and is intentionally NOT swept -- see
    // `redact_bedrock_converse_reasoning_redacted_content_replaced`.)
    let redacted_thinking_blob = format!("SECRET-REDACTED-THINKING-BLOB-{}", "X".repeat(300));
    let body = json!({
        "model": "gpt-5",
        "input": [
            {"type": "reasoning", "id": "rs_SECRET_ITEM_ID",
             "encrypted_content": "SECRET-REASONING-BLOB"},
            {"type": "redacted_thinking", "data": redacted_thinking_blob},
        ],
    });
    let got = redact_prompts_with_flag(&body, true);
    let dump = got.to_string();
    assert!(!dump.contains("SECRET-REASONING-BLOB"), "{dump}");
    assert!(!dump.contains("SECRET-REDACTED-THINKING-BLOB"), "{dump}");
    // The reasoning item id is a replay artifact and must be redacted
    // too, while the structural `type` stays visible for triage.
    assert!(!dump.contains("rs_SECRET_ITEM_ID"), "{dump}");
    assert_eq!(got["input"][0]["type"], "reasoning");
    assert!(
        got["input"][0]["id"]
            .as_str()
            .unwrap()
            .starts_with("<redacted len="),
        "{got}"
    );
    assert!(
        got["input"][0]["encrypted_content"]
            .as_str()
            .unwrap()
            .starts_with("<redacted len="),
        "{got}"
    );
}

#[test]
fn redact_reasoning_artifacts_are_knob_independent() {
    // The prompt-redaction knob being OFF must NOT expose reasoning-replay
    // carry artifacts: encrypted_content, a reasoning item id, a thinking
    // signature, and a redacted_thinking data blob all redact regardless.
    let redacted_thinking_blob = format!("SECRET-REDACTED-THINKING-BLOB-{}", "X".repeat(300));
    let body = json!({
        "model": "gpt-5",
        "input": [
            {"type": "reasoning", "id": "rs_SECRET_ITEM_ID",
             "encrypted_content": "SECRET-REASONING-BLOB"},
            {"type": "redacted_thinking", "data": redacted_thinking_blob},
            {"type": "thinking", "thinking": "chain of thought",
             "signature": "SECRET-THINKING-SIGNATURE"},
        ],
    });
    let got = redact_prompts_with_flag(&body, false);
    let dump = got.to_string();
    assert!(!dump.contains("SECRET-REASONING-BLOB"), "{dump}");
    assert!(!dump.contains("rs_SECRET_ITEM_ID"), "{dump}");
    assert!(!dump.contains("SECRET-REDACTED-THINKING-BLOB"), "{dump}");
    assert!(!dump.contains("SECRET-THINKING-SIGNATURE"), "{dump}");
    // Prompt/content text is UNTOUCHED with the knob off: the thinking
    // chain-of-thought text stays visible (only the reasoning artifacts
    // are unconditionally redacted).
    assert_eq!(got["input"][2]["thinking"], "chain of thought");
    // Structural discriminators stay visible.
    assert_eq!(got["input"][0]["type"], "reasoning");
    assert_eq!(got["input"][2]["type"], "thinking");
}

#[test]
fn redact_off_leaves_non_reasoning_ids_and_content_visible() {
    // Knob off: a non-reasoning item id (message / tool_use) and message
    // content stay fully visible -- only reasoning artifacts are swept.
    let body = json!({
        "id": "msg_01",
        "model": "claude-sonnet-4-5",
        "content": [
            {"type": "text", "text": "visible answer"},
            {"type": "tool_use", "id": "t1", "name": "calc", "input": {"x": 1}},
        ],
    });
    let got = redact_prompts_with_flag(&body, false);
    assert_eq!(got["id"], "msg_01");
    assert_eq!(got["content"][0]["text"], "visible answer");
    assert_eq!(got["content"][1]["id"], "t1");
    assert_eq!(got["content"][1]["input"], json!({"x": 1}));
}

#[test]
fn redact_openai_responses_replaces_instructions_and_input_text() {
    // OpenAI Responses: top-level instructions + input array of
    // {type:"input_text", text:...} parts.
    let body = json!({
        "model": "gpt-5",
        "instructions": "you are helpful",
        "input": [
            {"type": "message", "role": "user", "content": [
                {"type": "input_text", "text": "the prompt"},
            ]},
        ],
        "tool_choice": "auto",
    });
    let got = redact_prompts_with_flag(&body, true);
    assert_eq!(got["model"], "gpt-5");
    assert_eq!(got["tool_choice"], "auto");
    assert_eq!(got["instructions"], "<redacted len=15>");
    assert_eq!(got["input"][0]["content"][0]["text"], "<redacted len=10>");
    // Structural type preserved.
    assert_eq!(got["input"][0]["content"][0]["type"], "input_text");
}

#[test]
fn redact_response_body_preserves_finish_reason_and_usage() {
    // OpenAI Chat Completions response body: choices[].message.content
    // gets redacted; usage / finish_reason / model / id stay intact
    // so operators can still triage cost + termination.
    let body = json!({
        "id": "chatcmpl-abc",
        "model": "gpt-5",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "long answer"},
            "finish_reason": "stop",
        }],
        "usage": {"prompt_tokens": 10, "completion_tokens": 20, "total_tokens": 30},
    });
    let got = redact_prompts_with_flag(&body, true);
    assert_eq!(got["id"], "chatcmpl-abc");
    assert_eq!(got["model"], "gpt-5");
    assert_eq!(got["choices"][0]["finish_reason"], "stop");
    assert_eq!(got["choices"][0]["index"], 0);
    assert_eq!(got["usage"]["prompt_tokens"], 10);
    assert_eq!(got["usage"]["completion_tokens"], 20);
    assert_eq!(got["usage"]["total_tokens"], 30);
    assert_eq!(got["choices"][0]["message"]["content"], "<redacted len=11>");
}

#[test]
fn redact_anthropic_response_redacts_text_and_tool_input() {
    // Anthropic Messages response shape mirrors the request shape
    // for content blocks. usage + stop_reason must survive.
    let body = json!({
        "id": "msg_01",
        "model": "claude-sonnet-4-5",
        "stop_reason": "end_turn",
        "content": [
            {"type": "text", "text": "answer"},
            {"type": "tool_use", "id": "t1", "name": "calc",
             "input": {"x": 1}},
        ],
        "usage": {"input_tokens": 5, "output_tokens": 10},
    });
    let got = redact_prompts_with_flag(&body, true);
    assert_eq!(got["id"], "msg_01");
    assert_eq!(got["stop_reason"], "end_turn");
    assert_eq!(got["usage"]["input_tokens"], 5);
    assert_eq!(got["content"][0]["text"], "<redacted len=6>");
    assert_eq!(got["content"][1]["input"], json!({"redacted": true}));
    assert_eq!(got["content"][1]["name"], "calc");
}

#[test]
fn redact_image_data_long_string_is_replaced() {
    // Long base64 image data gets redacted; short MIME-like strings
    // do not.
    let long_data = "A".repeat(2000);
    let body = json!({
        "messages": [{
            "role": "user",
            "content": [
                {"type": "image", "source": {"type": "base64",
                    "media_type": "image/png", "data": long_data}},
            ],
        }],
    });
    let got = redact_prompts_with_flag(&body, true);
    let part = &got["messages"][0]["content"][0];
    assert_eq!(part["source"]["type"], "base64");
    // Short MIME string preserved (under 256 chars).
    assert_eq!(part["source"]["media_type"], "image/png");
    // Long data string redacted.
    assert!(
        part["source"]["data"]
            .as_str()
            .expect("redacted data string")
            .starts_with("<redacted len=")
    );
}

#[test]
fn redact_function_call_arguments_string_redacted() {
    // OpenAI function_call shape: arguments is a JSON-encoded string
    // carrying tool input args (often user-derived).
    let body = json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": {"name": "foo", "arguments": "{\"x\":\"secret\"}"},
                }],
            },
        }],
    });
    let got = redact_prompts_with_flag(&body, true);
    // Structural fields preserved.
    let tc = &got["choices"][0]["message"]["tool_calls"][0];
    assert_eq!(tc["id"], "call_1");
    assert_eq!(tc["type"], "function");
    assert_eq!(tc["function"]["name"], "foo");
    // arguments redacted.
    assert!(
        tc["function"]["arguments"]
            .as_str()
            .expect("redacted arguments")
            .starts_with("<redacted len=")
    );
}

#[test]
fn redact_openai_responses_function_call_output_string_form_redacted() {
    // OpenAI Responses outgoing body carries prior turns'
    // function_call_output items in `input`. The `output` field is the
    // tool result -- either a flat string (most common; codex parity)
    // or an array of typed parts. The flat-string form previously fell
    // into the generic `_` arm of the per-key sweep, which is a no-op
    // on Strings, so the tool result leaked verbatim into the trace
    // log even with ROUTECTL_LOG_REDACT_PROMPTS=1.
    let body = json!({
        "model": "gpt-5",
        "input": [
            {"type": "message", "role": "user", "content": [
                {"type": "input_text", "text": "list files"}
            ]},
            {"type": "function_call", "call_id": "call_1",
             "name": "ls", "arguments": "{\"path\":\"/etc\"}"},
            {"type": "function_call_output", "call_id": "call_1",
             "output": "passwd shadow group hosts"},
        ],
    });
    let got = redact_prompts_with_flag(&body, true);
    // Structural fields preserved.
    assert_eq!(got["model"], "gpt-5");
    assert_eq!(got["input"][2]["type"], "function_call_output");
    assert_eq!(got["input"][2]["call_id"], "call_1");
    // The tool-result string is redacted.
    assert!(
        got["input"][2]["output"]
            .as_str()
            .expect("output string redacted")
            .starts_with("<redacted len=")
    );
    // Sanity: sibling redactions still fire.
    assert!(
        got["input"][0]["content"][0]["text"]
            .as_str()
            .expect("input_text redacted")
            .starts_with("<redacted len=")
    );
    assert!(
        got["input"][1]["arguments"]
            .as_str()
            .expect("function_call.arguments redacted")
            .starts_with("<redacted len=")
    );
}

#[test]
fn redact_openai_responses_function_call_output_items_form_recurses() {
    // When the tool returned mixed content (e.g. an image + text), the
    // body becomes an array of typed input_text items. Each item's
    // inner `text` leaf must still be redacted via recursion -- the
    // new "output" arm calls redact_string_or_recurse, which recurses
    // when the value is structured rather than redacting the array
    // wholesale.
    let body = json!({
        "input": [
            {"type": "function_call_output", "call_id": "call_2",
             "output": [
                 {"type": "input_text", "text": "tool result chunk 1"},
                 {"type": "input_text", "text": "tool result chunk 2"},
             ]},
        ],
    });
    let got = redact_prompts_with_flag(&body, true);
    let output_items = got["input"][0]["output"]
        .as_array()
        .expect("output stays an array, not redacted wholesale");
    assert_eq!(output_items.len(), 2);
    assert_eq!(output_items[0]["type"], "input_text");
    assert!(
        output_items[0]["text"]
            .as_str()
            .expect("first item text redacted")
            .starts_with("<redacted len=")
    );
    assert!(
        output_items[1]["text"]
            .as_str()
            .expect("second item text redacted")
            .starts_with("<redacted len=")
    );
}

#[test]
fn redact_openai_responses_response_body_output_array_recurses() {
    // The Responses RESPONSE body's top-level `output` is always an
    // array of items. Adding `output` to the redact_string_or_recurse
    // arm must not collapse this structured array into a `<redacted>`
    // string; it must recurse so existing per-key arms (text,
    // arguments) still fire on the inner items.
    let body = json!({
        "id": "resp_abc",
        "model": "gpt-5",
        "output": [
            {"type": "message", "role": "assistant", "content": [
                {"type": "output_text", "text": "answer"}
            ]},
            {"type": "function_call", "call_id": "c1",
             "name": "f", "arguments": "{\"x\":\"secret\"}"},
        ],
        "usage": {"prompt_tokens": 5, "completion_tokens": 10, "total_tokens": 15},
    });
    let got = redact_prompts_with_flag(&body, true);
    // Structural top-level + usage intact.
    assert_eq!(got["id"], "resp_abc");
    assert_eq!(got["usage"]["total_tokens"], 15);
    // output stays an array (NOT collapsed to a redacted string).
    let output = got["output"]
        .as_array()
        .expect("output stays an array on response bodies");
    assert_eq!(output.len(), 2);
    // Inner redactions fire as before.
    assert_eq!(output[0]["content"][0]["text"], "<redacted len=6>");
    assert!(
        output[1]["arguments"]
            .as_str()
            .expect("arguments redacted")
            .starts_with("<redacted len=")
    );
}

#[test]
fn redact_custom_tool_call_input_on_request_and_response_items() {
    // A Responses `custom_tool_call` carries the model-written tool input
    // (e.g. code-mode `exec` source) as a free-form string under `input`.
    // It redacts like a function_call's `arguments`; the item's
    // structural keys stay so the trace still names the call.
    const SENTINEL: &str = "SENTINEL_CUSTOM_TOOL_INPUT";
    let item = json!({
        "type": "custom_tool_call",
        "call_id": "ctc_1",
        "name": "exec",
        "input": SENTINEL,
    });
    let cases = [
        (
            "request input[] item",
            "input",
            json!({"input": [item.clone()]}),
        ),
        (
            "response output[] item",
            "output",
            json!({"output": [item]}),
        ),
    ];
    let mut leaked = Vec::new();
    for (row, list_key, body) in cases {
        // Control: with redaction off the fixture surfaces the sentinel.
        let off = redact_prompts_with_flag(&body, false);
        assert_eq!(off[list_key][0]["input"], SENTINEL, "{row}: control");

        let on = redact_prompts_with_flag(&body, true);
        let redacted = &on[list_key][0];
        if on.to_string().contains(SENTINEL) {
            leaked.push(format!("{row}: {on}"));
            continue;
        }
        assert_eq!(
            redacted["input"],
            format!("<redacted len={}>", SENTINEL.len()),
            "{row}"
        );
        assert_eq!(redacted["type"], "custom_tool_call", "{row}");
        assert_eq!(redacted["call_id"], "ctc_1", "{row}");
        assert_eq!(redacted["name"], "exec", "{row}");
    }
    assert!(
        leaked.is_empty(),
        "custom_tool_call input leaked: {leaked:#?}"
    );
}

/// Every string a row plants under a model- or user-written key holds
/// this marker, so one substring check covers the whole row.
const TOOL_TEXT_SENTINEL: &str = "SENTINEL_TOOL_TEXT";

/// A structural member that must stay visible: (JSON pointer, value).
type KeptMember = (&'static str, serde_json::Value);

/// One wire shape whose model- or user-written fields must redact: row
/// name, body, and the structural members that must stay visible.
type RedactionRow = (&'static str, serde_json::Value, Vec<KeptMember>);

/// For each row: with redaction off the body still carries the sentinel
/// (the fixture can show a leak); with it on, no sentinel remains and
/// every structural member keeps its value. Failures are collected so one
/// run names every failing row.
fn assert_rows_redact_and_keep_structure(rows: Vec<RedactionRow>) {
    let mut failures = Vec::new();
    for (row, body, structural) in rows {
        let off = redact_prompts_with_flag(&body, false).to_string();
        assert!(off.contains(TOOL_TEXT_SENTINEL), "{row}: control");

        let on = redact_prompts_with_flag(&body, true);
        if on.to_string().contains(TOOL_TEXT_SENTINEL) {
            failures.push(format!("{row}: leaked: {on}"));
        }
        for (pointer, expected) in structural {
            if on.pointer(pointer) != Some(&expected) {
                failures.push(format!("{row}: {pointer} != {expected}: {on}"));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn redact_shell_call_actions_keep_structural_keys() {
    let s = TOOL_TEXT_SENTINEL;
    assert_rows_redact_and_keep_structure(vec![
        (
            "responses local_shell_call action",
            json!({"output": [{"type": "local_shell_call", "id": "lsc_1", "call_id": "call_1",
                "status": "completed", "action": {"type": "exec",
                "command": ["bash", "-lc", format!("cat {s}")], "timeout_ms": 1000,
                "working_directory": format!("/work/{s}"), "env": {s: s}}}]}),
            vec![
                ("/output/0/type", json!("local_shell_call")),
                ("/output/0/id", json!("lsc_1")),
                ("/output/0/call_id", json!("call_1")),
                ("/output/0/status", json!("completed")),
                ("/output/0/action/type", json!("exec")),
                ("/output/0/action/timeout_ms", json!(1000)),
            ],
        ),
        (
            "responses shell_call action commands",
            json!({"input": [{"type": "shell_call", "id": "sh_1", "call_id": "call_4",
                "status": "completed", "action": {"commands": [format!("grep {s} a.txt"), "ls"],
                "working_directory": format!("/work/{s}"), "env": {"K": s},
                "timeout_ms": 500, "max_output_length": 4096}}]}),
            vec![
                ("/input/0/type", json!("shell_call")),
                ("/input/0/id", json!("sh_1")),
                ("/input/0/call_id", json!("call_4")),
                ("/input/0/status", json!("completed")),
                ("/input/0/action/timeout_ms", json!(500)),
                ("/input/0/action/max_output_length", json!(4096)),
            ],
        ),
    ]);
}

#[test]
fn redact_web_search_call_action_text_keeps_action_type() {
    let s = TOOL_TEXT_SENTINEL;
    assert_rows_redact_and_keep_structure(vec![
        (
            "responses web_search_call search",
            json!({"output": [{"type": "web_search_call", "id": "ws_1", "status": "completed",
                "action": {"type": "search", "query": s, "queries": [s]}}]}),
            vec![
                ("/output/0/type", json!("web_search_call")),
                ("/output/0/id", json!("ws_1")),
                ("/output/0/status", json!("completed")),
                ("/output/0/action/type", json!("search")),
            ],
        ),
        (
            "responses web_search_call sources",
            json!({"output": [{"type": "web_search_call", "id": "ws_4", "status": "completed",
                "action": {"type": "search", "query": "q", "sources": [
                    {"type": "url", "url": format!("https://example.com/?q={s}"), "title": s}]}}]}),
            vec![
                ("/output/0/id", json!("ws_4")),
                ("/output/0/action/type", json!("search")),
            ],
        ),
        (
            "responses web_search_call made from a Claude search",
            json!({"output": [{"type": "web_search_call", "id": "ws_routectl_1_srvtoolu_1",
                "status": "completed", "action": {"type": "search", "query": s, "queries": [s],
                    "sources": [{"type": "url", "url": format!("https://example.com/{s}")}]}}]}),
            vec![
                ("/output/0/id", json!("ws_routectl_1_srvtoolu_1")),
                ("/output/0/status", json!("completed")),
                ("/output/0/action/type", json!("search")),
            ],
        ),
        (
            "responses web_search_call open_page",
            json!({"input": [{"type": "web_search_call", "id": "ws_2", "status": "completed",
                "action": {"type": "open_page", "url": format!("https://example.com/?q={s}")}}]}),
            vec![
                ("/input/0/id", json!("ws_2")),
                ("/input/0/action/type", json!("open_page")),
            ],
        ),
        (
            "responses web_search_call find_in_page",
            json!({"output": [{"type": "web_search_call", "id": "ws_3", "status": "completed",
                "action": {"type": "find_in_page", "url": format!("https://example.com/{s}"),
                "pattern": s}}]}),
            vec![
                ("/output/0/id", json!("ws_3")),
                ("/output/0/action/type", json!("find_in_page")),
            ],
        ),
    ]);
}

#[test]
fn redact_image_generation_call_prompt_and_result() {
    let s = TOOL_TEXT_SENTINEL;
    assert_rows_redact_and_keep_structure(vec![(
        "responses image_generation_call",
        json!({"output": [{"type": "image_generation_call", "id": "ig_1", "status": "completed",
            "revised_prompt": s, "result": format!("{s}QUJDRA==")}]}),
        vec![
            ("/output/0/type", json!("image_generation_call")),
            ("/output/0/id", json!("ig_1")),
            ("/output/0/status", json!("completed")),
        ],
    )]);
}

#[test]
fn redact_apply_patch_call_operation_diff_and_path() {
    let s = TOOL_TEXT_SENTINEL;
    assert_rows_redact_and_keep_structure(vec![(
        "responses apply_patch_call operation",
        json!({"output": [{"type": "apply_patch_call", "id": "ap_1", "call_id": "call_5",
            "status": "completed", "operation": {"type": "update_file",
            "path": format!("src/{s}.rs"), "diff": format!("@@ -1 +1 @@\n-a\n+{s}\n")}}]}),
        vec![
            ("/output/0/type", json!("apply_patch_call")),
            ("/output/0/id", json!("ap_1")),
            ("/output/0/call_id", json!("call_5")),
            ("/output/0/status", json!("completed")),
            ("/output/0/operation/type", json!("update_file")),
        ],
    )]);
}

#[test]
fn redact_code_interpreter_call_code_and_logs() {
    let s = TOOL_TEXT_SENTINEL;
    assert_rows_redact_and_keep_structure(vec![(
        "responses code_interpreter_call",
        json!({"output": [{"type": "code_interpreter_call", "id": "ci_1", "status": "completed",
            "container_id": "cntr_1", "code": format!("print('{s}')"), "outputs": [
                {"type": "logs", "logs": s},
                {"type": "image", "url": "https://example.com/plot.png"}]}]}),
        vec![
            ("/output/0/type", json!("code_interpreter_call")),
            ("/output/0/id", json!("ci_1")),
            ("/output/0/status", json!("completed")),
            ("/output/0/container_id", json!("cntr_1")),
            ("/output/0/outputs/0/type", json!("logs")),
            ("/output/0/outputs/1/type", json!("image")),
            (
                "/output/0/outputs/1/url",
                json!("https://example.com/plot.png"),
            ),
        ],
    )]);
}

#[test]
fn redact_file_search_call_queries() {
    let s = TOOL_TEXT_SENTINEL;
    assert_rows_redact_and_keep_structure(vec![(
        "responses file_search_call",
        json!({"output": [{"type": "file_search_call", "id": "fs_1", "status": "completed",
            "queries": [s, format!("{s} again")], "results": null}]}),
        vec![
            ("/output/0/type", json!("file_search_call")),
            ("/output/0/id", json!("fs_1")),
            ("/output/0/status", json!("completed")),
        ],
    )]);
}

#[test]
fn redact_computer_call_action_keeps_action_type() {
    let s = TOOL_TEXT_SENTINEL;
    assert_rows_redact_and_keep_structure(vec![
        (
            "responses computer_call keypress",
            json!({"output": [{"type": "computer_call", "id": "cu_1", "call_id": "call_6",
                "status": "completed", "pending_safety_checks": [],
                "action": {"type": "keypress", "keys": ["CTRL", s]}}]}),
            vec![
                ("/output/0/type", json!("computer_call")),
                ("/output/0/id", json!("cu_1")),
                ("/output/0/call_id", json!("call_6")),
                ("/output/0/status", json!("completed")),
                ("/output/0/action/type", json!("keypress")),
            ],
        ),
        (
            "responses computer_call type",
            json!({"input": [{"type": "computer_call", "id": "cu_2", "call_id": "call_7",
                "status": "completed", "action": {"type": "type", "text": s}}]}),
            vec![
                ("/input/0/call_id", json!("call_7")),
                ("/input/0/action/type", json!("type")),
            ],
        ),
        (
            "responses computer_call batched actions",
            json!({"output": [{"type": "computer_call", "id": "cu_3", "call_id": "call_8",
                "status": "completed", "actions": [
                    {"type": "type", "text": s},
                    {"type": "keypress", "keys": [s]}]}]}),
            vec![
                ("/output/0/call_id", json!("call_8")),
                ("/output/0/actions/0/type", json!("type")),
                ("/output/0/actions/1/type", json!("keypress")),
            ],
        ),
    ]);
}

#[test]
fn redact_mcp_item_error_and_approval_reason() {
    let s = TOOL_TEXT_SENTINEL;
    assert_rows_redact_and_keep_structure(vec![
        (
            "responses mcp_call error",
            json!({"output": [{"type": "mcp_call", "id": "mcp_1", "server_label": "docs",
                "name": "search", "arguments": "{}", "output": null,
                "error": format!("tool failed on {s}")}]}),
            vec![
                ("/output/0/type", json!("mcp_call")),
                ("/output/0/id", json!("mcp_1")),
                ("/output/0/server_label", json!("docs")),
                ("/output/0/name", json!("search")),
            ],
        ),
        (
            "responses mcp_approval_response reason",
            json!({"input": [{"type": "mcp_approval_response", "id": "mcpr_1",
                "approval_request_id": "mcpa_1", "approve": false, "reason": s}]}),
            vec![
                ("/input/0/type", json!("mcp_approval_response")),
                ("/input/0/approval_request_id", json!("mcpa_1")),
                ("/input/0/approve", json!(false)),
            ],
        ),
    ]);
}

#[test]
fn redact_responses_prompt_template_variables_whole() {
    let s = TOOL_TEXT_SENTINEL;
    assert_rows_redact_and_keep_structure(vec![(
        "responses prompt.variables",
        json!({"model": "gpt-5", "prompt": {"id": "pmpt_1", "version": "2",
            "variables": {"customer": s, s: {"type": "input_text", "text": s}}}}),
        vec![
            ("/model", json!("gpt-5")),
            ("/prompt/id", json!("pmpt_1")),
            ("/prompt/version", json!("2")),
            ("/prompt/variables", json!({"redacted": true})),
        ],
    )]);
}

#[test]
fn redact_responses_bare_string_input() {
    let s = TOOL_TEXT_SENTINEL;
    assert_rows_redact_and_keep_structure(vec![(
        "responses top-level string input",
        json!({"model": "gpt-5", "input": format!("hello {s}"), "stream": true}),
        vec![
            ("/model", json!("gpt-5")),
            ("/stream", json!(true)),
            ("/input", json!(format!("<redacted len={}>", s.len() + 6))),
        ],
    )]);
}

#[test]
fn redact_object_tool_arguments_collapse() {
    let s = TOOL_TEXT_SENTINEL;
    assert_rows_redact_and_keep_structure(vec![
        (
            "responses tool_search_call object arguments",
            json!({"input": [{"type": "tool_search_call", "call_id": "call_2", "status": "completed",
                "execution": "client", "arguments": {"query": s, "limit": 5}}]}),
            vec![
                ("/input/0/type", json!("tool_search_call")),
                ("/input/0/call_id", json!("call_2")),
                ("/input/0/execution", json!("client")),
            ],
        ),
        (
            "chat tool_calls object function.arguments",
            json!({"messages": [{"role": "assistant", "content": null, "tool_calls": [
                {"id": "call_3", "type": "function", "function": {"name": "lookup",
                 "arguments": {"city": s, "nested": {"note": s}}}}]}]}),
            vec![
                ("/messages/0/tool_calls/0/id", json!("call_3")),
                ("/messages/0/tool_calls/0/function/name", json!("lookup")),
            ],
        ),
    ]);
}

#[test]
fn redact_custom_tool_call_object_input_collapses() {
    let s = TOOL_TEXT_SENTINEL;
    assert_rows_redact_and_keep_structure(vec![(
        "responses custom_tool_call object input",
        json!({"input": [{"type": "custom_tool_call", "call_id": "ctc_2", "name": "exec",
            "input": {"code": s}}]}),
        vec![
            ("/input/0/type", json!("custom_tool_call")),
            ("/input/0/call_id", json!("ctc_2")),
            ("/input/0/name", json!("exec")),
            ("/input/0/input", json!({"redacted": true})),
        ],
    )]);
}

#[test]
fn redact_chat_custom_tool_call_input() {
    let s = TOOL_TEXT_SENTINEL;
    assert_rows_redact_and_keep_structure(vec![
        (
            "chat response custom.input string",
            json!({"choices": [{"index": 0, "message": {"role": "assistant", "content": null,
                "tool_calls": [{"id": "call_9", "type": "custom",
                "custom": {"name": "exec", "input": s}}]}}]}),
            vec![
                ("/choices/0/message/role", json!("assistant")),
                ("/choices/0/message/tool_calls/0/id", json!("call_9")),
                ("/choices/0/message/tool_calls/0/type", json!("custom")),
                ("/choices/0/message/tool_calls/0/custom/name", json!("exec")),
                (
                    "/choices/0/message/tool_calls/0/custom/input",
                    json!(format!("<redacted len={}>", s.len())),
                ),
            ],
        ),
        (
            "chat history custom.input object",
            json!({"messages": [{"role": "assistant", "content": null,
                "tool_calls": [{"id": "call_10", "type": "custom",
                "custom": {"name": "exec", "input": {"code": s}}}]}]}),
            vec![
                ("/messages/0/tool_calls/0/id", json!("call_10")),
                ("/messages/0/tool_calls/0/custom/name", json!("exec")),
                (
                    "/messages/0/tool_calls/0/custom/input",
                    json!({"redacted": true}),
                ),
            ],
        ),
    ]);
}

#[test]
fn redact_anthropic_server_and_mcp_tool_use_input() {
    let s = TOOL_TEXT_SENTINEL;
    assert_rows_redact_and_keep_structure(vec![
        (
            "anthropic server_tool_use input",
            json!({"messages": [{"role": "assistant", "content": [{"type": "server_tool_use",
                "id": "srvtoolu_1", "name": "web_search", "input": {"query": s}}]}]}),
            vec![
                ("/messages/0/content/0/type", json!("server_tool_use")),
                ("/messages/0/content/0/id", json!("srvtoolu_1")),
                ("/messages/0/content/0/name", json!("web_search")),
            ],
        ),
        (
            "anthropic mcp_tool_use input",
            json!({"content": [{"type": "mcp_tool_use", "id": "mcptoolu_1", "name": "search",
                "server_name": "docs", "input": {"q": s}}]}),
            vec![
                ("/content/0/type", json!("mcp_tool_use")),
                ("/content/0/id", json!("mcptoolu_1")),
                ("/content/0/name", json!("search")),
                ("/content/0/server_name", json!("docs")),
            ],
        ),
    ]);
}

#[test]
fn redact_text_leaf_keys_output_and_reasoning() {
    let s = TOOL_TEXT_SENTINEL;
    assert_rows_redact_and_keep_structure(vec![
        (
            "anthropic code_execution_tool_result",
            json!({"content": [{"type": "code_execution_tool_result", "tool_use_id": "srvtoolu_2",
                "content": {"type": "code_execution_result", "stdout": s, "stderr": s,
                "return_code": 0, "content": []}}]}),
            vec![
                ("/content/0/tool_use_id", json!("srvtoolu_2")),
                ("/content/0/content/type", json!("code_execution_result")),
                ("/content/0/content/return_code", json!(0)),
            ],
        ),
        (
            "anthropic bash_code_execution_tool_result",
            json!({"content": [{"type": "bash_code_execution_tool_result", "tool_use_id": "srvtoolu_3",
                "content": {"type": "bash_code_execution_result", "stdout": s, "stderr": s,
                "return_code": 1, "content": []}}]}),
            vec![
                ("/content/0/tool_use_id", json!("srvtoolu_3")),
                (
                    "/content/0/content/type",
                    json!("bash_code_execution_result"),
                ),
                ("/content/0/content/return_code", json!(1)),
            ],
        ),
        (
            "chat choices[].message reasoning_content",
            json!({"id": "chatcmpl-1", "choices": [{"index": 0, "finish_reason": "stop",
                "message": {"role": "assistant", "content": "a", "reasoning_content": s}}]}),
            vec![
                ("/id", json!("chatcmpl-1")),
                ("/choices/0/finish_reason", json!("stop")),
                ("/choices/0/message/role", json!("assistant")),
                (
                    "/choices/0/message/reasoning_content",
                    json!(format!("<redacted len={}>", s.len())),
                ),
            ],
        ),
        (
            "chat assembled stream document reasoning_content",
            json!({"id": "chatcmpl-ds-sse-001", "model": "deepseek-reasoner", "choices": [{
                "index": 0, "message": {"role": "assistant", "reasoning_content": s,
                "content": "The answer."}, "finish_reason": "stop"}]}),
            vec![
                ("/model", json!("deepseek-reasoner")),
                ("/choices/0/message/role", json!("assistant")),
            ],
        ),
        (
            "chat assistant history reasoning_content",
            json!({"model": "deepseek-reasoner", "messages": [
                {"role": "user", "content": "q"},
                {"role": "assistant", "content": "a", "reasoning_content": s}]}),
            vec![
                ("/model", json!("deepseek-reasoner")),
                ("/messages/1/role", json!("assistant")),
            ],
        ),
    ]);
}

#[test]
fn redact_reasoning_summary_detail_summary() {
    let s = TOOL_TEXT_SENTINEL;
    assert_rows_redact_and_keep_structure(vec![
        (
            "chat choices[].message reasoning_details summary",
            json!({"choices": [{"index": 0, "message": {"role": "assistant", "content": "a",
                "reasoning_details": [{"type": "reasoning.summary", "summary": s,
                "format": "openai-responses-v1", "index": 0}]}}]}),
            vec![
                (
                    "/choices/0/message/reasoning_details/0/type",
                    json!("reasoning.summary"),
                ),
                (
                    "/choices/0/message/reasoning_details/0/format",
                    json!("openai-responses-v1"),
                ),
                ("/choices/0/message/reasoning_details/0/index", json!(0)),
            ],
        ),
        (
            "chat assistant history reasoning_details summary",
            json!({"messages": [{"role": "assistant", "content": "a",
                "reasoning_details": [{"type": "reasoning.summary", "summary": s, "index": 1}]}]}),
            vec![
                (
                    "/messages/0/reasoning_details/0/type",
                    json!("reasoning.summary"),
                ),
                ("/messages/0/reasoning_details/0/index", json!(1)),
            ],
        ),
    ]);
}

#[test]
fn redact_source_and_document_titles() {
    let s = TOOL_TEXT_SENTINEL;
    assert_rows_redact_and_keep_structure(vec![
        (
            "anthropic web_search_result title",
            json!({"content": [{"type": "web_search_tool_result", "tool_use_id": "srvtoolu_4",
                "content": [{"type": "web_search_result", "title": s,
                "url": "https://example.com/page", "encrypted_content": "e", "page_age": "1d"}]}]}),
            vec![
                ("/content/0/tool_use_id", json!("srvtoolu_4")),
                ("/content/0/content/0/type", json!("web_search_result")),
                ("/content/0/content/0/url", json!("<redacted len=24>")),
            ],
        ),
        (
            "anthropic search_result title",
            json!({"messages": [{"role": "user", "content": [{"type": "search_result",
                "source": "https://example.com/kb", "title": s, "content": []}]}]}),
            vec![
                ("/messages/0/content/0/type", json!("search_result")),
                (
                    "/messages/0/content/0/source",
                    json!("https://example.com/kb"),
                ),
            ],
        ),
        (
            "anthropic web_search_result context",
            json!({"content": [{"type": "web_search_tool_result", "tool_use_id": "srvtoolu_5",
                "content": [{"type": "web_search_result", "title": "t",
                "url": "https://example.com/page", "context": format!("about {s}")}]}]}),
            vec![
                ("/content/0/tool_use_id", json!("srvtoolu_5")),
                ("/content/0/content/0/type", json!("web_search_result")),
            ],
        ),
        (
            "anthropic search_result context",
            json!({"messages": [{"role": "user", "content": [{"type": "search_result",
                "source": "https://example.com/kb", "title": "t",
                "context": format!("about {s}"), "content": []}]}]}),
            vec![("/messages/0/content/0/type", json!("search_result"))],
        ),
        (
            "anthropic document context",
            json!({"messages": [{"role": "user", "content": [{"type": "document",
                "source": {"type": "url", "url": "https://example.com/a.pdf"},
                "context": format!("about {s}")}]}]}),
            vec![
                ("/messages/0/content/0/type", json!("document")),
                ("/messages/0/content/0/source/type", json!("url")),
            ],
        ),
        (
            "document named by its member",
            json!({"messages": [{"role": "user", "content": [{"document": {"format": "pdf",
                "name": s, "context": s, "source": {"bytes": s}}}]}]}),
            vec![
                ("/messages/0/role", json!("user")),
                ("/messages/0/content/0/document/format", json!("pdf")),
            ],
        ),
        (
            "document in a tool result, named by its member",
            json!({"messages": [{"role": "user", "content": [{"toolResult": {"toolUseId": "t1",
                "status": "success", "content": [{"document": {"format": "txt", "name": s,
                "source": {"text": s}}}]}}]}]}),
            vec![
                ("/messages/0/content/0/toolResult/toolUseId", json!("t1")),
                ("/messages/0/content/0/toolResult/status", json!("success")),
                (
                    "/messages/0/content/0/toolResult/content/0/document/format",
                    json!("txt"),
                ),
            ],
        ),
        (
            "search result named by its member",
            json!({"messages": [{"role": "user", "content": [{"search_result": {
                "source": "https://example.com/kb", "title": s, "content": [{"text": s}]}}]}]}),
            vec![(
                "/messages/0/content/0/search_result/source",
                json!("https://example.com/kb"),
            )],
        ),
        (
            "search result named by its member, camel case",
            json!({"messages": [{"role": "user", "content": [{"searchResult": {
                "source": "https://example.com/kb", "title": s, "content": [{"text": s}]}}]}]}),
            vec![(
                "/messages/0/content/0/searchResult/source",
                json!("https://example.com/kb"),
            )],
        ),
        (
            "search result typed in camel case",
            json!({"messages": [{"role": "user", "content": [{"type": "searchResult",
                "source": "https://example.com/kb", "title": s, "content": []}]}]}),
            vec![
                ("/messages/0/content/0/type", json!("searchResult")),
                (
                    "/messages/0/content/0/source",
                    json!("https://example.com/kb"),
                ),
            ],
        ),
        (
            "tool call typed in camel case",
            json!({"content": [{"type": "toolUse", "id": "t1", "name": "lookup",
                "input": {"q": s}}]}),
            vec![
                ("/content/0/type", json!("toolUse")),
                ("/content/0/id", json!("t1")),
                ("/content/0/name", json!("lookup")),
            ],
        ),
        (
            "found page named by its member",
            json!({"content": [{"webSearchResult": {"title": s, "url": s, "rank": 1}}]}),
            vec![("/content/0/webSearchResult/rank", json!(1))],
        ),
        (
            "short image bytes",
            json!({"messages": [{"role": "user", "content": [{"image": {"format": "png",
                "source": {"bytes": s}}}]}]}),
            vec![("/messages/0/content/0/image/format", json!("png"))],
        ),
    ]);
}

/// A list or an object in place of a block's text is hidden whole; a value
/// that can hold no text stays.
#[test]
fn redact_the_text_of_a_block_given_in_another_form() {
    let s = TOOL_TEXT_SENTINEL;
    let hidden = json!({"redacted": true});
    let values = [
        (json!([s]), hidden.clone()),
        (json!({"a": s}), hidden.clone()),
        (json!({ s: 1 }), hidden),
        (json!("a"), json!("<redacted len=1>")),
        (json!(null), json!(null)),
        (json!(7), json!(7)),
        (json!(true), json!(true)),
    ];
    for (kind, member) in [
        ("document", "name"),
        ("document", "title"),
        ("document", "context"),
        ("search_result", "title"),
        ("web_search_result", "url"),
        ("web_fetch_result", "url"),
        ("file", "filename"),
        ("file", "file_data"),
        ("input_file", "filename"),
        ("input_file", "file_data"),
        ("document_url", "document_name"),
        ("inline_data", "displayName"),
        ("inline_data", "display_name"),
        ("file_data", "displayName"),
        ("file_data", "display_name"),
        ("resource", "blob"),
    ] {
        for (value, expected) in &values {
            let typed = json!({"type": kind, "format": "pdf", member: value});
            let named = json!({ kind: {"format": "pdf", member: value} });

            let got = redact_prompts_with_flag(&json!([typed, named]), true);

            assert_eq!(
                got,
                json!([{"type": kind, "format": "pdf", member: expected},
                    { kind: {"format": "pdf", member: expected} }]),
                "{kind} {member}: {value}"
            );
        }
    }
    for (value, expected) in &values {
        let body = json!({"image": {"format": "png", "source": {"bytes": value}}});

        let got = redact_prompts_with_flag(&body, true);

        assert_eq!(
            got,
            json!({"image": {"format": "png", "source": {"bytes": expected}}}),
            "{value}"
        );
    }
}

/// The name of a file, and the attributes a client gave it, wherever a block or
/// an item holds them. What says which file it is and of which form stays.
#[test]
fn redact_file_names_and_keep_ids_and_formats() {
    let s = TOOL_TEXT_SENTINEL;
    let marker = json!(format!("<redacted len={}>", s.len()));
    let hidden = json!({"redacted": true});
    assert_rows_redact_and_keep_structure(vec![
        (
            "chat file",
            json!({"messages": [{"role": "user", "content": [{"type": "file", "file": {
                "filename": s, "file_id": "file_1", "format": "application/pdf"}}]}]}),
            vec![
                ("/messages/0/content/0/type", json!("file")),
                ("/messages/0/content/0/file/filename", marker.clone()),
                ("/messages/0/content/0/file/file_id", json!("file_1")),
                (
                    "/messages/0/content/0/file/format",
                    json!("application/pdf"),
                ),
            ],
        ),
        (
            "responses file",
            json!({"input": [{"type": "message", "role": "user", "content": [{
                "type": "input_file", "filename": s, "file_id": "file_1", "detail": "high"}]}]}),
            vec![
                ("/input/0/content/0/type", json!("input_file")),
                ("/input/0/content/0/filename", marker.clone()),
                ("/input/0/content/0/file_id", json!("file_1")),
                ("/input/0/content/0/detail", json!("high")),
            ],
        ),
        (
            "responses file in a tool output",
            json!({"input": [{"type": "function_call_output", "call_id": "call_1", "output": [
                {"type": "input_file", "filename": s, "file_id": "file_1"}]}]}),
            vec![
                ("/input/0/call_id", json!("call_1")),
                ("/input/0/output/0/filename", marker.clone()),
                ("/input/0/output/0/file_id", json!("file_1")),
            ],
        ),
        (
            "document given by its address",
            json!({"messages": [{"role": "user", "content": [{"type": "document_url",
                "document_url": "https://example.com/a.pdf", "document_name": s}]}]}),
            vec![
                ("/messages/0/content/0/document_name", marker.clone()),
                (
                    "/messages/0/content/0/document_url",
                    json!("https://example.com/a.pdf"),
                ),
            ],
        ),
        (
            "files a gemini reply holds",
            json!({"candidates": [{"content": {"role": "model", "parts": [
                {"inlineData": {"mimeType": "image/png", "displayName": s}},
                {"fileData": {"mimeType": "text/csv", "displayName": s}}]}}]}),
            vec![
                (
                    "/candidates/0/content/parts/0/inlineData",
                    json!({"mimeType": "image/png", "displayName": marker}),
                ),
                (
                    "/candidates/0/content/parts/1/fileData",
                    json!({"mimeType": "text/csv", "displayName": marker}),
                ),
            ],
        ),
        (
            "files a search found",
            json!({"output": [{"type": "file_search_call", "id": "fs_1", "status": "completed",
                "queries": [], "results": [
                    {"file_id": "file_1", "filename": s, "score": 0.5, "text": s,
                        "attributes": {s: 1}},
                    {"file_id": "file_2", "filename": [s], "attributes": null}]}]}),
            vec![
                ("/output/0/id", json!("fs_1")),
                (
                    "/output/0/results",
                    json!([
                        {"file_id": "file_1", "filename": marker, "score": 0.5, "text": marker,
                            "attributes": hidden},
                        {"file_id": "file_2", "filename": hidden, "attributes": null}]),
                ),
            ],
        ),
    ]);
}

/// For each row, the body sent and what is left of it with redaction on. With
/// redaction off it is shown as sent.
fn assert_shown_with_redaction_on(rows: Vec<(&str, serde_json::Value, serde_json::Value)>) {
    let mut wrong = Vec::new();
    for (row, sent, shown) in rows {
        assert_eq!(redact_prompts_with_flag(&sent, false), sent, "{row}: off");
        let got = redact_prompts_with_flag(&sent, true);
        if got != shown {
            wrong.push(format!("{row}: {got}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The files a search found are hidden in whatever form the item lists them.
#[test]
fn redact_the_files_a_search_found_given_in_another_form() {
    let found = json!({"file_id": "file_1", "filename": "a.txt", "score": 0.5, "text": "abc",
        "attributes": {"k": "v"}});
    let left = json!({"file_id": "file_1", "filename": "<redacted len=5>", "score": 0.5,
        "text": "<redacted len=3>", "attributes": {"redacted": true}});
    let item = |results: &serde_json::Value| {
        json!({"output": [{"type": "file_search_call", "id": "fs_1", "status": "completed",
            "results": results}]})
    };
    let rows = [
        ("one object", found.clone(), left.clone()),
        ("nested list", json!([[found, 7]]), json!([[left, 7]])),
        ("string", json!("a.txt"), json!("<redacted len=5>")),
        (
            "list of strings",
            json!(["a.txt"]),
            json!(["<redacted len=5>"]),
        ),
        ("no results", json!(null), json!(null)),
    ];
    assert_shown_with_redaction_on(
        rows.iter()
            .map(|(row, sent, shown)| (*row, item(sent), item(shown)))
            .collect(),
    );
}

/// A bare string in place of a file cannot be told from its name, so it goes;
/// an id under its own key stays.
#[test]
fn redact_the_file_of_a_block_given_in_another_form() {
    let block = |file: &serde_json::Value| {
        json!({"messages": [{"role": "user", "content": [
            {"type": "file", "id": "b_1", "file": file}]}]})
    };
    let file = json!({"file_id": "file_1", "filename": "a.txt", "file_data": "QUJD",
        "format": "text/plain"});
    let left = json!({"file_id": "file_1", "filename": "<redacted len=5>",
        "file_data": "<redacted len=4>", "format": "text/plain"});
    let rows = [
        ("string", json!("a.txt"), json!("<redacted len=5>")),
        (
            "list",
            json!(["a.txt", file, 7]),
            json!(["<redacted len=5>", left, 7]),
        ),
        (
            "nested list",
            json!([["a.txt", file]]),
            json!([["<redacted len=5>", left]]),
        ),
        ("no file", json!(null), json!(null)),
    ];
    assert_shown_with_redaction_on(
        rows.iter()
            .map(|(row, sent, shown)| (*row, block(sent), block(shown)))
            .collect(),
    );
}

#[test]
fn redact_the_blob_of_an_embedded_resource() {
    let result = |blob: &str| {
        json!({"messages": [{"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "toolu_1", "content": [
                {"type": "resource", "resource": {"uri": "file:///docs/a.pdf",
                    "mimeType": "application/pdf", "blob": blob}}]}]}]})
    };
    assert_shown_with_redaction_on(vec![(
        "resource in a tool result",
        result("QUJD"),
        result("<redacted len=4>"),
    )]);
}

/// The texts a client asks a reply to stop at, the one a reply stopped at, and
/// the client's id for its user. The reason a reply ended stays.
#[test]
fn redact_stop_sequences_and_the_safety_identifier() {
    assert_shown_with_redaction_on(vec![
        (
            "chat request, one stop",
            json!({"model": "m", "temperature": 0.5, "stop": "END", "safety_identifier": "user-7"}),
            json!({"model": "m", "temperature": 0.5, "stop": "<redacted len=3>",
                "safety_identifier": "<redacted len=6>"}),
        ),
        (
            "chat request, listed stops",
            json!({"max_tokens": 9, "stop": ["END", "a", 7]}),
            json!({"max_tokens": 9, "stop": ["<redacted len=3>", "<redacted len=1>", 7]}),
        ),
        (
            "a stop that is an object",
            json!({"max_tokens": 9, "stop": {"END": 1}, "safety_identifier": ["user-7"]}),
            json!({"max_tokens": 9, "stop": {"redacted": true},
                "safety_identifier": ["<redacted len=6>"]}),
        ),
        (
            "no stop",
            json!({"stop": null, "stop_sequence": null, "safety_identifier": null}),
            json!({"stop": null, "stop_sequence": null, "safety_identifier": null}),
        ),
        (
            "messages request",
            json!({"max_tokens": 9, "stop_sequences": ["END"]}),
            json!({"max_tokens": 9, "stop_sequences": ["<redacted len=3>"]}),
        ),
        (
            "converse request",
            json!({"inferenceConfig": {"maxTokens": 9, "stopSequences": ["END"]}}),
            json!({"inferenceConfig": {"maxTokens": 9, "stopSequences": ["<redacted len=3>"]}}),
        ),
        (
            "messages reply",
            json!({"id": "msg_1", "stop_reason": "stop_sequence", "stop_sequence": "END"}),
            json!({"id": "msg_1", "stop_reason": "stop_sequence",
                "stop_sequence": "<redacted len=3>"}),
        ),
        (
            "stream event",
            json!({"type": "message_delta", "delta": {"stop_reason": "stop_sequence",
                "stop_sequence": "END"}, "usage": {"output_tokens": 3}}),
            json!({"type": "message_delta", "delta": {"stop_reason": "stop_sequence",
                "stop_sequence": "<redacted len=3>"}, "usage": {"output_tokens": 3}}),
        ),
        (
            "chat reply",
            json!({"choices": [{"index": 0, "finish_reason": "stop"}]}),
            json!({"choices": [{"index": 0, "finish_reason": "stop"}]}),
        ),
    ]);
}

/// A name of a file is hidden for the block it stands in, not for its key: a
/// tool, its parameters and a tool's structured result keep theirs.
#[test]
fn redact_leaves_file_name_members_of_no_file_block_visible() {
    let text = json!({"type": "string", "description": "d"});
    let block = json!({"type": "object", "properties": {"filename": text, "file_data": text}});
    let schema = json!({"type": "object", "required": ["filename"], "properties": {
        "filename": text, "document_name": text, "displayName": text, "display_name": text,
        "file": block, "input_file": block, "inlineData": block, "file_data": block,
        "file_search_call": {"type": "object", "properties": {"results": text}}}});
    for body in [
        json!({"tools": [{"name": "file", "input_schema": schema}]}),
        json!({"tools": [{"type": "function", "name": "input_file", "parameters": schema}]}),
        json!({"tools": [{"type": "function",
            "function": {"name": "file", "parameters": schema}}]}),
        json!({"input": [{"type": "function_call_output", "call_id": "call_1",
            "output": {"filename": "a.txt"}}]}),
        json!({"results": [{"filename": "a.txt", "attributes": {"k": "v"}}]}),
        json!({"results": {"filename": "a.txt", "attributes": {"k": "v"}}}),
        json!({"file": "a.txt"}),
        json!({"file": ["a.txt"]}),
        json!({"tools": [{"name": "f", "input_schema": {"type": "object",
            "properties": {"file": text, "resource": {"type": "object",
                "properties": {"blob": text, "uri": text}}}}}]}),
    ] {
        assert_eq!(redact_prompts_with_flag(&body, true), body);
    }
}

/// A tool's parameter may have the name of a block; its schema stays.
#[test]
fn redact_leaves_a_tool_schema_naming_a_block_visible() {
    let named = json!({"type": "object", "title": "t", "context": "c", "name": "n"});
    let body = json!({"tools": [{"name": "attach", "input_schema": {"type": "object",
        "properties": {"document": named, "search_result": named, "searchResult": named}}}]});

    assert_eq!(redact_prompts_with_flag(&body, true), body);
}

/// The address of a page a search found, wherever a traced body or one event
/// of a stream holds it. What says which search and which block stays.
#[test]
fn redact_the_address_of_a_page_a_search_found() {
    let s = TOOL_TEXT_SENTINEL;
    let page = format!("https://example.com/?q={s}");
    let own_id = "srvtoolu_routectl_1_ws_1";
    let converted = json!({"type": "web_search_tool_result", "tool_use_id": own_id,
        "content": [{"type": "web_search_result", "url": page, "title": "t"}]});
    let claude_citation = json!({"type": "web_search_result_location", "url": page,
        "title": "t", "cited_text": "c", "encrypted_index": "e"});
    let openai_citation = json!({"type": "url_citation", "url": page, "title": "t",
        "start_index": 0, "end_index": 1});
    let collapsed = json!({"redacted": true});
    assert_rows_redact_and_keep_structure(vec![
        (
            "converted result, whole",
            json!({"content": [converted]}),
            vec![
                ("/content/0/type", json!("web_search_tool_result")),
                ("/content/0/tool_use_id", json!(own_id)),
                ("/content/0/content/0/type", json!("web_search_result")),
                (
                    "/content/0/content/0/url",
                    json!(format!("<redacted len={}>", page.len())),
                ),
            ],
        ),
        (
            "converted result, stream event",
            json!({"type": "content_block_start", "index": 1, "content_block": converted}),
            vec![
                ("/index", json!(1)),
                ("/content_block/tool_use_id", json!(own_id)),
                ("/content_block/content/0/type", json!("web_search_result")),
            ],
        ),
        (
            "converted result, sent back as history",
            json!({"messages": [{"role": "assistant", "content": [converted]}]}),
            vec![("/messages/0/content/0/tool_use_id", json!(own_id))],
        ),
        (
            "claude citation, whole",
            json!({"content": [{"type": "text", "text": "a", "citations": [claude_citation]}]}),
            vec![("/content/0/citations", collapsed.clone())],
        ),
        (
            "claude citation, stream event",
            json!({"type": "content_block_delta", "index": 2,
                "delta": {"type": "citations_delta", "citation": claude_citation}}),
            vec![
                ("/delta/type", json!("citations_delta")),
                ("/delta/citation/type", json!("web_search_result_location")),
            ],
        ),
        (
            "openai citation, whole",
            json!({"output": [{"type": "message", "id": "msg_1", "content": [
                {"type": "output_text", "text": "a", "annotations": [openai_citation]}]}]}),
            vec![
                ("/output/0/id", json!("msg_1")),
                ("/output/0/content/0/annotations", collapsed.clone()),
            ],
        ),
        (
            "openai citation, stream event",
            json!({"type": "response.output_text.annotation.added", "output_index": 1,
                "item_id": "msg_1", "annotation": openai_citation}),
            vec![
                ("/item_id", json!("msg_1")),
                ("/annotation/type", json!("url_citation")),
                ("/annotation/start_index", json!(0)),
                ("/annotation/end_index", json!(1)),
            ],
        ),
        (
            "openai citation of a Claude reply, stream event",
            json!({"type": "response.output_text.annotation.added", "output_index": 1,
                "content_index": 0, "annotation_index": 2, "sequence_number": 7,
                "annotation": {"type": "url_citation", "url": page, "title": page,
                    "start_index": 6, "end_index": 10}}),
            vec![
                ("/content_index", json!(0)),
                ("/annotation_index", json!(2)),
                ("/annotation/type", json!("url_citation")),
                ("/annotation/start_index", json!(6)),
                ("/annotation/end_index", json!(10)),
            ],
        ),
        (
            "openai search results",
            json!({"output": [{"type": "web_search_call", "id": "ws_1", "status": "completed",
                "action": {"type": "search"}, "results": [
                    {"type": "text_result", "ref_id": "r1", "url": page, "title": "t"}]}]}),
            vec![
                ("/output/0/id", json!("ws_1")),
                ("/output/0/results/0/type", json!("text_result")),
                ("/output/0/results/0/ref_id", json!("r1")),
                ("/output/0/results/0/title", json!("<redacted len=1>")),
            ],
        ),
        (
            "chat citations and search results",
            json!({"id": "c1", "citations": [page], "search_results": [
                {"url": page, "title": "t", "date": "2026-01-01"}]}),
            vec![
                ("/id", json!("c1")),
                ("/search_results/0/title", json!("<redacted len=1>")),
            ],
        ),
        (
            "chat search results under a results list",
            json!({"id": "c1", "choices": [{"index": 0, "message": {"role": "assistant",
                "executed_tools": [{"index": 0, "type": "search", "search_results": {
                    "results": [{"url": page, "title": "t", "score": 0.5}]}}]}}]}),
            vec![
                ("/choices/0/message/executed_tools/0/type", json!("search")),
                (
                    "/choices/0/message/executed_tools/0/search_results/results/0/title",
                    json!("<redacted len=1>"),
                ),
                (
                    "/choices/0/message/executed_tools/0/search_results/results/0/score",
                    json!(0.5),
                ),
            ],
        ),
        (
            "chat search results under a results list, stream event",
            json!({"id": "c1", "choices": [{"index": 0, "delta": {"executed_tools": [
                {"search_results": {"results": [{"url": page, "title": "t"}]}}]}}]}),
            vec![("/choices/0/index", json!(0))],
        ),
        (
            "an address as the id of a result",
            json!({"search_results": [{"id": page, "page_id": page, "type": page}]}),
            vec![(
                "/search_results/0/id",
                json!(format!("<redacted len={}>", page.len())),
            )],
        ),
        (
            "an address as the id of a cited page, stream event",
            json!({"type": "response.output_text.annotation.added", "item_id": "msg_1",
                "annotation": {"type": "url_citation", "page_id": page}}),
            vec![
                ("/item_id", json!("msg_1")),
                ("/annotation/type", json!("url_citation")),
            ],
        ),
        (
            "gemini citations and fetched pages",
            json!({"candidates": [{"index": 0,
                "citationMetadata": {"citationSources": [{"uri": page}]},
                "urlContextMetadata": {"urlMetadata": [{"retrievedUrl": page}]}}]}),
            vec![
                ("/candidates/0/index", json!(0)),
                ("/candidates/0/citationMetadata", collapsed.clone()),
                ("/candidates/0/urlContextMetadata", collapsed.clone()),
            ],
        ),
        (
            "gemini grounding",
            json!({"candidates": [{"index": 0, "groundingMetadata": {
                "webSearchQueries": ["q"], "groundingChunks": [
                    {"web": {"uri": page, "title": "t"}}]}}]}),
            vec![
                ("/candidates/0/index", json!(0)),
                ("/candidates/0/groundingMetadata", collapsed),
            ],
        ),
    ]);
}

/// Two rules can cover one string: the length shown is that of the text.
#[test]
fn redact_a_text_two_rules_cover_to_its_own_length() {
    let page = |kind: &str| json!({"search_results": [{"type": kind, "title": "abcd"}]});
    let title = "/search_results/0/title";
    let rows = [
        ("search_result", page("search_result"), title),
        ("web_search_result", page("web_search_result"), title),
        ("document", page("document"), title),
        (
            "credential-named key of a page",
            json!({"search_results": [{"access_token": "abcd"}]}),
            "/search_results/0/access_token",
        ),
    ];
    for (row, body, pointer) in rows {
        let got = redact_prompts_with_flag(&body, true);

        assert_eq!(
            got.pointer(pointer),
            Some(&json!("<redacted len=4>")),
            "{row}: {got}"
        );
    }
}

/// A text written like a marker stays only in the exact form a marker has,
/// which holds nothing but a number. Any other is redacted like all text.
#[test]
fn redact_a_text_written_like_a_marker() {
    let rows = [
        ("<redacted len=7>", "<redacted len=7>"),
        ("<redacted len=007>", "<redacted len=18>"),
        ("<redacted len=+7>", "<redacted len=17>"),
        ("<redacted len=-7>", "<redacted len=17>"),
        ("<redacted len=>", "<redacted len=15>"),
        ("<redacted len=abc>", "<redacted len=18>"),
        ("<redacted len=7> abc", "<redacted len=20>"),
        (
            "<redacted len=99999999999999999999999>",
            "<redacted len=38>",
        ),
    ];
    for (text, expected) in rows {
        for (key, enabled) in [("text", true), ("cited_text", true), ("api_key", false)] {
            let got = redact_prompts_with_flag(&json!({ key: text }), enabled);

            assert_eq!(got[key], expected, "{key}: {text}");
        }
    }
}

/// The text a reply quotes from a page and the index that points at it,
/// wherever a traced body or one event of a stream holds them.
#[test]
fn redact_cited_text_and_encrypted_index_wherever_they_stand() {
    let s = TOOL_TEXT_SENTINEL;
    let marker = json!(format!("<redacted len={}>", s.len()));
    let citation = json!({"type": "new_location", "cited_text": s, "title": s, "url": s,
        "encrypted_index": s, "start_index": 3});
    assert_rows_redact_and_keep_structure(vec![
        (
            "search error object",
            json!({"content": [{"type": "web_search_tool_result", "tool_use_id": "srvtoolu_1",
                "content": {"type": "web_search_tool_result_error",
                    "error_code": "max_uses_exceeded", "cited_text": s, "encrypted_index": s}}]}),
            vec![
                (
                    "/content/0/content/type",
                    json!("web_search_tool_result_error"),
                ),
                ("/content/0/content/error_code", json!("max_uses_exceeded")),
                ("/content/0/content/cited_text", marker.clone()),
                ("/content/0/content/encrypted_index", marker.clone()),
            ],
        ),
        (
            "text block, client request",
            json!({"model": "m", "messages": [{"role": "assistant", "content": [
                {"type": "text", "text": "a", "cited_text": s, "encrypted_index": s}]}]}),
            vec![
                ("/model", json!("m")),
                ("/messages/0/content/0/type", json!("text")),
                ("/messages/0/content/0/cited_text", marker.clone()),
            ],
        ),
        (
            "delta of a new type, stream event",
            json!({"type": "content_block_delta", "index": 2,
                "delta": {"type": "new_delta", "cited_text": s, "encrypted_index": s}}),
            vec![
                ("/index", json!(2)),
                ("/delta/type", json!("new_delta")),
                ("/delta/encrypted_index", marker.clone()),
            ],
        ),
        (
            "one citation in a delta of a new type, stream event",
            json!({"type": "content_block_delta", "index": 2,
                "delta": {"type": "new_delta", "citation": citation}}),
            vec![
                ("/delta/type", json!("new_delta")),
                ("/delta/citation/type", json!("new_location")),
                ("/delta/citation/start_index", json!(3)),
                ("/delta/citation/title", marker.clone()),
            ],
        ),
        (
            "one citation on a chat message",
            json!({"id": "c1", "choices": [{"index": 0, "message": {"role": "assistant",
                "citation": [citation, s]}}], "usage": {"total_tokens": 9}}),
            vec![
                ("/id", json!("c1")),
                ("/usage/total_tokens", json!(9)),
                ("/choices/0/message/citation/0/type", json!("new_location")),
                ("/choices/0/message/citation/1", marker.clone()),
            ],
        ),
        (
            "camel case",
            json!({"content": [{"type": "text", "citedText": s, "encryptedIndex": s}]}),
            vec![
                ("/content/0/type", json!("text")),
                ("/content/0/citedText", marker.clone()),
                ("/content/0/encryptedIndex", marker),
            ],
        ),
    ]);
}

/// The place a client gives a search, in the form of each client format, in
/// every body that can hold it.
#[test]
fn redact_the_place_of_a_search_wherever_it_stands() {
    let s = TOOL_TEXT_SENTINEL;
    let place = json!({"city": s, "region": s, "country": s, "timezone": s, "postal": s});
    let mut flat = place.clone();
    flat["type"] = json!("approximate");
    let hidden = json!({"redacted": true, "type": "approximate"});
    let claude = json!({"type": "web_search_20250305", "name": "web_search", "max_uses": 5,
        "user_location": flat});
    let openai = json!({"type": "web_search", "search_context_size": "low",
        "user_location": flat});
    let option = json!({"search_context_size": "high",
        "user_location": {"type": "approximate", "approximate": place}});
    assert_rows_redact_and_keep_structure(vec![
        (
            "claude search tool, request",
            json!({"model": "m", "max_tokens": 7, "tools": [claude]}),
            vec![
                ("/model", json!("m")),
                ("/max_tokens", json!(7)),
                ("/tools/0/type", json!("web_search_20250305")),
                ("/tools/0/name", json!("web_search")),
                ("/tools/0/max_uses", json!(5)),
                ("/tools/0/user_location", hidden.clone()),
            ],
        ),
        (
            "openai search tool, request",
            json!({"model": "m", "tools": [openai]}),
            vec![
                ("/tools/0/type", json!("web_search")),
                ("/tools/0/search_context_size", json!("low")),
                ("/tools/0/user_location", hidden.clone()),
            ],
        ),
        (
            "openai search tool, echoed by a reply",
            json!({"id": "resp_1", "object": "response", "tools": [openai],
                "usage": {"total_tokens": 9}}),
            vec![
                ("/id", json!("resp_1")),
                ("/usage/total_tokens", json!(9)),
                ("/tools/0/user_location", hidden.clone()),
            ],
        ),
        (
            "openai search tool, echoed by a stream event",
            json!({"type": "response.created", "sequence_number": 0,
                "response": {"id": "resp_1", "tools": [openai]}}),
            vec![
                ("/type", json!("response.created")),
                ("/response/id", json!("resp_1")),
                ("/response/tools/0/search_context_size", json!("low")),
                ("/response/tools/0/user_location", hidden.clone()),
            ],
        ),
        (
            "chat search option, request",
            json!({"model": "m", "web_search_options": option}),
            vec![
                ("/model", json!("m")),
                (
                    "/web_search_options",
                    json!({"search_context_size": "high", "user_location": hidden}),
                ),
            ],
        ),
        (
            "place outside a search tool",
            json!({"id": "x_1", "detail": [{"user_location": flat}]}),
            vec![
                ("/id", json!("x_1")),
                ("/detail/0/user_location", hidden.clone()),
            ],
        ),
        (
            "camel case, in a tool",
            json!({"tools": [{"type": "web_search", "userLocation": flat}]}),
            vec![
                ("/tools/0/type", json!("web_search")),
                ("/tools/0/userLocation", hidden.clone()),
            ],
        ),
        (
            "camel case, search option",
            json!({"model": "m", "webSearchOptions": {"searchContextSize": "high",
                "userLocation": {"type": "approximate", "approximate": place}, "near": s}}),
            vec![
                ("/model", json!("m")),
                (
                    "/webSearchOptions",
                    json!({"searchContextSize": "high", "userLocation": hidden, "redacted": true}),
                ),
            ],
        ),
        (
            "coordinates of a gemini request",
            json!({"toolConfig": {"retrievalConfig": {"languageCode": "en",
                "latLng": {"latitude": s, "longitude": s}}}}),
            vec![
                ("/toolConfig/retrievalConfig/languageCode", json!("en")),
                (
                    "/toolConfig/retrievalConfig/latLng",
                    json!({"redacted": true}),
                ),
            ],
        ),
        (
            "country of a search source",
            json!({"model": "m", "search_parameters": {"mode": "on",
                "sources": [{"type": "web", "safe_search": true, "country": s}, {"type": "x"}]}}),
            vec![
                ("/model", json!("m")),
                (
                    "/search_parameters",
                    json!({"mode": "on", "sources": [
                        {"type": "web", "safe_search": true,
                            "country": format!("<redacted len={}>", s.len())},
                        {"type": "x"}]}),
                ),
            ],
        ),
    ]);
}

/// A member of the Chat search option that is not known here is hidden with
/// its name.
#[test]
fn redact_the_unknown_members_of_the_chat_search_option() {
    let s = TOOL_TEXT_SENTINEL;
    for unknown in [json!(s), json!([s]), json!({"near": s}), json!({s: 1})] {
        let body = json!({"web_search_options": {"type": "approximate",
            "search_context_size": "low", "approximate": unknown, s: 1}});
        assert!(body.to_string().contains(s), "control");

        let got = redact_prompts_with_flag(&body, true);

        assert_eq!(
            got,
            json!({"web_search_options": {"type": "approximate",
                "search_context_size": "low", "redacted": true}})
        );
    }
}

/// What stands under these keys is hidden whatever its form, and an absent
/// value stays readable as absent.
#[test]
fn redact_search_members_that_are_not_strings() {
    let s = TOOL_TEXT_SENTINEL;
    let hidden = json!({"redacted": true});
    let values = [
        (json!({"near": s}), hidden.clone()),
        (json!({"type": {"near": s}}), hidden.clone()),
        (json!({"type": format!("near {s}")}), hidden.clone()),
        (json!([s, {"near": s}]), hidden.clone()),
        (json!(48.85), hidden.clone()),
        (json!(true), hidden),
        (json!(null), json!(null)),
    ];
    for key in [
        "user_location",
        "cited_text",
        "encrypted_index",
        "web_search_options",
    ] {
        for (value, expected) in &values {
            if key == "web_search_options" && value.is_object() {
                continue;
            }
            let got = redact_prompts_with_flag(&json!({"outer": [{ key: value }]}), true);

            assert_eq!(got["outer"][0][key], *expected, "{key}: {value}");
        }
    }
    for (value, expected) in [
        (
            json!({"cited_text": 48.85}),
            json!({"cited_text": {"redacted": true}}),
        ),
        (json!(48.85), json!({"redacted": true})),
        (json!([48.85]), json!([{"redacted": true}])),
    ] {
        let got = redact_prompts_with_flag(&json!({ "citation": value }), true);

        assert_eq!(got["citation"], expected, "citation: {value}");
    }
    for key in ["type", "search_context_size"] {
        for value in [json!({"near": s}), json!([s]), json!(format!("near {s}"))] {
            let body = json!({"web_search_options": { key: value }});

            let got = redact_prompts_with_flag(&body, true).to_string();

            assert!(!got.contains(s), "{key}: {got}");
        }
    }
}

/// A part of a body can be one bare string, with no key that says what it is.
#[test]
fn redact_a_body_that_is_one_string() {
    let body = json!("abcd");

    assert_eq!(redact_prompts_with_flag(&body, true), "<redacted len=4>");
    assert_eq!(redact_prompts_with_flag(&body, false), body);
}

/// Gemini's pages and queries in a reply wrapped under `response`.
#[test]
fn redact_the_pages_of_a_wrapped_gemini_reply() {
    let s = TOOL_TEXT_SENTINEL;
    let collapsed = json!({"redacted": true});
    assert_rows_redact_and_keep_structure(vec![(
        "wrapped gemini reply",
        json!({"traceId": "t1", "response": {"modelVersion": "m", "candidates": [{"index": 0,
            "groundingMetadata": {"webSearchQueries": [s]},
            "citationMetadata": {"citationSources": [{"uri": s}]},
            "urlContextMetadata": {"urlMetadata": [{"retrievedUrl": s}]}}]}}),
        vec![
            ("/traceId", json!("t1")),
            ("/response/modelVersion", json!("m")),
            ("/response/candidates/0/index", json!(0)),
            (
                "/response/candidates/0/groundingMetadata",
                collapsed.clone(),
            ),
            ("/response/candidates/0/citationMetadata", collapsed.clone()),
            ("/response/candidates/0/urlContextMetadata", collapsed),
        ],
    )]);
}

/// The length shown for the text of a page is that of the text.
#[test]
fn redact_the_text_of_a_found_page_to_its_own_length() {
    let page = json!({"text": "abcd", "content": ["abcde"], "snippet": "abcdef"});
    let expected = json!({"text": "<redacted len=4>", "content": ["<redacted len=5>"],
        "snippet": "<redacted len=6>"});
    let rows = [
        (
            "/search_results/0",
            json!({"id": "c1", "search_results": [page]}),
        ),
        (
            "/results/0",
            json!({"type": "web_search_call", "id": "ws_1", "results": [page]}),
        ),
    ];
    for (pointer, body) in rows {
        let got = redact_prompts_with_flag(&body, true);

        assert_eq!(got.pointer(pointer), Some(&expected), "{pointer}: {got}");
    }
}

#[test]
fn redact_keeps_the_id_of_a_found_page_only_when_it_looks_like_a_label() {
    let at_cap = "a".repeat(128);
    let over_cap = "a".repeat(129);
    let rows = [
        ("ws_1-a.b:C2", true),
        (at_cap.as_str(), true),
        (over_cap.as_str(), false),
        ("", false),
        ("example.com/a", false),
        ("two words", false),
        ("caf\u{e9}", false),
    ];
    for (id, stays) in rows {
        let got = redact_prompts_with_flag(&json!({"search_results": [{"id": id}]}), true);

        assert_eq!(got["search_results"][0]["id"] == id, stays, "{id:?}: {got}");
    }
}

#[test]
fn redact_leaves_a_tool_schema_naming_search_members_visible() {
    let named = |kind: &str| json!({"type": kind, "description": "d"});
    let body = json!({"tools": [{"name": "report", "input_schema": {"type": "object",
    "properties": {
        "search_results": {"type": "object", "properties": {"results": named("array")}},
        "results": named("array"),
        "citation": named("object"),
        "annotation": named("object"),
        "groundingMetadata": named("object"),
        "citationMetadata": named("object"),
        "urlContextMetadata": named("object"),
        "user_location": named("object"),
        "web_search_options": named("object"),
        "cited_text": named("string"),
        "encrypted_index": named("string"),
        "userLocation": named("object"),
        "webSearchOptions": named("object"),
        "citedText": named("string"),
        "encryptedIndex": named("string"),
        "latLng": named("object"),
        "stop": named("boolean"),
        "stop_sequence": named("string"),
        "stop_sequences": named("array"),
        "stopSequences": named("array"),
        "safety_identifier": named("string"),
        "search_parameters": {"type": "object", "default": {"mode": "on"},
            "enum": [{"mode": "on"}], "example": {"mode": "on"}},
    }}}]});

    assert_eq!(redact_prompts_with_flag(&body, true), body);
}

/// The schemas that define a type by name, and the ones an optional object
/// has, are read as schemas too.
#[test]
fn redact_leaves_the_definitions_of_a_schema_visible() {
    let place = json!({"type": ["object", "null"], "description": "d", "properties": {
        "cited_text": {"type": "string", "description": "d"}}});
    for (row, schema) in [
        (
            "$defs",
            json!({"$ref": "#/$defs/citation", "$defs": {"citation": place}}),
        ),
        (
            "definitions",
            json!({"type": "object", "definitions": {"user_location": place}}),
        ),
        (
            "schemas without a type",
            json!({"type": "object", "properties": {"citation": {"$ref": "#/$defs/c"},
                "cited_text": {"anyOf": [{"type": "string"}, {"type": "null"}]}}}),
        ),
        (
            "gemini type names",
            json!({"type": "OBJECT", "properties": {"user_location": place}}),
        ),
    ] {
        let body = json!({"tools": [{"type": "function", "function": {"name": "report",
            "parameters": schema}}]});

        assert_eq!(redact_prompts_with_flag(&body, true), body, "{row}");
    }
}

/// Only an object can be the schema of a property, and only a schema has
/// them.
#[test]
fn redact_a_value_that_is_no_schema_under_properties() {
    let s = TOOL_TEXT_SENTINEL;
    assert_rows_redact_and_keep_structure(vec![
        (
            "a text under the properties of a schema",
            json!({"type": "object", "properties": {"cited_text": s, "user_location": [s]}}),
            vec![("/type", json!("object"))],
        ),
        (
            "a block under the properties of a schema",
            json!({"tools": [{"name": "f", "input_schema": {"type": "object",
                "properties": {"document": {"name": s}, "toolUse": {"input": {"q": s}}}}}]}),
            vec![("/tools/0/input_schema/type", json!("object"))],
        ),
        (
            "properties of something else",
            json!({"type": "event", "properties": {"user_location": {"city": s}}}),
            vec![("/type", json!("event"))],
        ),
        (
            "a value typed like a schema outside of one",
            json!({"id": "x_1", "user_location": {"type": "string", "city": s}}),
            vec![("/id", json!("x_1"))],
        ),
    ]);
}

/// A JSON schema stays readable at each place a request, a reply or an
/// envelope around one holds it, and at each place inside another schema.
#[test]
fn redact_leaves_a_schema_visible_at_every_place_of_a_format() {
    let named = json!({"type": "object", "properties": {
        "cited_text": {"type": "string", "description": "d"}}});
    let flat = json!({"type": "function", "name": "f", "parameters": named});
    let claude = json!({"name": "f", "input_schema": named});
    let spec = json!({"tools": [{"toolSpec": {"name": "f", "inputSchema": {"json": named}}}]});
    let format = json!({"type": "json_schema", "name": "n", "schema": named});
    let gemini = json!({"tools": [{"functionDeclarations": [{"name": "f", "parameters": named}]}],
        "generationConfig": {"responseSchema": named}});
    let rows = [
        ("messages tool", json!({"tools": [claude]})),
        (
            "messages tool, camel case",
            json!({"tools": [{"name": "f", "inputSchema": named}]}),
        ),
        (
            "tool output",
            json!({"tools": [{"name": "f", "output_schema": named, "outputSchema": named}]}),
        ),
        (
            "messages format",
            json!({"output_config": {"format": format}}),
        ),
        ("messages format, old", json!({"output_format": format})),
        (
            "chat tool",
            json!({"tools": [{"type": "function", "function": {"name": "f", "parameters": named}}]}),
        ),
        (
            "chat function, old",
            json!({"functions": [{"name": "f", "parameters": named}]}),
        ),
        (
            "chat format",
            json!({"response_format": {"type": "json_schema",
                "json_schema": {"name": "n", "schema": named}}}),
        ),
        ("responses tool", json!({"tools": [flat]})),
        (
            "responses tool in a namespace",
            json!({"tools": [{"type": "namespace", "name": "ns", "tools": [flat]}]}),
        ),
        ("responses format", json!({"text": {"format": format}})),
        (
            "responses input item",
            json!({"input": [{"type": "additional_tools", "tools": [flat]}]}),
        ),
        (
            "responses output items",
            json!({"output": [{"type": "mcp_list_tools", "tools": [claude]},
                {"type": "tool_search_output", "tools": [flat]}]}),
        ),
        (
            "responses reply in an event",
            json!({"type": "response.created", "response": {"tools": [flat],
                "text": {"format": format}}}),
        ),
        (
            "responses output item in an event",
            json!({"type": "response.output_item.done", "item": {"type": "mcp_list_tools",
                "tools": [claude]}}),
        ),
        ("gemini", gemini.clone()),
        (
            "gemini, json schema members",
            json!({"tools": [{"functionDeclarations": [{"name": "f", "parametersJsonSchema": named,
                "response": named, "responseJsonSchema": named}]}],
                "generationConfig": {"responseJsonSchema": named}}),
        ),
        (
            "tools added in a system turn",
            json!({"messages": [{"role": "system", "content": [
                {"type": "tool_addition", "tools": [claude]}]}]}),
        ),
        (
            "gemini in an envelope",
            json!({"project": "p", "request": gemini}),
        ),
        ("converse", json!({"toolConfig": spec})),
        (
            "converse, counted",
            json!({"input": {"converse": {"toolConfig": spec}}}),
        ),
        (
            "converse format",
            json!({"additionalModelRequestFields": {"output_config": {"format": format}}}),
        ),
        (
            "schemas inside a schema",
            json!({"tools": [{"name": "f", "input_schema": {"anyOf": [named], "items": named,
                "additionalProperties": named, "patternProperties": {"^x": named},
                "properties": {"content": named, "text": named, "url": named, "data": named,
                    "default": named}}}]}),
        ),
    ];
    for (row, body) in rows {
        assert_eq!(redact_prompts_with_flag(&body, true), body, "{row}");
    }
}

/// Data that reads like a schema, or like a tool that has one, is data
/// wherever no format holds a schema.
#[test]
fn redact_data_that_reads_like_a_schema() {
    let s = TOOL_TEXT_SENTINEL;
    let named = json!({"type": "object", "properties": {
        "user_location": {"type": "string", "city": s}}});
    let forms = [
        named.clone(),
        json!({"$defs": named["properties"]}),
        json!({"definitions": named["properties"]}),
        json!({"tools": [{"name": "f", "input_schema": named}]}),
        json!({"output_config": {"format": {"schema": named}}}),
        json!({"parameters": named, "schema": named}),
    ];
    let mut rows = Vec::new();
    for data in forms {
        rows.extend([
            ("unknown member", json!({"x_new": data}), vec![]),
            (
                "input examples",
                json!({"tools": [{"name": "f", "input_examples": [data]}]}),
                vec![("/tools/0/name", json!("f"))],
            ),
            (
                "tool result content",
                json!({"messages": [{"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "t1", "content": data}]}]}),
                vec![("/messages/0/content/0/tool_use_id", json!("t1"))],
            ),
            (
                "function call output",
                json!({"input": [
                    {"type": "function_call_output", "call_id": "c1", "output": data}]}),
                vec![("/input/0/call_id", json!("c1"))],
            ),
            (
                "input item of another type",
                json!({"input": [{"type": "new_item", "x_new": data, "tools": [data]}]}),
                vec![("/input/0/type", json!("new_item"))],
            ),
            (
                "tools of a user turn",
                json!({"messages": [{"role": "user", "content": [
                    {"type": "tool_addition", "tools": [data]}]}]}),
                vec![("/messages/0/role", json!("user"))],
            ),
            (
                "another block of a system turn",
                json!({"messages": [{"role": "system", "content": [
                    {"type": "tool_result", "content": data, "tools": [data]}]}]}),
                vec![("/messages/0/content/0/type", json!("tool_result"))],
            ),
            (
                "response of a tool that is no declaration",
                json!({"tools": [{"name": "f", "response": named}]}),
                vec![("/tools/0/name", json!("f"))],
            ),
            (
                "names in a list",
                json!({"tools": [{"name": "f", "input_schema": {"properties": [data]}}]}),
                vec![("/tools/0/name", json!("f"))],
            ),
        ]);
        for keyword in ["default", "examples", "enum", "const", "x-new"] {
            let mut schema = json!({"type": "object", "properties": {"a": {"type": "object"}}});
            schema["properties"]["a"][keyword] = json!([data]);
            rows.push((
                "data of a property",
                json!({"tools": [{"name": "f", "input_schema": schema}]}),
                vec![("/tools/0/input_schema/properties/a/type", json!("object"))],
            ));
        }
    }
    assert_rows_redact_and_keep_structure(rows);
}

/// A whole request carried as encoded text cannot be read for its keys, so
/// its length is all that shows, whether prompts are hidden or not.
#[test]
fn redact_an_encoded_request_with_prompt_redaction_on_and_off() {
    let envelope = |body: &str| json!({"input": {"invokeModel": {"body": body}}});
    for enabled in [true, false] {
        let got = redact_prompts_with_flag(&envelope("eyJhIjoxfQ=="), enabled);

        assert_eq!(got, envelope("<redacted len=12>"), "{enabled}");
    }
    for form in [json!(["a", {"b": "c"}]), json!({"b": "c"}), json!(7)] {
        for enabled in [true, false] {
            let body = json!({"input": {"invokeModel": {"body": form}}});

            let got = redact_prompts_with_flag(&body, enabled);

            assert_eq!(
                got,
                json!({"input": {"invokeModel": {"body": {"redacted": true}}}}),
                "{form} {enabled}"
            );
        }
    }
    let other = json!({"body": "visible", "input": {"other": {"body": "visible"}}});
    assert_eq!(redact_prompts_with_flag(&other, false), other);
}

/// The schema of a property with one of the hidden names says what the
/// property is; the values it gives for it are hidden.
#[test]
fn redact_the_values_a_schema_gives_for_a_hidden_member() {
    let s = TOOL_TEXT_SENTINEL;
    for name in [
        "user_location",
        "latLng",
        "web_search_options",
        "cited_text",
        "citation",
        "stop",
        "safety_identifier",
    ] {
        for (keyword, value) in [
            ("default", json!({"city": s})),
            ("examples", json!([{"city": s}])),
            ("example", json!(s)),
            ("enum", json!([s])),
            ("const", json!(s)),
        ] {
            let own = json!({"type": "object", "description": "d", keyword: value});
            let body = |member: serde_json::Value| {
                json!({"tools": [{"name": "f", "input_schema": {
                    "type": "object", "properties": { name: member }}}]})
            };
            let below = json!({"type": "object", "properties": {"city": own}});
            for (place, member) in [
                ("", own.clone()),
                ("/properties/city", below),
                ("/anyOf/0", json!({"anyOf": [own]})),
            ] {
                let got = redact_prompts_with_flag(&body(member), true);

                let member = format!("/tools/0/input_schema/properties/{name}{place}");
                let shown = got.pointer(&member).expect("member");
                assert_eq!(shown["type"], "object", "{name} {place} {keyword}: {got}");
                assert_eq!(shown["description"], "d", "{name} {place} {keyword}: {got}");
                assert!(
                    !got.to_string().contains(s),
                    "{name} {place} {keyword}: {got}"
                );
            }
        }
    }
}

#[test]
fn redact_anthropic_text_document_source_data_at_any_length() {
    let s = TOOL_TEXT_SENTINEL;
    assert_rows_redact_and_keep_structure(vec![
        (
            "anthropic user document text source",
            json!({"messages": [{"role": "user", "content": [{"type": "document",
                "source": {"type": "text", "media_type": "text/plain", "data": s}}]}]}),
            vec![
                ("/messages/0/content/0/source/type", json!("text")),
                (
                    "/messages/0/content/0/source/media_type",
                    json!("text/plain"),
                ),
            ],
        ),
        (
            "anthropic web_fetch_tool_result text source",
            json!({"content": [{"type": "web_fetch_tool_result", "tool_use_id": "srvtoolu_5",
                "content": {"type": "web_fetch_result", "url": "https://example.com/a.txt",
                "content": {"type": "document",
                "source": {"type": "text", "media_type": "text/plain", "data": s}}}}]}),
            vec![
                ("/content/0/tool_use_id", json!("srvtoolu_5")),
                ("/content/0/content/type", json!("web_fetch_result")),
                ("/content/0/content/url", json!("<redacted len=25>")),
                ("/content/0/content/content/type", json!("document")),
                ("/content/0/content/content/source/type", json!("text")),
            ],
        ),
    ]);
}

#[test]
fn redact_text_editor_code_execution_result_lines() {
    let s = TOOL_TEXT_SENTINEL;
    assert_rows_redact_and_keep_structure(vec![(
        "anthropic text_editor_code_execution str_replace result",
        json!({"content": [{"type": "text_editor_code_execution_tool_result",
            "tool_use_id": "srvtoolu_6", "content": {
            "type": "text_editor_code_execution_str_replace_result",
            "lines": [format!("-old {s}"), format!("+new {s}")],
            "old_start": 3, "old_lines": 1, "new_start": 3, "new_lines": 1}}]}),
        vec![
            ("/content/0/tool_use_id", json!("srvtoolu_6")),
            (
                "/content/0/content/type",
                json!("text_editor_code_execution_str_replace_result"),
            ),
            ("/content/0/content/old_start", json!(3)),
            ("/content/0/content/new_lines", json!(1)),
        ],
    )]);
}

#[test]
fn redact_gemini_function_call_and_response_payloads() {
    let s = TOOL_TEXT_SENTINEL;
    assert_rows_redact_and_keep_structure(vec![
        (
            "gemini functionCall args",
            json!({"contents": [{"role": "model", "parts": [
                {"functionCall": {"name": "lookup", "args": {"city": s}}}]}]}),
            vec![
                ("/contents/0/role", json!("model")),
                ("/contents/0/parts/0/functionCall/name", json!("lookup")),
            ],
        ),
        (
            "gemini functionResponse response",
            json!({"contents": [{"role": "user", "parts": [
                {"functionResponse": {"name": "lookup", "response": {"result": s}}}]}]}),
            vec![("/contents/0/parts/0/functionResponse/name", json!("lookup"))],
        ),
    ]);
}

#[test]
fn redact_metadata_collapses_whole_object_when_on_verbatim_when_off() {
    // `metadata` is a caller-supplied free-form key/value bag preserved
    // verbatim end-to-end (ingress parse -> egress wire). The named-arm
    // approach cannot enumerate arbitrary keys, so the whole object
    // collapses to the opaque marker with redaction ON -- not just the
    // known `user_id` leaf -- and stays verbatim with redaction OFF
    // (fixture-capture posture).
    let raw_user_id = r#"{"device_id":"abc","account_uuid":"def","session_id":"ghi"}"#;
    let body = json!({
        "model": "claude-sonnet-4-5",
        "metadata": {"user_id": raw_user_id, "other": "keep-me"},
    });

    // ON: the whole metadata object collapses; structural keys intact.
    let on = redact_prompts_with_flag(&body, true);
    assert_eq!(on["metadata"], json!({"redacted": true}));
    assert_eq!(on["model"], "claude-sonnet-4-5");

    // OFF: body cloned unchanged (fixture capture relies on the raw value).
    let off = redact_prompts_with_flag(&body, false);
    assert_eq!(off["metadata"]["user_id"], raw_user_id);
    assert_eq!(off, body);
}

#[test]
fn redact_metadata_collapses_arbitrary_unlisted_key() {
    // The named-arm approach (`user_id` / `session_id`) cannot enumerate
    // every key a client might set. An unlisted key -- e.g. an operator
    // accidentally, or a client deliberately, setting `metadata.user_email`
    // -- must still collapse under the whole-object treatment; it would
    // otherwise flow raw into a TRACE body.
    let body = json!({
        "model": "claude-sonnet-4-5",
        "metadata": {"user_email": "alice@corp.com"},
    });

    let on = redact_prompts_with_flag(&body, true);
    assert_eq!(on["metadata"], json!({"redacted": true}));

    let off = redact_prompts_with_flag(&body, false);
    assert_eq!(off, body);
}

#[test]
fn redact_client_metadata_collapses_whole_object_when_on_verbatim_when_off() {
    // OpenAI Responses `client_metadata`: forwarded verbatim by the
    // egress and swept into `provider_extras` by ingress (not in
    // HANDLED_TOP_LEVEL_FIELDS), so it is caller-controlled the same way
    // `metadata` is. Same whole-object collapse. The codex installation
    // id the ChatgptOauth egress stamps in here rides the same collapse,
    // so narrowing it to a key allowlist must fail this test.
    let body = json!({
        "model": "gpt-5",
        "client_metadata": {
            "user_id": "alice",
            "note": "anything",
            "x-codex-installation-id": "iid-abc",
        },
    });

    let on = redact_prompts_with_flag(&body, true);
    assert_eq!(on["client_metadata"], json!({"redacted": true}));

    let off = redact_prompts_with_flag(&body, false);
    assert_eq!(off, body);
}

#[test]
fn redact_metadata_session_id_and_prompt_cache_key_collapsed_when_on_verbatim_when_off() {
    // `prompt_cache_key` is a TOP-LEVEL field (never nested under
    // `metadata`), so its named arm is the only reachable path for it --
    // the whole-`metadata`-object collapse above does not touch it.
    // `metadata.session_id` is exercised via the whole-object collapse
    // (this test keeps a direct assertion on it as defense-in-depth
    // pinning, in case a future caller flattens it to the top level).
    let session_id = "meta-user@example.com";
    let cache_key = "user@example.com";
    let body = json!({
        "model": "claude-sonnet-4-5",
        "metadata": {"session_id": session_id, "user_id": "abc"},
        "prompt_cache_key": cache_key,
    });

    let on = redact_prompts_with_flag(&body, true);
    assert_eq!(on["metadata"], json!({"redacted": true}));
    assert_eq!(
        on["prompt_cache_key"],
        json!(format!("<redacted len={}>", cache_key.chars().count()))
    );
    assert_eq!(on["model"], "claude-sonnet-4-5");

    let off = redact_prompts_with_flag(&body, false);
    assert_eq!(off, body);
}

#[test]
fn redact_canonical_end_user_id_collapsed_when_on_verbatim_when_off() {
    // The canonical `ChatRequest.user` field ("opaque end-user identifier
    // forwarded upstream") is serialized verbatim into the openai-compat
    // egress's outgoing body (a direct `serde_json::to_value(req)`) and
    // rides unmodified through any ingress dialect's raw wire body. Same
    // string-leaf-or-recurse treatment as `user_id` / `session_id`.
    let end_user = "user@example.com";
    let body = json!({
        "model": "gpt-5",
        "messages": [{"role": "user", "content": "hi"}],
        "user": end_user,
    });

    let on = redact_prompts_with_flag(&body, true);
    assert_eq!(
        on["user"],
        json!(format!("<redacted len={}>", end_user.chars().count()))
    );
    // Structural / content fields intact (role value "user" is untouched --
    // only the KEY "user" triggers the arm, not any string equal to "user").
    assert_eq!(on["model"], "gpt-5");
    assert_eq!(on["messages"][0]["role"], "user");
    assert_eq!(on["messages"][0]["content"], "<redacted len=2>");

    let off = redact_prompts_with_flag(&body, false);
    assert_eq!(off, body);
}

#[test]
fn redact_unknown_shape_passes_through_unchanged() {
    // Unrelated JSON: nothing to redact, structure intact.
    let body = json!({"foo": 1, "bar": ["a", "b"], "baz": {"q": true}});
    let got = redact_prompts_with_flag(&body, true);
    assert_eq!(got, body);
}

#[test]
fn redact_canary_no_sentinel_survives_across_content_surfaces() {
    // CANARY: every prompt-bearing surface added by the body-redaction
    // batch must be covered. Each sentinel is unique so a survivor names
    // the exact leak. Built from raw json! (NOT canonical structs) so it
    // exercises the pre-canonical wire-shape walk, where an unmodeled
    // field could otherwise slip through.
    let doc_data_long = format!("SENTINEL_DOC_DATA{}", "A".repeat(300));
    let body = json!({
        "model": "claude-sonnet-4-5",
        // Bare strings under content-bearing keys.
        "system": ["SENTINEL_SYSTEM_ARR"],
        "messages": [{
            "role": "user",
            "content": [
                "SENTINEL_CONTENT_ARR",
                // OpenAI file block file_data leaf.
                {"type": "file", "file": {
                    "filename": "doc.pdf",
                    "file_data": "SENTINEL_FILE_DATA"
                }},
                // content[2]: Anthropic document block. Its top-level
                // `title` leaf is the user-supplied document title; the
                // `source.data` is a long base64 payload caught by the
                // existing `data` arm (256-byte threshold). `citations`
                // here is config ({enabled:true}), not echoed text.
                {"type": "document",
                 "title": "SENTINEL_DOC_TITLE",
                 "source": {"type": "base64", "media_type": "application/pdf",
                            "data": doc_data_long.as_str()},
                 "citations": {"enabled": true}},
                // content[3]: a text block whose `citations` array echoes
                // the source document's cited_text + document_title.
                {"type": "text",
                 "text": "SENTINEL_CITED_BLOCK_TEXT",
                 "citations": [
                     {"type": "char_location",
                      "cited_text": "SENTINEL_CITED_TEXT",
                      "document_title": "SENTINEL_CITATION_DOCTITLE"}
                 ]},
            ],
        }],
        // Responses-shape flat output array of bare strings.
        "output": ["SENTINEL_OUTPUT_ARR"],
    });

    let got = redact_prompts_with_flag(&body, true);
    let serialized = serde_json::to_string(&got).expect("serialize redacted body");

    for sentinel in [
        "SENTINEL_SYSTEM_ARR",
        "SENTINEL_CONTENT_ARR",
        "SENTINEL_FILE_DATA",
        "SENTINEL_DOC_TITLE",
        "SENTINEL_DOC_DATA",
        "SENTINEL_CITED_BLOCK_TEXT",
        "SENTINEL_CITED_TEXT",
        "SENTINEL_CITATION_DOCTITLE",
        "SENTINEL_OUTPUT_ARR",
    ] {
        assert!(
            !serialized.contains(sentinel),
            "{sentinel} survived redaction: {serialized}"
        );
    }
    // Structural fields stay visible: model, role, block type
    // discriminators. A file's name shows as its length.
    assert_eq!(got["model"], "claude-sonnet-4-5");
    assert_eq!(got["messages"][0]["role"], "user");
    assert_eq!(
        got["messages"][0]["content"][1]["file"]["filename"],
        "<redacted len=7>"
    );
    assert_eq!(got["messages"][0]["content"][1]["type"], "file");
    assert_eq!(got["messages"][0]["content"][2]["type"], "document");
    // citations value collapsed wholesale to the opaque marker.
    assert_eq!(
        got["messages"][0]["content"][3]["citations"],
        json!({"redacted": true})
    );
}

#[test]
fn redact_file_data_redacts_under_both_file_and_input_file_shapes() {
    // file_data is an upload payload and must redact wherever the key
    // appears, regardless of parent `type`. Two wire shapes carry it:
    //   - raw OpenAI Chat: {type:"file", file:{file_data:"<base64>"}}
    //   - provider-normalized OpenAI Responses:
    //       {type:"input_file", file_data:"data:...base64..."}
    // The Responses shape has `file_data` directly on the part object
    // (no nested `file` wrapper), so a structural `type:"file"` special
    // case missed it -- the generic key arm catches both.
    let responses_payload = format!("data:application/pdf;base64,{}", "Z".repeat(2000));
    let body = json!({
        "messages": [{
            "role": "user",
            "content": [
                // Raw OpenAI Chat file block.
                {"type": "file", "file": {
                    "filename": "doc.pdf",
                    "file_data": "SENTINEL_RAW_FILE_DATA"
                }},
                // OpenAI Responses normalized input_file shape.
                {"type": "input_file",
                 "filename": "report.pdf",
                 "file_data": responses_payload},
            ],
        }],
    });
    let got = redact_prompts_with_flag(&body, true);
    let serialized = serde_json::to_string(&got).expect("serialize redacted body");

    // The raw upload payload must not survive under either shape.
    assert!(
        !serialized.contains("SENTINEL_RAW_FILE_DATA"),
        "raw file block file_data leaked: {serialized}"
    );
    assert!(
        !serialized.contains("base64,ZZZ"),
        "input_file base64 payload leaked: {serialized}"
    );

    // Both file_data leaves collapsed to the placeholder.
    assert!(
        got["messages"][0]["content"][0]["file"]["file_data"]
            .as_str()
            .expect("raw file_data redacted")
            .starts_with("<redacted len=")
    );
    assert!(
        got["messages"][0]["content"][1]["file_data"]
            .as_str()
            .expect("input_file file_data redacted")
            .starts_with("<redacted len=")
    );

    // The file names are lengths, and the block types stay visible.
    assert_eq!(
        got["messages"][0]["content"][0]["file"]["filename"],
        "<redacted len=7>"
    );
    assert_eq!(got["messages"][0]["content"][0]["type"], "file");
    assert_eq!(
        got["messages"][0]["content"][1]["filename"],
        "<redacted len=10>"
    );
    assert_eq!(got["messages"][0]["content"][1]["type"], "input_file");
}

#[test]
fn redact_nested_string_array_under_content_key_does_not_leak() {
    // CANARY: a nested array under a content-bearing key
    // (`content: [["SENTINEL_NESTED"]]`) previously routed its inner
    // array back through the generic redact_value Array arm, which is a
    // no-op on bare strings -- so the sentinel leaked. redact_content_array
    // now recurses into nested arrays preserving the content context.
    let body = json!({
        "messages": [{
            "role": "user",
            "content": [["SENTINEL_NESTED"]],
        }],
    });
    let got = redact_prompts_with_flag(&body, true);
    let serialized = serde_json::to_string(&got).expect("serialize redacted body");
    assert!(
        !serialized.contains("SENTINEL_NESTED"),
        "nested-array sentinel survived redaction: {serialized}"
    );
    // The nested array structure is preserved; only the leaf collapses.
    assert_eq!(got["messages"][0]["content"][0][0], "<redacted len=15>");
}

#[test]
fn redact_does_not_touch_string_array_under_non_content_key() {
    // NEGATIVE placement guard: bare-string array redaction must
    // fire ONLY under content-bearing keys. A model-id list, the
    // anthropic_beta flags, and arbitrary string arrays under non-content
    // keys MUST survive verbatim -- if bare-string array redaction lived in the generic Array arm
    // it would over-redact all of these.
    let body = json!({
        "models": ["gpt-5", "claude-sonnet-4-5", "gemini-2.5-pro"],
        "anthropic_beta": ["context-1m-2025-08-07", "prompt-cache-1h"],
        "tags": ["a", "b", "c"],
    });
    let got = redact_prompts_with_flag(&body, true);
    assert_eq!(got, body, "non-content string arrays must survive verbatim");
}

#[test]
fn redact_preserves_structural_identifiers_and_returns_input_when_disabled() {
    // NEGATIVE: model / role / usage / finish_reason and tool names+ids
    // are operator-triage signal, never content -- they must stay visible
    // with redaction ON. And with redaction OFF the body is returned
    // unchanged (the enabled=false short-circuit).
    let body = json!({
        "model": "gpt-5",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": "the secret answer",
                "tool_calls": [{
                    "id": "call_abc",
                    "type": "function",
                    "function": {"name": "lookup", "arguments": "{\"q\":\"secret\"}"}
                }],
            },
            "finish_reason": "tool_calls",
        }],
        "usage": {"prompt_tokens": 7, "completion_tokens": 11, "total_tokens": 18},
    });

    // ON: structural identifiers survive; content + arguments redact.
    let on = redact_prompts_with_flag(&body, true);
    assert_eq!(on["model"], "gpt-5");
    assert_eq!(on["choices"][0]["index"], 0);
    assert_eq!(on["choices"][0]["message"]["role"], "assistant");
    assert_eq!(on["choices"][0]["finish_reason"], "tool_calls");
    assert_eq!(on["usage"]["total_tokens"], 18);
    let tc = &on["choices"][0]["message"]["tool_calls"][0];
    assert_eq!(tc["id"], "call_abc");
    assert_eq!(tc["type"], "function");
    assert_eq!(tc["function"]["name"], "lookup");
    assert_eq!(on["choices"][0]["message"]["content"], "<redacted len=17>");
    assert!(
        tc["function"]["arguments"]
            .as_str()
            .expect("arguments redacted")
            .starts_with("<redacted len=")
    );

    // OFF: input returned unchanged.
    let off = redact_prompts_with_flag(&body, false);
    assert_eq!(off, body);
}

#[test]
fn redact_bedrock_converse_tool_use_input() {
    // Bedrock Converse wire shape: {"toolUse": {"toolUseId":...,
    // "name":..., "input": <Value>}} with NO `type` key on the
    // parent. The Anthropic-shape `type:"tool_use"` arm does not
    // fire here; the dedicated `toolUse` parent-object arm must.
    let body = json!({
        "messages": [{
            "role": "assistant",
            "content": [{
                "toolUse": {
                    "toolUseId": "tooluse_abc",
                    "name": "calc",
                    "input": {"x": 1, "expr": "secret expression"}
                }
            }]
        }],
    });
    let got = redact_prompts_with_flag(&body, true);
    let tu = &got["messages"][0]["content"][0]["toolUse"];
    // Structural fields preserved.
    assert_eq!(tu["toolUseId"], "tooluse_abc");
    assert_eq!(tu["name"], "calc");
    // Input redacted wholesale.
    assert_eq!(tu["input"], json!({"redacted": true}));
}

#[test]
fn redact_openai_responses_refusal_replaced() {
    // OpenAI Responses Refusal block carries safety-flag text
    // derived from the user's prompt; must be redacted.
    let body = json!({
        "id": "resp_abc",
        "model": "gpt-5",
        "output": [{
            "type": "message",
            "role": "assistant",
            "content": [
                {"type": "output_text", "text": "answer"},
                {"type": "refusal", "refusal": "I cannot help with that secret"},
            ],
        }],
        "usage": {"prompt_tokens": 5, "completion_tokens": 10, "total_tokens": 15},
    });
    let got = redact_prompts_with_flag(&body, true);
    // Structural preservation.
    assert_eq!(got["id"], "resp_abc");
    assert_eq!(got["model"], "gpt-5");
    assert_eq!(got["usage"]["total_tokens"], 15);
    assert_eq!(got["output"][0]["content"][1]["type"], "refusal");
    // Redactions.
    assert_eq!(got["output"][0]["content"][0]["text"], "<redacted len=6>");
    assert!(
        got["output"][0]["content"][1]["refusal"]
            .as_str()
            .expect("refusal redacted")
            .starts_with("<redacted len=")
    );
}

#[test]
fn redact_bedrock_converse_tool_result_json_and_text() {
    // Bedrock Converse tool result: {"toolResult": {"toolUseId":...,
    // "content": [{"json": <arbitrary Value>} | {"text":...}]}}.
    // Both the json sub-value AND the text sub-value carry tool-
    // returned data that may echo prompt-derived content.
    let body = json!({
        "messages": [{
            "role": "user",
            "content": [{
                "toolResult": {
                    "toolUseId": "tooluse_abc",
                    "content": [
                        {"json": {"result": "secret structured payload"}},
                        {"text": "secret text result"}
                    ]
                }
            }]
        }],
    });
    let got = redact_prompts_with_flag(&body, true);
    let tr = &got["messages"][0]["content"][0]["toolResult"];
    assert_eq!(tr["toolUseId"], "tooluse_abc");
    assert_eq!(tr["content"][0]["json"], json!({"redacted": true}));
    // The text leaf is redacted exactly once (by the generic per-key
    // sweep on recursion, NOT by the toolResult parent handler that
    // would otherwise double-redact and lose the original char count).
    assert_eq!(tr["content"][1]["text"], "<redacted len=18>");
}

#[test]
fn redact_bedrock_converse_reasoning_redacted_content_replaced() {
    // Bedrock Converse `reasoningContent` carries either
    // `reasoningText.{text,signature}` (covered by the generic `text`
    // sweep) or `redactedContent` (an opaque AWS-redacted byte blob
    // derived from the prompt). The opaque variant must not flow
    // verbatim into a routectl trace log.
    let body = json!({
        "output": {
            "message": {
                "role": "assistant",
                "content": [
                    {"reasoningContent": {"reasoningText": {
                        "text": "thinking out loud",
                        "signature": "abc123"
                    }}},
                    {"reasoningContent": {"redactedContent": "BASE64SAFETYBYTES"}},
                ]
            }
        }
    });
    let got = redact_prompts_with_flag(&body, true);
    let parts = &got["output"]["message"]["content"];
    // reasoningText.text covered by generic sweep.
    assert_eq!(
        parts[0]["reasoningContent"]["reasoningText"]["text"],
        "<redacted len=17>"
    );
    // signature is not redacted (operator triage signal -- AWS
    // round-trips it for thinking continuity, not user content).
    assert_eq!(
        parts[0]["reasoningContent"]["reasoningText"]["signature"],
        "abc123"
    );
    // redactedContent collapsed to opaque marker.
    assert_eq!(
        parts[1]["reasoningContent"]["redactedContent"],
        json!({"redacted": true})
    );
}

#[test]
fn redact_openai_image_url_data_uri_replaced() {
    // OpenAI Chat Completions image_url shape:
    // `{type:"image_url", image_url:{url:"data:image/png;base64,..."}}`.
    // The data URI carries base64 image bytes (potentially MB).
    let data_uri = format!("data:image/png;base64,{}", "A".repeat(2000));
    let body = json!({
        "messages": [{
            "role": "user",
            "content": [
                {"type": "image_url", "image_url": {"url": data_uri}},
            ],
        }],
    });
    let got = redact_prompts_with_flag(&body, true);
    let url_val = &got["messages"][0]["content"][0]["image_url"]["url"];
    assert!(
        url_val
            .as_str()
            .expect("data URI redacted")
            .starts_with("<redacted len=")
    );
}

#[test]
fn redact_openai_image_url_https_passes_through() {
    // Plain https URL is not user content; must NOT be redacted.
    let body = json!({
        "messages": [{
            "role": "user",
            "content": [
                {"type": "image_url", "image_url": {"url": "https://example.com/img.png"}},
            ],
        }],
    });
    let got = redact_prompts_with_flag(&body, true);
    assert_eq!(
        got["messages"][0]["content"][0]["image_url"]["url"],
        "https://example.com/img.png"
    );
}

/// A string `url`, or a string member whose name ends in `_url` or `Url`, that
/// holds a data URI is hidden past 256 bytes, however its scheme is spelled and
/// whatever blanks a URL parser drops from it. An address stays at any length.
#[test]
fn redact_a_data_uri_under_a_member_that_names_an_address() {
    let uri = |len: usize| format!("{:A<len$}", "data:image/png;base64,");
    let address = format!("https://example.com/{}/report.pdf", "a".repeat(400));
    let values = [
        ("data uri at the limit", uri(256), uri(256)),
        (
            "data uri past the limit",
            uri(257),
            "<redacted len=257>".into(),
        ),
        (
            "scheme in another case",
            uri(257).replace("data:", "DaTA:"),
            "<redacted len=257>".into(),
        ),
        (
            "blanks before a scheme in another case",
            format!("{:A<257}", "\u{1} \t\nDaTA:image/png;base64,"),
            "<redacted len=257>".into(),
        ),
        (
            "tab and line breaks inside the scheme, at the limit",
            format!("{:A<256}", "d\ta\rt\na\t:image/png;base64,"),
            format!("{:A<256}", "d\ta\rt\na\t:image/png;base64,"),
        ),
        (
            "tab and line breaks inside the scheme, past the limit",
            format!("{:A<257}", "d\ta\rt\na\t:image/png;base64,"),
            "<redacted len=257>".into(),
        ),
        (
            "blanks before a long address",
            format!(" \t{address}"),
            format!(" \t{address}"),
        ),
        ("long address", address.clone(), address),
    ];
    type Body = fn(&str) -> serde_json::Value;
    let bodies: [(&str, Body); 10] = [
        ("chat image", |v| {
            json!({"messages": [{"role": "user", "content": [
                {"type": "image_url", "image_url": {"url": v, "detail": "low"}}]}]})
        }),
        ("responses image", |v| {
            json!({"input": [{"type": "message", "role": "user", "content": [
                {"type": "input_image", "image_url": v, "detail": "low"}]}]})
        }),
        ("image, camel case", |v| {
            json!({"messages": [{"role": "user", "content": [
                {"type": "image", "imageUrl": v, "detail": "low"}]}]})
        }),
        ("responses file", |v| {
            json!({"input": [{"type": "message", "role": "user", "content": [
                {"type": "input_file", "file_url": v}]}]})
        }),
        ("responses audio", |v| {
            json!({"input": [{"type": "message", "role": "user", "content": [
                {"type": "input_audio", "audio_url": v}]}]})
        }),
        ("document", |v| {
            json!({"messages": [{"role": "user", "content": [
                {"type": "document_url", "document_url": v}]}]})
        }),
        ("image in a responses tool output", |v| {
            json!({"input": [{"type": "function_call_output", "call_id": "call_1", "output": [
                {"type": "input_image", "image_url": v}]}]})
        }),
        ("image in the content of a tool result", |v| {
            json!({"messages": [{"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_1", "content": [
                    {"type": "input_image", "image_url": v}]}]}]})
        }),
        ("screenshot", |v| {
            json!({"input": [{"type": "computer_call_output", "call_id": "call_1",
                "output": {"type": "computer_screenshot", "image_url": v}}]})
        }),
        (
            "mask of an image tool",
            |v| json!({"tools": [{"type": "image_generation", "input_image_mask": {"image_url": v}}]}),
        ),
    ];
    for (body_name, body) in bodies {
        for (value_name, value, shown) in &values {
            let sent = body(value);

            assert_eq!(
                redact_prompts_with_flag(&sent, true),
                body(shown),
                "{body_name}: {value_name}"
            );
            assert_eq!(
                redact_prompts_with_flag(&sent, false),
                sent,
                "{body_name}: {value_name}, redaction off"
            );
        }
    }
}

#[test]
fn redact_the_data_of_an_audio_block() {
    let body = |data: &str| {
        json!({"messages": [{"role": "user", "content": [
            {"type": "input_audio", "input_audio": {"data": data, "format": "wav"}}]}]})
    };
    let sent = body(&"A".repeat(256));

    assert_eq!(
        redact_prompts_with_flag(&sent, true),
        body("<redacted len=256>")
    );
    assert_eq!(redact_prompts_with_flag(&sent, false), sent);
}

/// An argument the model gives a tool goes with the rest of them, whatever its
/// name.
#[test]
fn redact_a_tool_argument_named_like_an_address_with_the_others() {
    let body = |input: serde_json::Value| {
        json!({"messages": [{"role": "assistant", "content": [
            {"type": "tool_use", "id": "toolu_1", "name": "attach", "input": input}]}]})
    };

    for value in ["https://example.com/a.wav", "data:audio/wav;base64,QUJD"] {
        assert_eq!(
            redact_prompts_with_flag(&body(json!({"audio_url": value})), true),
            body(json!({"redacted": true}))
        );
    }
}

/// What says which file, image or page a request means, and in which form,
/// stays, and so does the schema of a property named like an address.
#[test]
fn redact_leaves_addresses_ids_and_formats_visible() {
    let text = json!({"type": "string", "description": "d"});
    let schema = json!({"type": "object", "required": ["image_url", "audio_url"],
        "properties": {"image_url": text, "file_url": text, "audio_url": text,
            "document_url": text}});
    for body in [
        json!({"messages": [{"role": "user", "content": [
            {"type": "image", "source": {"type": "url", "url": "https://example.com/a.png"}},
            {"type": "document", "source": {"type": "url",
                "url": "https://example.com/a.pdf?sig=abc"}},
            {"type": "image", "source": {"type": "file", "file_id": "file_1"}},
            {"type": "search_result", "source": "https://example.com/page"}]}]}),
        json!({"input": [{"type": "message", "role": "user", "content": [
            {"type": "input_file", "file_id": "file_1"},
            {"type": "input_image", "file_id": "file_2", "detail": "high"}]}]}),
        json!({"contents": [{"parts": [{"fileData": {
            "mimeType": "application/pdf", "fileUri": "https://example.com/a.pdf"}}]}]}),
        json!({"output": [{"type": "image_generation_call", "id": "ig_1",
            "output_format": "png", "size": "1024x1024"}]}),
        json!({"tools": [{"type": "file_search", "vector_store_ids": ["vs_1"], "filters": {
            "type": "and", "filters": [
                {"type": "eq", "key": "region", "value": "north"},
                {"type": "in", "key": "year", "value": ["2024", "2025"]}]}}]}),
        json!({"messages": [{"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "toolu_1", "content": [
                {"type": "resource_link", "uri": "file:///docs/a.pdf", "name": "a.pdf",
                    "title": "A", "description": "d", "mimeType": "application/pdf",
                    "size": 9}]}]}]}),
        json!({"messages": [{"role": "user", "content": [
            {"document": {"format": "pdf", "source": {"s3Location": {
                "uri": "s3://example/a.pdf"}}}}]}]}),
        json!({"search_parameters": {"mode": "on", "sources": [
            {"type": "web", "allowed_websites": ["example.com"]},
            {"type": "rss", "links": ["https://example.com/feed"]}]}}),
        json!({"tools": [{"type": "mcp", "server_label": "docs",
            "server_url": "https://example.com/mcp"}]}),
        json!({"messages": [{"role": "user", "content": [
            {"type": "page", "citation_url": "https://example.com/page"}]}]}),
        json!({"tools": [{"name": "attach", "input_schema": schema}]}),
        json!({"tools": [{"type": "function", "name": "attach", "parameters": schema}]}),
    ] {
        assert_eq!(redact_prompts_with_flag(&body, true), body);
    }
}

#[test]
fn truncate_handles_utf8_char_boundary_safely() {
    // serde_json preserves non-ASCII codepoints as multi-byte UTF-8
    // (does NOT escape them as \uXXXX), so a naive byte-slice at
    // the cap can land mid-codepoint and panic. Construct a body
    // whose serialized form has a multi-byte char crossing the
    // cap boundary and assert truncate does not panic.
    // Each emoji is 4 UTF-8 bytes (rocket: F0 9F 9A 80).
    let mut s = String::with_capacity(20_000);
    // 4-byte aligned padding.
    for _ in 0..3000 {
        s.push('a');
    }
    // 4-byte emoji sequence; with a 12000-byte cap and ~3000
    // padding chars before, the cap will fall partway through
    // the emoji bytes.
    for _ in 0..3000 {
        s.push('\u{1F680}'); // rocket
    }
    let body = json!({"messages": [{"role": "user", "content": s}]});
    let got = super::truncate_json_for_log(&body, 12_000);
    assert!(got.contains("[truncated at 12000 bytes]"));
    // The truncated head must be valid UTF-8 (no panic, and the
    // returned String round-trips through char counting).
    let _ = got.chars().count();
}

#[test]
fn truncate_caps_at_max_with_marker() {
    // Body bigger than cap; truncator caps at MAX_TRACE_BODY_BYTES
    // and appends the configured marker. Use a fixed 12 KB cap so the
    // test stays deterministic and survives any operator bump to
    // MAX_TRACE_BODY_BYTES (campaigns occasionally raise the default
    // for full-body debugging).
    let cap = 12 * 1024;
    let big = "x".repeat(2 * cap);
    let body = json!({"messages": [{"role": "user", "content": big}]});
    let got = super::truncate_json_for_log(&body, cap);
    assert!(got.len() <= cap + 64);
    assert!(got.contains(&format!("[truncated at {cap} bytes]")));
}

#[test]
fn truncate_short_body_no_marker() {
    let body = json!({"a": 1});
    let got = super::truncate_json_for_log(&body, super::MAX_TRACE_BODY_BYTES);
    assert_eq!(got, "{\"a\":1}");
    assert!(!got.contains("[truncated"));
}

// ---------------------------------------------------------------------
// structural summary (issue #7)
// ---------------------------------------------------------------------

#[test]
fn extract_structural_summary_extracts_nominal_fields() {
    let body = json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 4096,
        "stream": true,
        "thinking": {"type": "enabled", "budget_tokens": 8192},
        "tool_choice": "auto",
        "anthropic_beta": ["context-1m-2025-08-07", "prompt-cache-1h"],
        "provider_extras": {"context_management": {"type": "default"}, "mcp_servers": []},
        "messages": [{"role": "user", "content": "hi"}],
        "tools": [{"name": "t1"}, {"name": "t2"}],
    });
    let s = super::extract_structural_summary(&body);
    assert_eq!(s.model.as_deref(), Some("claude-sonnet-4-5"));
    assert_eq!(s.max_tokens, Some(4096));
    assert_eq!(s.stream, Some(true));
    assert_eq!(s.thinking_shape.as_deref(), Some("enabled:8192"));
    assert_eq!(s.output_config_effort, None);
    assert_eq!(s.tool_choice_shape.as_deref(), Some("auto"));
    assert_eq!(s.cache_control_count, 0);
    assert_eq!(s.messages_len, 1);
    assert_eq!(s.tools_len, 2);
    assert_eq!(
        s.anthropic_beta,
        vec!["context-1m-2025-08-07", "prompt-cache-1h"]
    );
    // provider_extras keys come back sorted for stable greps.
    assert_eq!(
        s.provider_extras_keys,
        vec!["context_management".to_string(), "mcp_servers".to_string()]
    );
}

#[test]
fn extract_structural_summary_handles_missing_keys() {
    let body = json!({});
    let s = super::extract_structural_summary(&body);
    assert_eq!(s.model, None);
    assert_eq!(s.max_tokens, None);
    assert_eq!(s.stream, None);
    assert_eq!(s.thinking_shape, None);
    assert_eq!(s.output_config_effort, None);
    assert_eq!(s.tool_choice_shape, None);
    assert_eq!(s.cache_control_count, 0);
    assert_eq!(s.messages_len, 0);
    assert_eq!(s.tools_len, 0);
    assert!(s.anthropic_beta.is_empty());
    assert!(s.provider_extras_keys.is_empty());
}

#[test]
fn extract_structural_summary_walks_cache_control_nested() {
    // Three cache_control breakpoints:
    //   - top-level (Anthropic-shape on the request itself)
    //   - one inside messages[0].content[1]
    //   - one inside tools[0]
    let body = json!({
        "cache_control": {"type": "ephemeral"},
        "messages": [{
            "role": "user",
            "content": [
                {"type": "text", "text": "no breakpoint"},
                {"type": "text", "text": "with breakpoint", "cache_control": {"type": "ephemeral"}},
            ],
        }],
        "tools": [{
            "name": "t1",
            "cache_control": {"type": "ephemeral"},
        }],
    });
    let s = super::extract_structural_summary(&body);
    assert_eq!(s.cache_control_count, 3);
}

#[test]
fn extract_structural_summary_omits_budget_tokens() {
    // The raw budget integer is encoded into the discriminator
    // string. The StructuralSummary struct does NOT carry the raw
    // u32 -- the operator's validator wants a single stable string
    // field per shape.
    let body = json!({"thinking": {"type": "enabled", "budget_tokens": 12345}});
    let s = super::extract_structural_summary(&body);
    assert_eq!(s.thinking_shape.as_deref(), Some("enabled:12345"));
    // Verify there is no separate `budget_tokens` field. Compile-time
    // proof: any `s.budget_tokens` access here would not compile.
    // Runtime documentation: the only place the budget value appears
    // is inside the discriminator string.
    let dump = format!("{:?}", s);
    // The discriminator carries the int; no separate int field exposes it.
    assert!(dump.contains("enabled:12345"));
}

#[test]
fn extract_structural_summary_collapses_tool_choice_shapes() {
    for (input, expected) in [
        (json!("auto"), "auto"),
        (json!("none"), "none"),
        (json!("required"), "required"),
        (
            json!({"type": "function", "function": {"name": "x"}}),
            "function:x",
        ),
        // Flat shape (Anthropic / OpenAI Responses).
        (json!({"type": "function", "name": "x"}), "function:x"),
        // Forward-compat unknown object discriminator.
        (json!({"type": "tool"}), "object:tool"),
    ] {
        let body = json!({"tool_choice": input});
        let s = super::extract_structural_summary(&body);
        assert_eq!(
            s.tool_choice_shape.as_deref(),
            Some(expected),
            "tool_choice {body} should collapse to {expected:?}"
        );
    }
}

#[test]
fn extract_structural_summary_adaptive_thinking_pairs_with_effort() {
    let body = json!({
        "thinking": {"type": "adaptive"},
        "output_config": {"effort": "high"},
    });
    let s = super::extract_structural_summary(&body);
    assert_eq!(s.thinking_shape.as_deref(), Some("adaptive:high"));
    assert_eq!(s.output_config_effort.as_deref(), Some("high"));
}

#[test]
fn extract_structural_summary_uses_input_for_responses_shape() {
    // OpenAI Responses ingress carries the conversation in `input`
    // rather than `messages`. The structural extractor counts either.
    let body = json!({
        "input": [
            {"role": "user", "content": "a"},
            {"role": "user", "content": "b"},
        ],
    });
    let s = super::extract_structural_summary(&body);
    assert_eq!(s.messages_len, 2);
}

// ---------------------------------------------------------------------
// header trace helpers (headers_to_json)
// ---------------------------------------------------------------------

#[test]
fn headers_to_json_preserves_order_duplicates_and_lossy_decodes() {
    // The wire shape is an ARRAY of [name, value] pairs, not an
    // object: header ORDER and DUPLICATE names (set-cookie, repeated
    // via) must survive. A JSON object would collapse / reorder them.
    // A non-UTF-8 byte value is lossy-decoded, not dropped.
    let pairs: Vec<(&str, &[u8])> = vec![
        ("set-cookie", b"a=1".as_slice()),
        ("x-order", b"second".as_slice()),
        ("set-cookie", b"b=2".as_slice()),
        ("x-binary", &[0xffu8, 0xfe][..]),
    ];

    let got = super::headers_to_json(pairs);

    let arr = got.as_array().expect("top-level array");
    assert_eq!(arr.len(), 4);
    // Order preserved.
    assert_eq!(arr[0], json!(["set-cookie", "a=1"]));
    assert_eq!(arr[1], json!(["x-order", "second"]));
    // Duplicate set-cookie kept as a distinct, later entry (not
    // collapsed onto the first).
    assert_eq!(arr[2], json!(["set-cookie", "b=2"]));
    // Non-UTF-8 bytes lossy-decoded to the replacement char rather
    // than dropping the header.
    assert_eq!(arr[3][0], "x-binary");
    assert!(
        arr[3][1]
            .as_str()
            .expect("value string")
            .contains('\u{FFFD}')
    );
}

#[test]
fn headers_to_json_value_with_newline_serializes_escaped() {
    // A header value carrying a raw newline (a log-injection attempt)
    // must serialize with an ESCAPED `\n`, never a literal newline, so
    // the compact-string emit in the trace helpers cannot forge a
    // second log line on a text-format subscriber.
    let got = super::headers_to_json([("x-evil", "line1\nline2".as_bytes())]);

    let serialized = serde_json::to_string(&got).expect("serialize");

    assert!(
        !serialized.contains('\n'),
        "raw newline leaked into output: {serialized}"
    );
    assert!(
        serialized.contains("\\n"),
        "newline was not escaped: {serialized}"
    );
}

// ---------------------------------------------------------------------
// header trace gate (pure predicates) + message-string contract
// ---------------------------------------------------------------------

#[test]
fn parse_bool_env_accepts_truthy_spellings_case_insensitively() {
    // The toggle decision behind ROUTECTL_TRACE_HEADERS and
    // ROUTECTL_LOG_REDACT_PROMPTS, isolated from the process-frozen
    // OnceLock so both arms are testable. All four spellings, any
    // case, with surrounding whitespace, are truthy -- and the two
    // toggles agree because they share this fn.
    for v in [
        "1", "true", "TRUE", "True", "yes", "YES", "on", "ON", "  on  ", "\ttrue\n",
    ] {
        assert!(super::parse_bool_env(v), "{v:?} should parse truthy");
    }
}

#[test]
fn parse_bool_env_rejects_everything_else() {
    // Anything outside the truthy set -- empty, "0", near-misses -- is
    // false, so a typo cannot silently enable raw-header logging.
    for v in ["", "0", "false", "no", "off", "onn", "tru", "enable", "2"] {
        assert!(!super::parse_bool_env(v), "{v:?} should parse falsey");
    }
}

#[test]
fn header_trace_should_emit_requires_toggle_and_trace() {
    // The four trace_*_headers emitters fire ONLY when the operator
    // opted in (toggle) AND the subscriber has TRACE on. Toggle off ->
    // no emission at any level; toggle on -> emission tracks TRACE.
    // Pure fn keeps both arms unit-testable without the frozen OnceLock
    // or a shared tracing subscriber.
    assert!(super::header_trace_should_emit(true, true));
    assert!(!super::header_trace_should_emit(true, false));
    assert!(!super::header_trace_should_emit(false, true));
    assert!(!super::header_trace_should_emit(false, false));
}

#[test]
fn header_trace_message_consts_match_capture_script_needles() {
    // These exact strings are the parsing contract with
    // scripts/capture_fixtures.sh::extract_headers. Changing one here
    // without updating the script's needles would silently break
    // fixture capture, so pin all four.
    assert_eq!(super::HDR_MSG_INGRESS, "ingress request headers");
    assert_eq!(super::HDR_MSG_OUTGOING, "outgoing request headers");
    assert_eq!(super::HDR_MSG_UPSTREAM, "upstream response headers");
    assert_eq!(super::HDR_MSG_EGRESS, "egress response headers");
}

#[test]
fn redact_replaces_bearer_authorization_keeps_scheme_prefix() {
    // A live access-token JWT in the `authorization` header must collapse
    // to "Bearer [REDACTED]" so journald / log archives never carry the
    // token (it embeds account_id, email, session_id, jti, plan_type).
    let mut headers = super::headers_to_json([(
        "authorization",
        b"Bearer test-bearer-token-not-real".as_slice(),
    )]);
    super::redact_header_values(&mut headers);
    let pair = &headers.as_array().unwrap()[0].as_array().unwrap();
    assert_eq!(pair[0].as_str(), Some("authorization"));
    assert_eq!(pair[1].as_str(), Some("Bearer [REDACTED]"));
}

#[test]
fn redact_handles_mixed_case_authorization_header_name() {
    // `reqwest::HeaderMap::iter` lowercases names but operator-supplied
    // header_extras and other code paths may pass `Authorization` /
    // `AUTHORIZATION`. Match case-insensitively.
    for name in ["Authorization", "AUTHORIZATION", "authorization"] {
        let mut headers = super::headers_to_json([(name, b"Bearer XYZ".as_slice())]);
        super::redact_header_values(&mut headers);
        let pair = &headers.as_array().unwrap()[0].as_array().unwrap();
        assert_eq!(pair[1].as_str(), Some("Bearer [REDACTED]"));
    }
}

#[test]
fn redact_replaces_bare_x_api_key_with_redacted() {
    // Anthropic-API api keys ride on `x-api-key` rather than the
    // Bearer scheme. Replace with the bare `[REDACTED]` (no scheme to
    // preserve).
    let mut headers = super::headers_to_json([("x-api-key", b"test-api-key-not-real".as_slice())]);
    super::redact_header_values(&mut headers);
    let pair = &headers.as_array().unwrap()[0].as_array().unwrap();
    assert_eq!(pair[0].as_str(), Some("x-api-key"));
    assert_eq!(pair[1].as_str(), Some("[REDACTED]"));
}

#[test]
fn redact_replaces_bare_x_goog_api_key_with_redacted() {
    // Google Gemini api keys ride on `x-goog-api-key`. Like `x-api-key`,
    // there is no Bearer scheme to preserve -- collapse to `[REDACTED]`
    // so an enabled header trace never carries the live Gemini key.
    let mut headers =
        super::headers_to_json([("x-goog-api-key", b"gemini-key-not-real".as_slice())]);
    super::redact_header_values(&mut headers);
    let pair = &headers.as_array().unwrap()[0].as_array().unwrap();
    assert_eq!(pair[0].as_str(), Some("x-goog-api-key"));
    assert_eq!(pair[1].as_str(), Some("[REDACTED]"));
}

#[test]
fn redact_replaces_mitm_seam_nonce_header_with_redacted() {
    // The MITM front-proxy's seam header carries the per-process
    // unguessable nonce (routectl_cli::ingress::MitmSeamNonce) that makes
    // the seam unspoofable -- an enabled ingress header trace must never
    // print it verbatim, or a trace log becomes a way to learn the value.
    let mut headers = super::headers_to_json([(
        "x-routectl-mitm-proxied",
        b"not-the-real-nonce-value".as_slice(),
    )]);
    super::redact_header_values(&mut headers);
    let pair = &headers.as_array().unwrap()[0].as_array().unwrap();
    assert_eq!(pair[0].as_str(), Some("x-routectl-mitm-proxied"));
    assert_eq!(pair[1].as_str(), Some("[REDACTED]"));
}

#[test]
fn redact_preserves_non_secret_headers_verbatim() {
    // Only secret-bearing names are redacted; anthropic-version /
    // anthropic-beta / originator must round-trip unchanged so the
    // fixture-capture pipeline (and the operator triage flow) still
    // sees the real wire values.
    let mut headers = super::headers_to_json([
        ("authorization", b"Bearer secret-jwt".as_slice()),
        ("anthropic-version", b"2023-06-01".as_slice()),
        (
            "anthropic-beta",
            b"context-management-2026-05-29".as_slice(),
        ),
        ("originator", b"codex_cli_rs".as_slice()),
    ]);
    super::redact_header_values(&mut headers);
    let arr = headers.as_array().unwrap();
    assert_eq!(arr[0][1].as_str(), Some("Bearer [REDACTED]"));
    assert_eq!(arr[1][1].as_str(), Some("2023-06-01"));
    assert_eq!(arr[2][1].as_str(), Some("context-management-2026-05-29"));
    assert_eq!(arr[3][1].as_str(), Some("codex_cli_rs"));
}

#[test]
fn redact_handles_authorization_value_without_bearer_prefix() {
    // A non-Bearer `authorization` (e.g. a raw token from a
    // misconfigured upstream) collapses to bare `[REDACTED]` -- we do
    // not want to leak the scheme guess back to the operator.
    let mut headers = super::headers_to_json([("authorization", b"Basic dXNlcjpwYXNz".as_slice())]);
    super::redact_header_values(&mut headers);
    let pair = &headers.as_array().unwrap()[0].as_array().unwrap();
    assert_eq!(pair[1].as_str(), Some("[REDACTED]"));
}

#[test]
fn redact_proxy_authorization_header() {
    // Same redaction surface as `authorization` for proxy-tunneled
    // upstream connections.
    let mut headers =
        super::headers_to_json([("proxy-authorization", b"Bearer proxy-jwt".as_slice())]);
    super::redact_header_values(&mut headers);
    let pair = &headers.as_array().unwrap()[0].as_array().unwrap();
    assert_eq!(pair[1].as_str(), Some("Bearer [REDACTED]"));
}

#[test]
fn redact_is_idempotent_on_already_redacted_value() {
    // A second pass over an already-redacted vector must be a no-op
    // (same value -- still secret-shaped, still matches the rule).
    let mut headers = super::headers_to_json([("authorization", b"Bearer [REDACTED]".as_slice())]);
    super::redact_header_values(&mut headers);
    super::redact_header_values(&mut headers);
    let pair = &headers.as_array().unwrap()[0].as_array().unwrap();
    assert_eq!(pair[1].as_str(), Some("Bearer [REDACTED]"));
}

#[test]
fn redact_x_amz_security_token_mixed_case_redacted() {
    // The SigV4 STS session credential rides on `x-amz-security-token`.
    // Any `x-amz-` header that is NOT signing metadata must redact, and
    // the name match is case-insensitive so a mixed-case header from a
    // signing library still collapses.
    for name in [
        "x-amz-security-token",
        "X-Amz-Security-Token",
        "X-AMZ-SECURITY-TOKEN",
    ] {
        let mut headers = super::headers_to_json([(name, b"FwoGZXIvYXdzEXAMPLE".as_slice())]);
        super::redact_header_values(&mut headers);
        let pair = &headers.as_array().unwrap()[0].as_array().unwrap();
        assert_eq!(
            pair[1].as_str(),
            Some("[REDACTED]"),
            "{name} should redact to bare [REDACTED]"
        );
    }
}

#[test]
fn redact_x_amz_signing_metadata_survives_verbatim() {
    // `x-amz-date` and `x-amz-content-sha256` are non-secret signing
    // metadata an operator needs to triage a SigV4 request; they must
    // survive the `x-amz-` prefix redaction rule verbatim.
    let mut headers = super::headers_to_json([
        ("x-amz-date", b"20260616T000000Z".as_slice()),
        (
            "X-Amz-Content-Sha256",
            b"e3b0c44298fc1c149afbf4c8996fb924".as_slice(),
        ),
        ("x-amz-security-token", b"STSTOKEN".as_slice()),
    ]);
    super::redact_header_values(&mut headers);
    let arr = headers.as_array().unwrap();
    // Assert by header NAME (case-insensitive), not positional index, so
    // the test does not silently pass if header ordering changes.
    let value_for = |name: &str| -> Option<String> {
        arr.iter().find_map(|entry| {
            let pair = entry.as_array()?;
            let n = pair.first()?.as_str()?;
            if n.eq_ignore_ascii_case(name) {
                pair.get(1)?.as_str().map(str::to_string)
            } else {
                None
            }
        })
    };
    assert_eq!(value_for("x-amz-date").as_deref(), Some("20260616T000000Z"));
    assert_eq!(
        value_for("x-amz-content-sha256").as_deref(),
        Some("e3b0c44298fc1c149afbf4c8996fb924")
    );
    // The session credential alongside the metadata still redacts.
    assert_eq!(
        value_for("x-amz-security-token").as_deref(),
        Some("[REDACTED]")
    );
}

#[test]
fn redact_cookie_and_set_cookie_redacted() {
    // Session credentials ride on `cookie` (request echo) and
    // `set-cookie` (response set). Both must redact to the bare marker,
    // case-insensitively, in either direction.
    let mut headers = super::headers_to_json([
        ("set-cookie", b"session=abc123; HttpOnly".as_slice()),
        ("Cookie", b"session=abc123".as_slice()),
    ]);
    super::redact_header_values(&mut headers);
    let arr = headers.as_array().unwrap();
    assert_eq!(arr[0][0].as_str(), Some("set-cookie"));
    assert_eq!(arr[0][1].as_str(), Some("[REDACTED]"));
    assert_eq!(arr[1][0].as_str(), Some("Cookie"));
    assert_eq!(arr[1][1].as_str(), Some("[REDACTED]"));
}

#[test]
fn redact_vendor_named_credential_headers_redacted() {
    // The Azure OpenAI (`api-key`), Cloudflare AI Gateway
    // (`cf-aig-authorization`), and Azure APIM (`ocp-apim-subscription-key`)
    // credentials each ride on their own explicit name and must collapse to
    // the bare marker, case-insensitively, on the pure-proxy forward path.
    for name in [
        "api-key",
        "API-Key",
        "cf-aig-authorization",
        "CF-AIG-Authorization",
        "ocp-apim-subscription-key",
        "Ocp-Apim-Subscription-Key",
    ] {
        let mut headers = super::headers_to_json([(name, b"vendor-secret-not-real".as_slice())]);
        super::redact_header_values(&mut headers);
        let pair = &headers.as_array().unwrap()[0].as_array().unwrap();
        assert_eq!(
            pair[1].as_str(),
            Some("[REDACTED]"),
            "{name} should redact to bare [REDACTED]"
        );
    }
}

#[test]
fn redact_pattern_fallback_catches_unlisted_credential_headers() {
    // Fail-closed: a vendor credential whose name is in NO explicit list
    // still redacts because its name is credential-shaped (contains
    // `secret` / `token`, or ends in `-key`).
    for name in [
        "x-vendor-secret",
        "x-foo-token",
        "x-custom-api-key",
        "x-tenant-session-key",
    ] {
        let mut headers = super::headers_to_json([(name, b"unlisted-cred-not-real".as_slice())]);
        super::redact_header_values(&mut headers);
        let pair = &headers.as_array().unwrap()[0].as_array().unwrap();
        assert_eq!(
            pair[1].as_str(),
            Some("[REDACTED]"),
            "{name} should redact via the credential-name pattern fallback"
        );
    }
}

#[test]
fn redact_pattern_fallback_leaves_benign_headers_verbatim() {
    // The pattern fallback must NOT mask operational headers: `content-type`
    // is not credential-shaped, and `x-claude-code-session-id` carries a
    // correlation id (bare `session`, not a `session-key` credential form)
    // the fixture-capture pipeline needs verbatim.
    let mut headers = super::headers_to_json([
        ("content-type", b"application/json".as_slice()),
        ("x-claude-code-session-id", b"corr-id-visible".as_slice()),
    ]);
    super::redact_header_values(&mut headers);
    let arr = headers.as_array().unwrap();
    assert_eq!(arr[0][0].as_str(), Some("content-type"));
    assert_eq!(arr[0][1].as_str(), Some("application/json"));
    assert_eq!(arr[1][0].as_str(), Some("x-claude-code-session-id"));
    assert_eq!(arr[1][1].as_str(), Some("corr-id-visible"));
}

#[test]
fn redact_visible_allowlist_wins_over_credential_pattern() {
    // The `x-amz-` signing-metadata allowlist is checked before the
    // credential-name pattern, so `x-amz-date` stays verbatim even though a
    // future pattern token could otherwise match; the alongside
    // `x-amz-security-token` still redacts via the `x-amz-` prefix rule.
    let mut headers = super::headers_to_json([
        ("x-amz-date", b"20260730T000000Z".as_slice()),
        (
            "x-amz-content-sha256",
            b"e3b0c44298fc1c149afbf4c8996fb924".as_slice(),
        ),
        ("x-amz-security-token", b"STSTOKEN".as_slice()),
    ]);
    super::redact_header_values(&mut headers);
    let arr = headers.as_array().unwrap();
    assert_eq!(arr[0][1].as_str(), Some("20260730T000000Z"));
    assert_eq!(arr[1][1].as_str(), Some("e3b0c44298fc1c149afbf4c8996fb924"));
    assert_eq!(arr[2][1].as_str(), Some("[REDACTED]"));
}

#[test]
fn redact_signed_jwt_assertion_headers() {
    // Fail-closed for signed-JWT identity assertions: behind Cloudflare
    // Access / Google IAP these carry a replayable signed JWT plus
    // identity claims and must never persist in a trace. Covered by both
    // the explicit name list and the `jwt` / `assertion` pattern tokens.
    for name in [
        "cf-access-jwt-assertion",
        "CF-Access-Jwt-Assertion",
        "x-goog-iap-jwt-assertion",
        "x-vendor-jwt",
        "x-custom-assertion",
    ] {
        let mut headers = super::headers_to_json([(name, b"eyJhbGciOi-not-real".as_slice())]);
        super::redact_header_values(&mut headers);
        let pair = &headers.as_array().unwrap()[0].as_array().unwrap();
        assert_eq!(
            pair[1].as_str(),
            Some("[REDACTED]"),
            "{name} must redact (signed-JWT assertion / identity bearer)"
        );
    }
}

#[test]
fn redact_leaves_ratelimit_token_quota_headers_visible() {
    // OpenAI's operational quota headers carry numeric limits/counts/
    // durations, not secrets; docs/LOGGING.md promises they stay visible.
    // They must survive the `token` substring in the credential pattern.
    let mut headers = super::headers_to_json([
        ("x-ratelimit-limit-tokens", b"30000".as_slice()),
        ("x-ratelimit-remaining-tokens", b"29875".as_slice()),
        ("X-RateLimit-Reset-Tokens", b"6ms".as_slice()),
    ]);
    super::redact_header_values(&mut headers);
    let arr = headers.as_array().unwrap();
    assert_eq!(arr[0][1].as_str(), Some("30000"));
    assert_eq!(arr[1][1].as_str(), Some("29875"));
    assert_eq!(arr[2][1].as_str(), Some("6ms"));
}

#[test]
fn redact_header_value_no_panic_when_byte_7_is_continuation_byte() {
    // Six ASCII digits followed by a 2-byte char places a UTF-8
    // continuation byte at index 7, so a naive `value[..7]` slice would
    // panic on a non-char-boundary. The scheme prefix must be compared
    // over bytes so a crafted header value cannot abort the trace poll.
    let value = "123456\u{00e9}";
    assert_eq!(super::redact_header_value(value), "[REDACTED]");
}

#[test]
fn redact_header_value_no_panic_when_lossy_replacement_char_straddles_7() {
    // Header values arrive via `String::from_utf8_lossy`, which turns any
    // non-UTF-8 byte into U+FFFD (3 bytes). Five ASCII bytes then a U+FFFD
    // put that 3-byte char across index 7 (bytes 5..8), so byte 7 is a
    // continuation byte; the byte-compare must not panic.
    let value = "12345\u{FFFD}x";
    assert_eq!(super::redact_header_value(value), "[REDACTED]");
}

#[test]
fn redact_header_value_bearer_still_redacts_to_scheme_marker() {
    assert_eq!(
        super::redact_header_value("Bearer abc.def"),
        "Bearer [REDACTED]"
    );
}

#[test]
fn redact_header_value_basic_scheme_collapses_to_bare_marker() {
    // The `Basic` scheme is not `Bearer `; it must not keep a scheme
    // prefix and collapses to the bare marker.
    assert_eq!(
        super::redact_header_value("Basic dXNlcjpwYXNz"),
        "[REDACTED]"
    );
}

// ---------------------------------------------------------------------
// sanitize_capped / debug body control-char stripping
// ---------------------------------------------------------------------

#[test]
fn sanitize_capped_strips_control_chars_at_debug_body_cap() {
    // The debug-body path (debug_upstream_error_body) pipes the output
    // of sanitize_upstream_body_with_cap through sanitize_capped so a
    // malicious/compromised upstream cannot forge fake log lines at
    // DEBUG via embedded CR/LF/ANSI escapes (up to 4 KB injection).
    //
    // This test pins three requirements in one pass:
    //   1. CR, LF, ESC are stripped (no log-injection possible).
    //   2. Output length EXCEEDS 256 chars (the 4 KB cap is honored, not
    //      the 256-char sanitize_for_log cap -- proves no silent cap
    //      regression from the refactor).
    //   3. sanitize_for_log still caps at MAX (regression guard for the
    //      sanitize_capped extraction refactor).
    let input = format!("{}\r\n\x1b[31m{}", "A".repeat(300), "B".repeat(50));

    let got = sanitize_capped(&input, MAX_DEBUG_BODY_BYTES);

    // Requirement 1: no control chars survive.
    assert!(!got.contains('\r'), "CR should be stripped from debug body");
    assert!(!got.contains('\n'), "LF should be stripped from debug body");
    assert!(
        !got.contains('\x1b'),
        "ESC should be stripped from debug body"
    );

    // Requirement 2: length exceeds the 256-char sanitize_for_log cap,
    // confirming the 4 KB debug cap is in effect.
    assert!(
        got.chars().count() > 256,
        "sanitize_capped at MAX_DEBUG_BODY_BYTES must NOT cap at 256; got len {}",
        got.chars().count()
    );

    // Requirement 3: sanitize_for_log still caps at MAX (256).
    let short = sanitize_for_log(&input);
    assert_eq!(
        short.chars().count(),
        MAX,
        "sanitize_for_log must still cap at MAX after refactor"
    );
}

#[test]
fn redact_bedrock_inline_source_bytes_redacted() {
    // Bedrock inline image/document blocks carry the base64 payload
    // under `source.bytes`. With redaction on, the long base64 string
    // must collapse to the `<redacted len=N>` marker so it does not
    // leak into the trace log.
    let payload = "QUFB".repeat(100); // long base64-ish string
    let body = json!({
        "messages": [{
            "role": "user",
            "content": [{
                "type": "image",
                "source": {"bytes": payload.clone()}
            }]
        }]
    });
    let got = redact_prompts_with_flag(&body, true);
    let redacted = got["messages"][0]["content"][0]["source"]["bytes"]
        .as_str()
        .expect("source.bytes stays a string");
    assert!(
        redacted.starts_with("<redacted len="),
        "source.bytes should be redacted, got {redacted}"
    );
    assert!(
        !redacted.contains("QUFB"),
        "raw base64 must not survive in source.bytes"
    );
}

#[test]
fn redact_numeric_bytes_outside_source_stays_visible() {
    // A `bytes` field that is NOT a string under a `source` object --
    // e.g. a numeric byte counter -- must stay visible. Proves the
    // redaction is parent-gated, not a blind any-key `bytes` match.
    //
    // The numeric leaf below is a weak negative on its own: a blind any-key
    // `bytes` match would ALSO spare it, since numbers are not redacted. The
    // string leaves are the load-bearing case.
    let long_blob = "Z".repeat(300);
    let body = json!({
        "stats": {"bytes": 1234},
        "meta": {"bytes": "short"},
        // Long string `bytes` leaf NOT under a `source` object.
        "blob": {"bytes": long_blob.clone()},
        // Long string `bytes` leaf at the top level (no parent object key).
        "bytes": long_blob.clone(),
    });
    let got = redact_prompts_with_flag(&body, true);
    assert_eq!(
        got["stats"]["bytes"], 1234,
        "numeric bytes outside source must stay visible"
    );
    assert_eq!(
        got["meta"]["bytes"], "short",
        "short string bytes outside source must stay visible"
    );
    assert_eq!(
        got["blob"]["bytes"], long_blob,
        "long string bytes under non-source parent must stay visible"
    );
    assert_eq!(
        got["bytes"], long_blob,
        "long string bytes at the top level must stay visible"
    );
}

#[test]
fn redact_openai_responses_annotations_collapsed() {
    // POSITIVE: an OpenAI Responses `output_text` block carries
    // `annotations[*]` url_citation entries whose `title`, source
    // `url`, and quoted `text` echo the cited document. None redact
    // under the per-key sweep (no `title` arm; plain https url skips
    // the data-URI-only `url` arm), so the whole `annotations` value
    // must collapse to the opaque marker -- taking title, url, AND
    // quoted text with it.
    let body = json!({
        "type": "output_text",
        "text": "hello",
        "annotations": [{
            "type": "url_citation",
            "title": "SENTINEL_TITLE",
            "url": "https://SENTINEL_URL",
            "text": "SENTINEL_QUOTE",
        }],
    });
    let got = redact_prompts_with_flag(&body, true);
    let serialized = serde_json::to_string(&got).expect("serialize redacted body");
    // Structural assert: the whole annotations value collapses.
    assert_eq!(got["annotations"], json!({"redacted": true}));
    // Sensitive substrings (title, source url, quoted text) must all be
    // gone from the serialized body.
    assert!(
        !serialized.contains("SENTINEL_TITLE"),
        "annotation title survived redaction: {serialized}"
    );
    assert!(
        !serialized.contains("SENTINEL_URL"),
        "annotation source url survived redaction: {serialized}"
    );
    assert!(
        !serialized.contains("SENTINEL_QUOTE"),
        "annotation quoted text survived redaction: {serialized}"
    );
}

#[test]
fn redact_annotations_preserves_sibling_structure() {
    // STRUCTURE-PRESERVATION: in the same block, the sibling
    // structural `type:"output_text"` stays visible and the block-level
    // `text` redacts via its own arm to `<redacted len=N>`.
    let body = json!({
        "type": "output_text",
        "text": "hello",
        "annotations": [{
            "type": "url_citation",
            "title": "SENTINEL_TITLE",
            "url": "https://example.com/source",
            "text": "SENTINEL_QUOTE",
        }],
    });
    let got = redact_prompts_with_flag(&body, true);
    assert_eq!(got["type"], "output_text");
    assert_eq!(got["text"], "<redacted len=5>");
}

#[test]
fn redact_text_block_still_collapses_to_exact_marker() {
    // REGRESSION CANARY: the annotations arm must not perturb a plain
    // top-level `{type:"text", text}` block -- it still redacts to
    // exactly `<redacted len=5>`.
    let body = json!({"type": "text", "text": "hello"});
    let got = redact_prompts_with_flag(&body, true);
    assert_eq!(got["text"], "<redacted len=5>");
}

#[test]
fn redact_audio_transcript_redacted() {
    // POSITIVE: an audio block's `transcript` leaf carries the spoken
    // content transcription -- user content by nature -- so it redacts
    // via the always-redact text-leaf arm regardless of nesting under
    // `input_audio`.
    let body = json!({
        "type": "input_audio",
        "input_audio": {"transcript": "SENTINEL_TRANSCRIPT", "format": "wav"},
    });
    let got = redact_prompts_with_flag(&body, true);
    assert_eq!(
        got["input_audio"]["transcript"], "<redacted len=19>",
        "audio transcript must be redacted as content"
    );
    // The non-content sibling `format` stays visible.
    assert_eq!(got["input_audio"]["format"], "wav");
}

#[test]
fn extract_upstream_message_returns_error_message_verbatim_from_json_envelope() {
    // The primary branch: a standard `{"error":{"message":...}}` upstream
    // body yields the message string verbatim -- operators reading
    // `body_excerpt=` see the clean upstream error, not the JSON envelope.
    let body = r#"{"error":{"message":"Incorrect API key provided","type":"invalid_request_error","code":"invalid_api_key"}}"#;
    assert_eq!(extract_upstream_message(body), "Incorrect API key provided");
}

#[test]
fn extract_upstream_message_falls_back_to_sanitized_body_when_no_error_message() {
    // JSON that parses but carries no `/error/message` pointer must not
    // silently return an empty or sibling value -- it falls back to the
    // sanitized excerpt of the whole body.
    let body = r#"{"detail":"tenant-7 trace","status":503}"#;
    assert_eq!(extract_upstream_message(body), sanitize_upstream_body(body));
}

#[test]
fn extract_upstream_message_falls_back_when_error_message_is_not_a_string() {
    // `error.message` present but non-string (a number here) fails the
    // `as_str` guard, so the helper falls back to the sanitized body
    // rather than stringifying the non-string node.
    let body = r#"{"error":{"message":123}}"#;
    assert_eq!(extract_upstream_message(body), sanitize_upstream_body(body));
}

// ---- sanitize_for_log_with_cap: same filter, caller-chosen ceiling ----

#[test]
fn explicit_cap_filters_control_bytes_exactly_as_the_default_does() {
    // The only difference from `sanitize_for_log` is the ceiling; the
    // control-byte / ANSI substitution must be identical.
    assert_eq!(sanitize_for_log_with_cap("a\r\nb", 512), "a??b");
    assert_eq!(
        sanitize_for_log_with_cap("\x1b[31mred\x1b[0m", 512),
        "?[31mred?[0m"
    );
}

#[test]
fn explicit_cap_admits_a_message_past_the_default_ceiling() {
    // The motivating case: a legitimate operator-facing message longer
    // than MAX must survive whole under a wider cap.
    let long = "a".repeat(MAX + 100);

    assert_eq!(sanitize_for_log(&long).chars().count(), MAX);
    assert_eq!(
        sanitize_for_log_with_cap(&long, 512).chars().count(),
        MAX + 100
    );
}

#[test]
fn explicit_cap_still_truncates_past_its_own_ceiling() {
    // A wider ceiling is still a ceiling: unbounded operator input
    // cannot reach the surface through this helper.
    let long = "a".repeat(600);

    assert_eq!(sanitize_for_log_with_cap(&long, 512).chars().count(), 512);
}

/// The fixture scrub gate (`scripts/scrub-fixture.sh`) carries a REPLICA of
/// this module's header-name credential rules, because it inspects captured
/// header JSON from shell without linking against this crate. A replica
/// drifts silently: `set-cookie`, `cookie`, and `x-routectl-mitm-proxied`
/// were in `REDACT_HEADER_NAMES` and absent from the shell set, so a
/// captured session cookie passed the gate as clean while this module would
/// have redacted it.
///
/// This test reads the shell set out of the script and asserts every name
/// here is covered by it. Parsing the script rather than restating its
/// contents is the point -- a hand-copied expectation would be a third
/// replica free to drift from both.
#[test]
fn scrub_gate_credential_substrings_cover_every_redacted_header_name() {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/scrub-fixture.sh")
        .canonicalize()
        .expect("scrub-fixture.sh must exist: it owns the captured-fixture auth redaction");
    let source = std::fs::read_to_string(&script).expect("scrub-fixture.sh must be readable");

    // The shell script embeds a python tuple literal. Take the region
    // between the opening `CRED_SUBSTRINGS = (` and its closing `)`, then
    // pull every double-quoted item out of it.
    let body = source
        .split_once("CRED_SUBSTRINGS = (")
        .expect("scrub-fixture.sh must declare CRED_SUBSTRINGS")
        .1
        .split_once(')')
        .expect("CRED_SUBSTRINGS must be a closed tuple literal")
        .0;
    let shell_substrings: Vec<&str> = body
        .match_indices('"')
        .map(|(i, _)| i)
        .collect::<Vec<_>>()
        .chunks_exact(2)
        .map(|pair| &body[pair[0] + 1..pair[1]])
        .collect();

    assert!(
        shell_substrings.len() >= 10,
        "extracted only {} substrings from CRED_SUBSTRINGS -- the parse broke, \
         and a silently-empty set would make this test vacuous",
        shell_substrings.len()
    );

    // Positive control for the extraction: a substring known to be present.
    // Without it, a parse that yielded plausible-looking garbage would still
    // satisfy the coverage loop below for the wrong reason.
    assert!(
        shell_substrings.contains(&"authorization"),
        "extraction produced {shell_substrings:?}, which does not contain the \
         `authorization` rule the shell set demonstrably has"
    );

    let uncovered: Vec<&&str> = super::REDACT_HEADER_NAMES
        .iter()
        .filter(|name| {
            let lc = name.to_ascii_lowercase();
            // Mirrors is_secret_name in the shell script: the `x-amz-`
            // prefix rule and the `-key` suffix rule cover names no
            // substring matches.
            if lc.starts_with("x-amz-") || lc.ends_with("-key") {
                return false;
            }
            !shell_substrings.iter().any(|s| lc.contains(s))
        })
        .collect();

    assert!(
        uncovered.is_empty(),
        "scripts/scrub-fixture.sh would NOT redact {uncovered:?}, but this module \
         does. A captured fixture holding one of those headers passes the scrub \
         gate as clean. Add a covering substring to CRED_SUBSTRINGS in that script."
    );
}

/// Bodies and texts of an error, and what is left of each when its words are
/// hidden.
#[test]
fn hidden_error_text_keeps_labels_and_gives_lengths() {
    let long = "x".repeat(crate::MAX_ERROR_BODY_BYTES + 1);
    let rows = [
        (
            "labels",
            r#"{"error":{"type":"a_b","code":7,"param":"messages[0].x","status":"S","message":"hi you"}}"#.to_owned(),
            r#"{"error":{"code":7,"message":"<redacted len=6>","param":"messages[0].x","status":"S","type":"a_b"}}"#.to_owned(),
        ),
        (
            "a label with words in it",
            r#"{"type":"hi you","code":"a/b","param":""}"#.to_owned(),
            r#"{"code":"<redacted len=3>","param":"<redacted len=0>","type":"<redacted len=6>"}"#.to_owned(),
        ),
        (
            "a name with words in it",
            r#"{"detail":{"hi you":1,"type":"t"}}"#.to_owned(),
            r#"{"detail":{"redacted":true}}"#.to_owned(),
        ),
        (
            "labels of the faults a body lists",
            r#"{"detail":[{"type":"t1","msg":"hi"}],"errors":[{"code":"c1","status":"s1"}]}"#.to_owned(),
            r#"{"detail":[{"msg":"<redacted len=2>","type":"t1"}],"errors":[{"code":"c1","status":"s1"}]}"#.to_owned(),
        ),
        (
            "labels of the faults an error lists",
            r#"{"error":{"__type":"t0","details":[{"@type":"a.b/c","param":"p1","n":3}]}}"#.to_owned(),
            r#"{"error":{"__type":"t0","details":[{"@type":"<redacted len=5>","n":3,"param":"p1"}]}}"#.to_owned(),
        ),
        (
            "an echoed input",
            r#"{"detail":[{"type":"t1","input":{"code":"zq","status":"zq","type":"zq","param":"zq"}}]}"#.to_owned(),
            r#"{"detail":[{"input":{"code":"<redacted len=2>","param":"<redacted len=2>","status":"<redacted len=2>","type":"<redacted len=2>"},"type":"t1"}]}"#.to_owned(),
        ),
        (
            "an echoed input, one level deeper",
            r#"{"error":{"type":"t1","input":{"args":{"code":"zq","errors":[{"type":"zq"}]}}}}"#.to_owned(),
            r#"{"error":{"input":{"args":{"code":"<redacted len=2>","errors":[{"type":"<redacted len=2>"}]}},"type":"t1"}}"#.to_owned(),
        ),
        (
            "an echoed list, and a list in a list",
            r#"{"input":[{"type":"zq"}],"errors":[[{"type":"zq"}]]}"#.to_owned(),
            r#"{"errors":[[{"type":"<redacted len=2>"}]],"input":[{"type":"<redacted len=2>"}]}"#.to_owned(),
        ),
        (
            "labels of the one fault a body gives as an object",
            r#"{"detail":{"code":"c1","message":"hi"},"details":{"type":"t1"},"errors":{"param":"p1"}}"#.to_owned(),
            r#"{"detail":{"code":"c1","message":"<redacted len=2>"},"details":{"type":"t1"},"errors":{"param":"p1"}}"#.to_owned(),
        ),
        (
            "labels of the one fault an error gives as an object",
            r#"{"error":{"detail":{"code":"c1"},"details":{"type":"t1","message":"hi"},"errors":{"status":"s1"}}}"#.to_owned(),
            r#"{"error":{"detail":{"code":"c1"},"details":{"message":"<redacted len=2>","type":"t1"},"errors":{"status":"s1"}}}"#.to_owned(),
        ),
        (
            "an echoed input in a fault given as an object",
            r#"{"detail":{"type":"t1","input":{"code":"zq","status":"zq","type":"zq","param":"zq"}},"error":{"errors":{"code":"c1","input":{"args":{"code":"zq","status":"zq","type":"zq","param":"zq"}}}}}"#.to_owned(),
            r#"{"detail":{"input":{"code":"<redacted len=2>","param":"<redacted len=2>","status":"<redacted len=2>","type":"<redacted len=2>"},"type":"t1"},"error":{"errors":{"code":"c1","input":{"args":{"code":"<redacted len=2>","param":"<redacted len=2>","status":"<redacted len=2>","type":"<redacted len=2>"}}}}}"#.to_owned(),
        ),
        (
            "faults below a fault given as an object",
            r#"{"detail":{"error":{"type":"zq"},"errors":[{"type":"zq"}],"details":{"type":"zq"}}}"#.to_owned(),
            r#"{"detail":{"details":{"type":"<redacted len=2>"},"error":{"type":"<redacted len=2>"},"errors":[{"type":"<redacted len=2>"}]}}"#.to_owned(),
        ),
        (
            "labels of a body that is a list",
            r#"[{"error":{"code":400,"status":"S1","message":"hi"}},{"type":"t1","message":"hi"}]"#.to_owned(),
            r#"[{"error":{"code":400,"message":"<redacted len=2>","status":"S1"}},{"message":"<redacted len=2>","type":"t1"}]"#.to_owned(),
        ),
        (
            "an echoed input in a body that is a list",
            r#"[{"type":"t1","input":{"code":"zq","status":"zq","type":"zq","param":"zq"}},{"error":{"code":"c1","input":{"args":{"code":"zq","status":"zq","type":"zq","param":"zq"}}}}]"#.to_owned(),
            r#"[{"input":{"code":"<redacted len=2>","param":"<redacted len=2>","status":"<redacted len=2>","type":"<redacted len=2>"},"type":"t1"},{"error":{"code":"c1","input":{"args":{"code":"<redacted len=2>","param":"<redacted len=2>","status":"<redacted len=2>","type":"<redacted len=2>"}}}}]"#.to_owned(),
        ),
        (
            "faults further down in a body that is a list",
            r#"[{"detail":{"type":"zq"},"errors":[{"type":"zq"}],"error":{"type":"t1","details":[{"type":"zq"}]}},{"error":[{"type":"zq"}]}]"#.to_owned(),
            r#"[{"detail":{"type":"<redacted len=2>"},"error":{"details":[{"type":"<redacted len=2>"}],"type":"t1"},"errors":[{"type":"<redacted len=2>"}]},{"error":[{"type":"<redacted len=2>"}]}]"#.to_owned(),
        ),
        (
            "a list in a body that is a list",
            r#"[[{"type":"zq","error":{"type":"zq"}}]]"#.to_owned(),
            r#"[[{"error":{"type":"<redacted len=2>"},"type":"<redacted len=2>"}]]"#.to_owned(),
        ),
        ("a list of texts", r#"["hi","\u00e9"]"#.to_owned(), r#"["<redacted len=2>","<redacted len=1>"]"#.to_owned()),
        ("plain text", "hi you".to_owned(), "<redacted len=6>".to_owned()),
        ("nothing", String::new(), String::new()),
        ("a page", "<html>hi</html>".to_owned(), "<html error page, 15 bytes>".to_owned()),
        ("a page's marker", "<html error page, 15 bytes>".to_owned(), "<html error page, 15 bytes>".to_owned()),
        ("cut JSON", r#"{"a":"hi"#.to_owned(), "(json body, 8 bytes, not excerpted)".to_owned()),
        ("a JSON marker", "(json body, 8 bytes, not excerpted)".to_owned(), "(json body, 8 bytes, not excerpted)".to_owned()),
        ("like a marker", "(json body, hi bytes, not excerpted)".to_owned(), "<redacted len=36>".to_owned()),
        ("long text", long.clone(), format!("<redacted len={}>", long.len())),
    ];
    for (row, text, expected) in rows {
        assert_eq!(super::hide_error_text(&text), expected, "{row}");
    }
}

/// The form a client reads never depends on the knob, so nothing prompt-like
/// is hidden in it.
#[test]
fn the_carried_form_of_an_error_body_keeps_prompt_text() {
    let body = r#"{"input":{"content":"words"}}"#;
    assert_eq!(crate::redact_error_body_text(body), body);
}

/// Replies that hold words of an error or pages, and what is left of each when
/// the words are hidden.
fn replies_with_words() -> Vec<(&'static str, serde_json::Value, serde_json::Value)> {
    vec![
        (
            "an error, with an input it echoes",
            json!({"choices": [{"error": {"code": "c1", "message": "zq words", "input": {"type": "zq"}}}]}),
            json!({"choices": [{"error": {"code": "c1", "message": "<redacted len=8>",
                "input": {"type": "<redacted len=2>"}}}]}),
        ),
        (
            "a whole reply of type error",
            json!({"type": "error", "note": "zq words"}),
            json!({"type": "error", "note": "<redacted len=8>"}),
        ),
        (
            "listed errors",
            json!({"errors": [{"code": "c1", "message": "zq words"}, "zq words"]}),
            json!({"errors": [{"code": "c1", "message": "<redacted len=8>"}, "<redacted len=8>"]}),
        ),
        (
            "a refusal",
            json!({"stop_details": {"type": "refusal", "category": "cyber", "code": "zq",
                "explanation": "zq words"}}),
            json!({"stop_details": {"type": "refusal", "category": "cyber",
                "code": "<redacted len=2>", "explanation": "<redacted len=8>"}}),
        ),
        (
            "a Gemini ending",
            json!({"candidates": [{"finishReason": "SAFETY", "finishMessage": "zq words"}],
                "promptFeedback": {"blockReason": "OTHER", "blockReasonMessage": "zq words"}}),
            json!({"candidates": [{"finishReason": "SAFETY", "finishMessage": "<redacted len=8>"}],
                "promptFeedback": {"blockReason": "OTHER",
                    "blockReasonMessage": "<redacted len=8>"}}),
        ),
        (
            "listed images",
            json!({"images": [{"origin_url": "https://a.test/q", "height": 4}]}),
            json!({"images": [{"origin_url": "<redacted len=16>", "height": 4}]}),
        ),
        (
            "listed pages",
            json!({"web_search": [{"title": "zq words", "link": "https://a.test/q"}]}),
            json!({"web_search": [{"title": "<redacted len=8>", "link": "<redacted len=16>"}]}),
        ),
        (
            "a tool with a property named error",
            json!({"tools": [{"type": "function", "name": "n", "parameters": {
                "properties": {"error": {"type": "string", "title": "Error"}}}}]}),
            json!({"tools": [{"type": "function", "name": "n", "parameters": {
                "properties": {"error": {"type": "string", "title": "Error"}}}}]}),
        ),
    ]
}

/// What the two traces of a reply, the provider's and the client's, show.
fn traced_twice(reply: &serde_json::Value) -> Vec<String> {
    let events = routectl_testkit::capture_events(|| {
        crate::trace_upstream_success_body("kind", "p", reply);
        crate::trace_egress_body("openai", reply);
    });
    let bodies = events.iter().filter_map(|e| e.field("body"));
    bodies.map(str::to_owned).collect()
}

#[test]
fn both_reply_traces_hide_error_words_and_pages_with_prompt_redaction_on() {
    routectl_testkit::child_process::in_child(
        module_path!(),
        "both_reply_traces_hide_error_words_and_pages_with_prompt_redaction_on",
        &[("ROUTECTL_LOG_REDACT_PROMPTS", "1".to_owned())],
        |_| {
            let mut wrong = Vec::new();
            for (row, reply, hidden) in replies_with_words() {
                let shown = traced_twice(&reply);
                if shown != [hidden.to_string(), hidden.to_string()] {
                    wrong.push(format!("{row}: {shown:?}"));
                }
            }
            assert!(wrong.is_empty(), "{wrong:#?}");
        },
    );
}

#[test]
fn both_reply_traces_show_a_reply_as_it_is_with_prompt_redaction_off() {
    routectl_testkit::child_process::in_child(
        module_path!(),
        "both_reply_traces_show_a_reply_as_it_is_with_prompt_redaction_off",
        &[],
        |_| {
            for (row, reply, _) in replies_with_words() {
                let whole = reply.to_string();
                assert_eq!(traced_twice(&reply), [whole.clone(), whole], "{row}");
            }
        },
    );
}
