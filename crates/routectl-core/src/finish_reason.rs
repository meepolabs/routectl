//! What a canonical finish reason stands for, for every reader that does not
//! take a provider's own word as it is.

/// The OpenAI finish reason nearest to a stop reason of Claude or Bedrock
/// that the provider parsers pass through as it is; `None` for a reason with
/// no near one (`pause_turn`) and for any other value.
pub fn nearest_openai_finish_reason(reason: &str) -> Option<&'static str> {
    match reason {
        "refusal" | "guardrail_intervened" | "content_filtered" => Some("content_filter"),
        "model_context_window_exceeded" => Some("length"),
        _ => None,
    }
}

/// The fixed word a log line and an error give for a canonical finish reason,
/// so that neither quotes the provider: `other` for one with no word here.
pub fn finish_reason_word(reason: &str) -> &'static str {
    // `nearest_openai_finish_reason` reads a full context window as `length`,
    // the nearest thing a render can write. It is not the output limit: the
    // request may still fit another model.
    if reason == "model_context_window_exceeded" {
        return "context_window";
    }
    match nearest_openai_finish_reason(reason).unwrap_or(reason) {
        "content_filter" => "content_filter",
        "length" => "length",
        "stop" => "stop",
        "tool_calls" => "tool_calls",
        _ => "other",
    }
}

/// Whether a canonical finish reason ends a reply because the model refused,
/// a filter blocked it or it reached the output limit. Such an ending is the
/// provider's answer even when the reply holds nothing.
pub fn is_refused_or_cut(reason: &str) -> bool {
    matches!(finish_reason_word(reason), "content_filter" | "length")
}

#[cfg(test)]
#[path = "finish_reason_tests.rs"]
mod tests;
