//! Gemini `streamGenerateContent` SSE state machine.
//!
//! With `?alt=sse` the streaming endpoint emits a sequence of
//! `data: {GenerateContentResponse}` events. Each event is a PARTIAL
//! response whose `candidates[0].content.parts` carry incremental text,
//! thought (reasoning), and/or functionCall content; the final event(s)
//! carry `finishReason` and `usageMetadata`. This module translates that
//! event sequence into canonical `ChatChunk`s, mirroring the
//! openai_responses SSE drain:
//!
//!   - one opening role chunk (emitted on the first event),
//!   - per-part text / reasoning / tool-call delta chunks,
//!   - a terminal chunk carrying `finish_reason` + usage when a
//!     `finishReason` lands.
//!
//! Contract shift: a chunk is terminal ONLY when it carries a
//! `finishReason`. `usageMetadata` placement is model/version dependent
//! and may appear on non-terminal chunks (cumulative or interim), so its
//! presence does NOT imply termination -- consumers must not assume it
//! does. The latest observed usage is carried forward and folded into the
//! terminal chunk.
//!
//! Reference: <https://ai.google.dev/api/generate-content>

use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use routectl_core::{
    ChatChunk, Error, ReasoningDetail, ReasoningDetailKind, ReplyDefect, Result, Role,
    UpstreamMeta, UsageInputSource,
    schema::{ChunkChoice, ChunkDelta, UsageDelta},
};

use super::GEMINI_FORMAT;
use super::response::map_finish_reason;
use super::types::{GenerateContentResponse, ResponsePart, UsageMetadata};

/// Per-stream cap on the number of distinct functionCall blocks the
/// state machine will assign an index to. A legitimate turn emits a
/// small handful of tool calls; an adversarial upstream could stream
/// thousands to drive unbounded `next_call_index` growth and flood the
/// downstream tool_calls array. 4096 is well above any legitimate
/// breadth. Mirrors the openai_responses `MAX_OUTPUT_BLOCKS` guard.
pub(super) const MAX_OUTPUT_BLOCKS: u32 = 4096;

/// Persistent state across all SSE events for one streaming response.
#[derive(Debug, Default)]
pub struct GeminiStreamState {
    /// Response id (Gemini's `responseId`), threaded onto every chunk.
    response_id: String,
    /// Returned model id (`modelVersion`).
    model: String,
    /// Emitted once, before any content deltas.
    role_emitted: bool,
    /// Dense counter for OpenAI-shape `tool_calls[].index`.
    next_call_index: u32,
    /// Per-response tool-call id prefix, minted at the first functionCall.
    /// Gemini sends no call id, and an index alone repeats every turn, so a
    /// client correlating results by id would pair a result with an earlier
    /// turn's call.
    call_id_prefix: Option<String>,
    /// Dense counter for `reasoning_details[].index`.
    next_detail_index: u32,
    /// Sticky: set once any functionCall part is seen, so the terminal
    /// chunk maps to `tool_calls` even if the finishReason says STOP.
    saw_function_call: bool,
    /// Set once a terminal chunk has fired (on a `finishReason`, or on a
    /// prompt-level block with no candidate). Guards against a trailing
    /// usage-only event emitting a second terminal chunk or post-terminal
    /// content.
    terminal_emitted: bool,
    /// Latest `usageMetadata` observed on any event, terminal or not.
    /// Folded into the terminal chunk when the finishReason event lacks
    /// its own usage; the latest write wins, so a terminal event's own
    /// usage supersedes an interim value with no double-count.
    cached_usage: Option<UsageMetadata>,
}

impl GeminiStreamState {
    /// Process one partial `GenerateContentResponse`. Returns zero-or-more
    /// chunks to forward.
    pub(crate) fn parse_event(
        &mut self,
        provider_id: &str,
        event: GenerateContentResponse,
    ) -> Result<Vec<ChatChunk>> {
        let mut chunks = Vec::new();

        if let Some(id) = event.response_id.as_deref()
            && !id.is_empty()
        {
            self.response_id = id.to_string();
        }
        if let Some(model) = event.model_version.as_deref()
            && !model.is_empty()
        {
            self.model = model.to_string();
        }

        // Once the stream has terminated, ignore any trailing events
        // (e.g. a usage-only keepalive after the finishReason event) so
        // we never emit a second terminal chunk or post-terminal content.
        if self.terminal_emitted {
            return Ok(chunks);
        }

        if !self.role_emitted {
            self.role_emitted = true;
            chunks.push(self.role_chunk());
        }

        let candidate = event.candidates.into_iter().next();
        let finish_reason_raw = candidate
            .as_ref()
            .and_then(|c| c.finish_reason.clone())
            .filter(|r| is_terminal_reason(r));
        let has_candidate = candidate.is_some();
        let prompt_block = event
            .prompt_feedback
            .as_ref()
            .and_then(|pf| pf.block_reason.as_deref())
            .filter(|r| is_terminal_reason(r))
            .map(str::to_string);

        if let Some(cand) = candidate {
            let parts = cand.content.map(|c| c.parts).unwrap_or_default();
            for part in &parts {
                chunks.extend(self.part_chunks(provider_id, part));
            }
        }

        // usageMetadata placement is model/version dependent and can be
        // cumulative or interim, so stash the latest value rather than
        // treating its arrival as terminal. The latest write wins, so a
        // terminal event's own usage supersedes an interim value.
        let event_reported_usage = event.usage_metadata.is_some();
        if let Some(usage) = event.usage_metadata {
            self.cached_usage = Some(usage);
        }

        // Terminal ONLY on a finishReason. The terminal chunk folds in the
        // cached usage (which already reflects a terminal event's own value
        // when present, since latest-write wins) -- so a split
        // usage-interim / finishReason-terminal shape does not lose the
        // count, and a self-usage terminal is not double-counted.
        if finish_reason_raw.is_some() {
            self.terminal_emitted = true;
            let usage = self.cached_usage.take();
            let finish = map_finish_reason(finish_reason_raw.as_deref(), self.saw_function_call);
            if finish.as_deref() == Some("content_filter") {
                tracing::debug!(
                    provider = %provider_id,
                    surface = "stream",
                    origin = "candidate_finish",
                    block_reason = finish_reason_raw.as_deref().unwrap_or_default(),
                    "gemini: candidate blocked on 200 surface"
                );
            }
            chunks.push(self.terminal_chunk(finish, usage, event_reported_usage));
        } else if !has_candidate && let Some(reason) = prompt_block {
            // Prompt-level block: no finishReason and no candidate, but
            // promptFeedback.blockReason is present.
            self.terminal_emitted = true;
            let usage = self.cached_usage.take();
            tracing::debug!(
                provider = %provider_id,
                surface = "stream",
                origin = "prompt_feedback",
                block_reason = %routectl_core::upstream_text_for_log(&reason),
                "gemini: prompt blocked on 200 surface"
            );
            chunks.push(self.terminal_chunk(
                Some("content_filter".to_string()),
                usage,
                event_reported_usage,
            ));
        }

        Ok(chunks)
    }

    /// Called when the transport ended before any terminal event (see
    /// [`is_terminal_event`]). Whether usage had arrived tells a cut reply
    /// apart from one that stopped before any accounting.
    pub(crate) fn on_eos(&self, provider_id: &str) {
        tracing::warn!(
            provider = %provider_id,
            had_cached_usage = self.cached_usage.is_some(),
            "gemini: stream ended without a finishReason"
        );
    }

    fn part_chunks(&mut self, provider_id: &str, part: &ResponsePart) -> Vec<ChatChunk> {
        let mut out = Vec::new();
        let is_thought = part.thought == Some(true);

        if let Some(text) = &part.text {
            if is_thought {
                out.push(self.reasoning_chunk(text, part.thought_signature.as_deref()));
            } else if !text.is_empty() {
                out.push(self.text_chunk(text.clone()));
            }
        }

        if let Some(fc) = &part.function_call {
            self.saw_function_call = true;
            if self.next_call_index >= MAX_OUTPUT_BLOCKS {
                tracing::debug!(
                    provider = %provider_id,
                    cap = MAX_OUTPUT_BLOCKS,
                    "gemini: functionCall beyond cap; skipping"
                );
                return out;
            }
            let call_index = self.next_call_index;
            self.next_call_index += 1;
            let args_str = serde_json::to_string(&fc.args).unwrap_or_else(|_| "{}".to_string());
            let signature = part.thought_signature.as_deref().filter(|s| !s.is_empty());
            out.push(self.tool_chunk(&fc.name, call_index, args_str, signature));
        }

        out
    }

    // ------------------------------------------------------------------
    // Chunk constructors
    // ------------------------------------------------------------------

    fn role_chunk(&self) -> ChatChunk {
        self.chunk_with_delta(ChunkDelta {
            role: Some(Role::Assistant),
            ..Default::default()
        })
    }

    fn text_chunk(&self, text: String) -> ChatChunk {
        self.chunk_with_delta(ChunkDelta {
            content: Some(text),
            ..Default::default()
        })
    }

    fn reasoning_chunk(&mut self, text: &str, signature: Option<&str>) -> ChatChunk {
        let detail_index = self.next_detail_index;
        self.next_detail_index += 1;
        let mut payload = json!({ "text": text });
        if let Some(sig) = signature {
            payload["thought_signature"] = json!(sig);
        }
        let detail = ReasoningDetail {
            kind: ReasoningDetailKind::Text,
            id: None,
            format: Some(GEMINI_FORMAT.to_string()),
            index: Some(detail_index),
            payload,
        };
        self.chunk_with_delta(ChunkDelta {
            reasoning: Some(text.to_string()),
            reasoning_details: vec![detail],
            ..Default::default()
        })
    }

    fn tool_chunk(
        &mut self,
        name: &str,
        call_index: u32,
        args: String,
        signature: Option<&str>,
    ) -> ChatChunk {
        let prefix = self
            .call_id_prefix
            .get_or_insert_with(|| format!("call_{}", Uuid::now_v7().simple()));
        let id = format!("{prefix}_{call_index}");
        let mut tool_call_delta: Value = json!({
            "index": call_index,
            "id": id,
            "type": "function",
            "function": {"name": name, "arguments": args}
        });
        // A native Gemini-3 functionCall carries its thoughtSignature on the
        // part; preserve it on the tool-call delta with the same key and
        // placement the non-stream path uses (response.rs), so a streamed call
        // round-trips to replay as native rather than being misclassified as
        // foreign and wrongly given the skip-validation sentinel.
        if let Some(sig) = signature {
            tool_call_delta["thought_signature"] = json!(sig);
        }
        self.chunk_with_delta(ChunkDelta {
            tool_calls: Some(vec![tool_call_delta]),
            ..Default::default()
        })
    }

    /// Build the terminal chunk from an already-mapped canonical
    /// `finish_reason` and the folded-in usage. The reason mapping happens
    /// at the call site so both the candidate-finish and prompt-block
    /// terminal paths share this constructor.
    /// `own_usage` is whether the terminal event itself carried the usage;
    /// otherwise the folded-in value is an interim report carried over.
    fn terminal_chunk(
        &self,
        finish: Option<String>,
        usage_meta: Option<UsageMetadata>,
        own_usage: bool,
    ) -> ChatChunk {
        let usage = usage_meta.map(|m| usage_delta(&m));
        let source = if own_usage {
            UsageInputSource::ExplicitFinal
        } else {
            UsageInputSource::InterimCarry
        };
        let upstream_meta = usage
            .as_ref()
            .map(|_| UpstreamMeta::from_usage_input_source(source));
        ChatChunk {
            id: self.response_id.clone(),
            model: self.model.clone(),
            choices: vec![ChunkChoice {
                index: 0,
                delta: ChunkDelta::default(),
                finish_reason: finish,
                matched_stop_sequence: None,
            }],
            usage,
            opaque_events: Vec::new(),
            upstream_meta,
        }
    }

    fn chunk_with_delta(&self, delta: ChunkDelta) -> ChatChunk {
        ChatChunk {
            id: self.response_id.clone(),
            model: self.model.clone(),
            choices: vec![ChunkChoice {
                index: 0,
                delta,
                finish_reason: None,
                matched_stop_sequence: None,
            }],
            usage: None,
            opaque_events: Vec::new(),
            upstream_meta: None,
        }
    }
}

/// Whether `event` ends the response: a candidate `finishReason`, or a
/// prompt-level block on an event with no candidate. Gemini's SSE has no
/// end-of-stream event, so this is the only proof a stream was not cut;
/// it mirrors the two terminal branches of `parse_event`.
pub fn is_terminal_event(event: &GenerateContentResponse) -> bool {
    match event.candidates.first() {
        Some(candidate) => candidate
            .finish_reason
            .as_deref()
            .is_some_and(is_terminal_reason),
        None => event
            .prompt_feedback
            .as_ref()
            .and_then(|pf| pf.block_reason.as_deref())
            .is_some_and(is_terminal_reason),
    }
}

/// Whether a `finishReason` / `blockReason` value ends the response. The
/// proto default (`FINISH_REASON_UNSPECIFIED`, `BLOCK_REASON_UNSPECIFIED`)
/// and an empty string are what an unset enum serializes as, not a reason.
fn is_terminal_reason(reason: &str) -> bool {
    !reason.is_empty() && !reason.ends_with("_UNSPECIFIED")
}

/// Map Gemini `usageMetadata` to a canonical streaming `UsageDelta`.
fn usage_delta(meta: &UsageMetadata) -> UsageDelta {
    UsageDelta {
        prompt_tokens: Some(meta.prompt_token_count),
        completion_tokens: Some(meta.candidates_token_count),
        total_tokens: Some(meta.total_token_count),
        reasoning_tokens: (meta.thoughts_token_count > 0).then_some(meta.thoughts_token_count),
        cache_read_input_tokens: meta.cached_content_token_count,
        ..Default::default()
    }
}

/// Parse one raw `data:` SSE payload into a partial `GenerateContentResponse`.
/// A parse error returns `Err(Error::Streaming)` so the stream terminates --
/// a malformed event on the streaming surface is not recoverable. An event
/// carrying a populated top-level `error` object returns `Err(Error::Upstream)`
/// instead: every `GenerateContentResponse` field is serde-default, so such an
/// event would otherwise decode as an empty success.
pub fn parse_data_line(provider_id: &str, data: &str) -> Result<GenerateContentResponse> {
    let bad_json = |e: serde_json::Error, defect| {
        Error::stream_rejected(
            format!("gemini provider `{provider_id}`: bad SSE json: {e}"),
            defect,
        )
    };
    let val: Value = serde_json::from_str(data).map_err(|e| {
        let defect = ReplyDefect::in_json::<Value>(data.as_bytes(), &e);
        bad_json(e, defect)
    })?;
    if let Some(err) = detect_in_band_error(provider_id, &val) {
        return Err(err);
    }
    GenerateContentResponse::deserialize(&val)
        .map_err(|e| bad_json(e, ReplyDefect::in_value::<GenerateContentResponse>(&val)))
}

/// Map a Gemini error object (`{"error":{"code":..,"message":..,"status":..}}`)
/// delivered inside an HTTP-200 stream to `Error::Upstream`, lifting the same
/// `error.status` / `error.code` classifier the non-streaming error path
/// carries. A `null` or empty-object `error` is not an error: some gateways
/// attach one to every healthy event.
fn detect_in_band_error(provider_id: &str, val: &Value) -> Option<Error> {
    let err = val.get("error")?;
    if err.is_null() || err.as_object().is_some_and(serde_json::Map::is_empty) {
        return None;
    }
    let status = crate::http_client::in_band_error_status(err.get("code"));
    let said = err.get("message").and_then(Value::as_str);
    let message = said.unwrap_or("upstream error in stream").to_string();
    let own_bytes = if said.is_none() { message.len() } else { 0 };
    let (upstream_type, upstream_code) = crate::upstream_error::lift_nested_status_tokens(val);
    Some(
        Error::upstream_full(
            provider_id,
            status,
            message,
            None,
            upstream_type,
            upstream_code,
        )
        .with_own_words(own_bytes),
    )
}

#[cfg(test)]
#[path = "sse_tests.rs"]
mod tests;
