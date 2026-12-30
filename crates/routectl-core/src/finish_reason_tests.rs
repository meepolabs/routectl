use super::*;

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
