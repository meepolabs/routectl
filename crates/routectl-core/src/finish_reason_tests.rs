use super::*;

/// A refusal, a block and the output limit end a reply that needs no content.
/// A full context window does not: another model may have room for the
/// request, although the renders read it as the output limit.
#[test]
fn a_reason_has_one_fixed_word_and_only_some_end_a_reply_without_content() {
    let rows = [
        ("content_filter", "content_filter", true),
        ("refusal", "content_filter", true),
        ("guardrail_intervened", "content_filter", true),
        ("content_filtered", "content_filter", true),
        ("length", "length", true),
        ("model_context_window_exceeded", "context_window", false),
        ("stop", "stop", false),
        ("tool_calls", "tool_calls", false),
        ("pause_turn", "other", false),
        ("error", "other", false),
        ("some_future_reason", "other", false),
        ("", "other", false),
    ];
    for (reason, word, is_answer) in rows {
        assert_eq!(finish_reason_word(reason), word, "{reason:?}");
        assert_eq!(is_refused_or_cut(reason), is_answer, "{reason:?}");
    }
}

#[test]
fn only_a_claude_or_bedrock_reason_has_a_nearest_openai_one() {
    let rows = [
        ("refusal", Some("content_filter")),
        ("guardrail_intervened", Some("content_filter")),
        ("content_filtered", Some("content_filter")),
        ("model_context_window_exceeded", Some("length")),
        ("pause_turn", None),
        ("stop", None),
        ("length", None),
        ("content_filter", None),
        ("some_future_reason", None),
        ("", None),
    ];
    for (reason, nearest) in rows {
        assert_eq!(nearest_openai_finish_reason(reason), nearest, "{reason:?}");
    }
}
