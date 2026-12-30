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

#[cfg(test)]
#[path = "finish_reason_tests.rs"]
mod tests;
