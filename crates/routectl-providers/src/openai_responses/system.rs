//! Canonical system content -> Responses `instructions` translation.
//!
//! The Responses API has no first-class system role: the system prompt is
//! a top-level `instructions` string. Two canonical surfaces feed it: the
//! top-level `req.system` first, then the text of each `Role::System`
//! message in the leading run (every system turn before the first turn of
//! any other role; see [`routectl_core::leading_system_turn_count`]), in
//! message order. A system turn after that run is an instruction at its
//! position, not part of the system prompt: it rides `input[]` in place as a
//! `system` or `developer` item, so changing it never changes
//! `instructions`. A leading system message that stays in place (a non-text
//! part, or unmodeled members) is not an entry either: it rides `input[]` in
//! place, and so does every system turn the Responses ingress left in
//! `messages` ([`SystemTurns`] is the rule). Each block, message and part is
//! one entry, and entries join with `"\n\n"` (one blank line) so boundaries
//! stay visible to the model while the field stays a flat string. A
//! multi-part system message joins its own parts with `"\n"`.
//!
//! Lossy seam: per-block `cache_control` markers cannot ride the
//! Responses wire (no Anthropic-style prompt cache surface here yet),
//! so we drop at DEBUG level. The caller's request_id will be on the span
//! emitted by the Provider's `complete()` instrumentation, so the
//! debug event is correlated automatically. The request orchestrator owns
//! that class's per-request counter over every marked surface, so this
//! module logs the system surface without counting it again.
//!
//! Withholding seam: the Claude Code billing/attribution block is stripped
//! from both surfaces before flatten because OpenAI is a third-party
//! upstream that must not receive the client fingerprint. The wire would
//! carry the text, so the loss is routectl's own choice and rides the
//! policy-action counter rather than the drop counter.

use routectl_core::{
    ChatRequest, Message, MessageContent, RequestProvenance, SystemContent,
    leading_system_turn_count,
};

use crate::translation_drop_metrics::{
    ClientFingerprintStripTally, record_translation_policy_action,
};

/// The separator between system entries in `instructions`.
const ENTRY_SEPARATOR: &str = "\n\n";

/// Which system turns of a request join `instructions`. Every other one rides
/// `input[]` at its position.
#[derive(Debug, Clone, Copy)]
pub(super) struct SystemTurns {
    /// How many turns at the start of `messages` may join.
    liftable: usize,
}

impl SystemTurns {
    /// The Responses ingress has already moved each leading turn that can move
    /// into `system`, so none it left in `messages` joins. That holds after a
    /// repair took off the member such a turn was kept for: its content no
    /// longer tells that it was kept.
    pub(super) fn of(provenance: RequestProvenance, messages: &[Message]) -> Self {
        let liftable = if provenance == RequestProvenance::ResponsesIngress {
            0
        } else {
            leading_system_turn_count(messages)
        };
        Self { liftable }
    }

    /// Whether the text of `message`, at `index` in `messages`, joins
    /// `instructions`.
    pub(super) fn joins_instructions(self, index: usize, message: &Message) -> bool {
        index < self.liftable && !message.stays_in_place()
    }
}

/// Build the `instructions` field for the Responses API from both canonical
/// system surfaces. Returns `None` when neither carries content so the
/// caller emits the empty string the server reads as "no system prompt".
///
/// Every withhold is recorded into `fingerprint`; the caller flushes it once
/// per request, outside every fallible step of its assembly.
pub(super) fn translate_system(
    req: &ChatRequest,
    fingerprint: &mut ClientFingerprintStripTally,
) -> Option<String> {
    let mut system_withheld = false;
    let top_level = flatten_filtered_system(req, &mut system_withheld);
    // Withheld by routectl, not by the wire: the Responses `instructions`
    // string would carry the block's text fine, and OpenAI is a third-party
    // upstream that must not receive the client fingerprint it holds. Shares
    // the class literal with the other egresses that strip the same content --
    // one operator-facing label per action, keyed apart by lane. The pin names
    // the single-source test: a both-sources request sets the shared tally
    // from the sibling site too.
    // TRANSLATION-DROP: policy-action class=client_fingerprint_stripped test=the_billing_strip_counts_one_policy_action_for_the_request
    if system_withheld {
        fingerprint.record();
        tracing::debug!(
            "openai-responses egress: Claude Code billing/attribution system block dropped",
        );
    }

    let mut message_withheld = false;
    let from_messages = system_role_entries(req, &mut message_withheld);
    // The second site of the one policy action above, sharing its tally.
    // TRANSLATION-DROP: policy-action class=client_fingerprint_stripped test=a_fingerprint_only_in_a_system_role_message_is_withheld_and_counted
    if message_withheld {
        fingerprint.record();
        tracing::debug!(
            "openai-responses egress: Claude Code billing/attribution block dropped from a \
             system-role message",
        );
    }

    let entries: Vec<String> = top_level.into_iter().chain(from_messages).collect();
    if entries.is_empty() {
        None
    } else {
        Some(entries.join(ENTRY_SEPARATOR))
    }
}

/// Record the withhold `messages::build_input` makes from a system-authority
/// turn forwarded in place: a leading system turn that does not join
/// `instructions` ([`SystemTurns`]), a later `system` or `developer` turn, or a
/// `developer` turn the Anthropic ingress left as `Role::Other`. Kept apart
/// from [`translate_system`] because that tally decides the `/instructions`
/// declaration, and this withhold edits `input[]`, never `instructions`, so
/// the caller runs it after declaring `instructions`.
pub(super) fn record_in_place_turn_withhold(
    req: &ChatRequest,
    fingerprint: &mut ClientFingerprintStripTally,
) {
    let turns = SystemTurns::of(req.routectl_internal.provenance, &req.messages);
    let withheld = req
        .messages
        .iter()
        .enumerate()
        .filter(|&(index, message)| !turns.joins_instructions(index, message))
        .any(|(_, message)| crate::system_filter::system_message_carries_billing_block(message));
    // A third site of the same policy action, sharing its tally.
    // TRANSLATION-DROP: policy-action class=client_fingerprint_stripped test=a_fingerprint_only_in_a_developer_turn_is_withheld_from_responses_and_counted
    if withheld {
        fingerprint.record();
        tracing::debug!(
            "openai-responses egress: Claude Code billing/attribution block dropped from a \
             system or developer turn kept in place",
        );
    }
}

/// Count the request's fingerprint withhold, if any. Called once per request
/// by the orchestrator, outside every fallible step of its assembly, so a
/// request whose whole system was the fingerprint -- or that withheld it and
/// then failed -- still counts against the denominator that already counted
/// it.
pub(super) fn flush_fingerprint_tally(fingerprint: &ClientFingerprintStripTally) {
    if fingerprint.stripped() {
        record_translation_policy_action(super::LANE, "client_fingerprint_stripped");
    }
}

/// Flatten the canonical system into `instructions` with the Claude Code
/// billing/attribution block removed, setting `withheld` when a block was
/// removed. Every `None` return here is an absent-or-blank system, not a
/// failure; the caller owns the record so no early return can skip it.
fn flatten_filtered_system(req: &ChatRequest, withheld: &mut bool) -> Option<String> {
    let s = req.system.as_ref()?;
    let filtered = crate::system_filter::strip_billing_attribution(s, withheld)?;
    match &filtered {
        SystemContent::Text(t) if t.trim().is_empty() => None,
        SystemContent::Text(t) => Some(t.clone()),
        SystemContent::Blocks(blocks) => {
            warn_on_cache_control_loss(blocks);
            let combined: Vec<String> = blocks
                .iter()
                .filter(|b| !b.text.trim().is_empty())
                .map(|b| b.text.clone())
                .collect();
            if combined.is_empty() {
                None
            } else {
                Some(combined.join(ENTRY_SEPARATOR))
            }
        }
    }
}

/// One entry per system turn of `req` that joins `instructions` and keeps
/// legitimate text after the billing/attribution strip, in message order. The
/// strip runs per part before the parts of one message are joined, so a
/// fingerprint part cannot hide behind legitimate text at the leading position
/// the predicate tests.
///
/// A turn that does not join ([`SystemTurns`]) rides in place as an input item
/// (see `messages::build_input`), so it contributes no entry and is not screened
/// here: `withheld` decides the `/instructions` declaration, and that
/// message's withhold is recorded by [`record_in_place_turn_withhold`].
fn system_role_entries(req: &ChatRequest, withheld: &mut bool) -> Vec<String> {
    let turns = SystemTurns::of(req.routectl_internal.provenance, &req.messages);
    req.messages
        .iter()
        .enumerate()
        .filter(|&(index, message)| turns.joins_instructions(index, message))
        .filter(|(_, message)| !matches!(message.content, MessageContent::Null))
        .filter_map(|(_, message)| {
            let parts = crate::system_filter::system_role_texts_stripped(
                std::slice::from_ref(message),
                withheld,
            );
            (!parts.is_empty()).then(|| parts.join("\n"))
        })
        .collect()
}

/// Emit a debug event for each block carrying a `cache_control` marker that
/// will be dropped on the Responses wire. Operators can raise the log level
/// to DEBUG to see the loss and can either move the prompt to an
/// Anthropic-shape provider or accept the drop.
///
/// Cross-dialect only: the Responses wire models no prompt-cache breakpoint,
/// so its own ingress builds every `SystemBlock` with `cache_control: None`.
/// A marker reaching here came from an Anthropic-shape or OpenAI-shape
/// client. Seed per foundations sec 14, deletion-blocked pending per-lane
/// wire evidence.
///
/// NOT counted here, deliberately. The request orchestrator already records
/// this class once per request over ALL marked surfaces, the system surface
/// included; a second call from this per-block helper would count the same
/// request twice and would count once per marked block rather than once per
/// request. This function owns the surface's DEBUG record only.
/// TRANSLATION-DROP: lane=openai-responses class=cache_control_unsupported test=a_system_only_cache_marker_still_counts_though_the_warn_defers_to_system_rs
fn warn_on_cache_control_loss(blocks: &[routectl_core::SystemBlock]) {
    let dropped = blocks.iter().filter(|b| b.cache_control.is_some()).count();
    if dropped > 0 {
        tracing::debug!(
            dropped_count = dropped,
            "openai-responses: dropping cache_control on system block(s); \
             Responses API has no prompt-cache breakpoint surface yet"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use routectl_core::{ChatRequest, SystemBlock, SystemContent};
    // NOTE: tracing-test's `#[traced_test]` installs a GLOBAL default
    // subscriber; a future test in this crate that calls
    // `set_global_default` (instead of the thread-local `with_default`)
    // would pre-empt these `logs_contain` / `logs_assert` checks into
    // false-passes. Keep new log-asserting tests on `#[traced_test]`.
    use tracing_test::traced_test;

    /// The `(openai-responses, client_fingerprint_stripped)` policy-action
    /// counter, read through the public snapshot. Zero before its first bump.
    fn fingerprint_strip_count() -> u64 {
        crate::translation_drop_metrics::translation_policy_action_snapshot()
            .into_iter()
            .find(|e| {
                e.lane == "openai-responses" && e.policy_class == "client_fingerprint_stripped"
            })
            .map_or(0, |e| e.action_count)
    }

    /// Drive the system translation the way the orchestrator does: one tally,
    /// flushed once after the build.
    fn translate_and_flush(req: &ChatRequest) -> Option<String> {
        let mut fingerprint = ClientFingerprintStripTally::default();
        let instructions = translate_system(req, &mut fingerprint);
        flush_fingerprint_tally(&fingerprint);
        instructions
    }

    fn block(text: &str) -> SystemBlock {
        SystemBlock {
            kind: "text".into(),
            text: text.into(),
            cache_control: None,
            citations: None,
            extras: serde_json::Map::new(),
        }
    }

    fn req_with_system(system: SystemContent) -> ChatRequest {
        ChatRequest {
            system: Some(system),
            ..Default::default()
        }
    }

    #[test]
    fn strips_billing_block_before_flattening_blocks() {
        // Arrange: a billing/attribution block (carrying the client
        // fingerprint) sits alongside a real prompt block. OpenAI is a
        // third-party upstream and must not receive the fingerprint.
        let req = req_with_system(SystemContent::Blocks(vec![
            block("x-anthropic-billing-header: v=1; fp=secret"),
            block("you are helpful"),
        ]));

        // Act
        let instructions = translate_and_flush(&req).expect("prompt block survives");

        // Assert: only the real prompt reaches instructions.
        assert_eq!(instructions, "you are helpful");
        assert!(
            !instructions.contains("fp="),
            "fingerprint must not leak: {instructions}"
        );
    }

    #[test]
    fn pure_billing_blocks_collapse_to_none() {
        // Arrange: the only system content is the billing block.
        let req = req_with_system(SystemContent::Blocks(vec![block(
            "x-anthropic-billing-header: v=1; fp=secret",
        )]));

        // Act
        let instructions = translate_and_flush(&req);

        // Assert: nothing survives, so no instructions field.
        assert!(
            instructions.is_none(),
            "a pure-billing system must collapse to None, got: {instructions:?}"
        );
    }

    #[test]
    fn pure_billing_text_system_collapses_to_none() {
        // Arrange: a Text-variant system that is itself the billing block.
        let req = req_with_system(SystemContent::Text(
            "x-anthropic-billing-header: v=1; fp=secret".into(),
        ));

        // Act
        let instructions = translate_and_flush(&req);

        // Assert
        assert!(
            instructions.is_none(),
            "pure-billing Text system must collapse to None, got: {instructions:?}"
        );
    }

    #[traced_test]
    #[test]
    fn pure_billing_fires_dropped_warn_even_when_collapsing_to_none() {
        // Arrange: the only system content is the billing block, so the
        // function collapses to None. The billing-dropped warn must still
        // fire (this is the bug the reorder fixes: the `?` short-circuit
        // previously skipped the warn on exactly this all-billing case).
        let req = req_with_system(SystemContent::Blocks(vec![block(
            "x-anthropic-billing-header: v=1; fp=secret",
        )]));

        // Act
        let instructions = translate_and_flush(&req);

        // Assert: still None, AND the warn fired.
        assert!(
            instructions.is_none(),
            "pure-billing system must collapse to None, got: {instructions:?}"
        );
        assert!(
            logs_contain("billing/attribution system block dropped"),
            "billing-dropped warn must fire even when the system collapses to None"
        );
    }

    /// Pin: a blank canonical system (empty string, whitespace-only, or
    /// blocks whose every text is blank) collapses to None so the
    /// orchestrator emits an empty `instructions` -- the server's
    /// "no system prompt" -- rather than a meaningless blank instruction.
    #[test]
    fn blank_canonical_system_collapses_to_none() {
        for system in [
            SystemContent::Text(String::new()),
            SystemContent::Text("   \n\t ".into()),
            SystemContent::Blocks(vec![block(""), block("  \n")]),
        ] {
            // Arrange
            let req = req_with_system(system);

            // Act
            let instructions = translate_and_flush(&req);

            // Assert
            assert!(
                instructions.is_none(),
                "a blank canonical system must collapse to None, got: {instructions:?}"
            );
        }
    }

    #[test]
    fn flattens_multiple_prompt_blocks_with_blank_line() {
        // Arrange: two non-billing blocks must join with a blank line.
        let req = req_with_system(SystemContent::Blocks(vec![block("first"), block("second")]));

        // Act
        let instructions = translate_and_flush(&req).expect("blocks survive");

        // Assert
        assert_eq!(instructions, "first\n\nsecond");
    }

    /// The counted half of the strip: one request whose system carries the
    /// block bumps the policy-action counter exactly once, and the withheld
    /// text is absent from what reaches `instructions` while its unmarked
    /// sibling survives.
    #[test]
    fn the_billing_strip_counts_one_policy_action_for_the_request() {
        // Arrange: TWO billing blocks in one request. The count is per
        // REQUEST, so two stripped blocks are still one action -- a
        // per-occurrence bump would read 2 here.
        let req = req_with_system(SystemContent::Blocks(vec![
            block("x-anthropic-billing-header: v=1; fp=secret"),
            block("x-anthropic-billing-header: v=2; fp=other"),
            block("you are helpful"),
        ]));

        // Act
        let before = fingerprint_strip_count();
        let instructions = translate_and_flush(&req).expect("the prompt block survives");
        let after = fingerprint_strip_count();

        // Assert: counted once, the fingerprint is gone, the prompt remains.
        assert_eq!(
            after - before,
            1,
            "two stripped blocks in one request are one policy action"
        );
        assert_eq!(instructions, "you are helpful");
        assert!(
            !instructions.contains("fp="),
            "the withheld fingerprint must not reach instructions: {instructions}"
        );
    }

    /// The flush sits outside the fallible flatten, so the request whose whole
    /// system IS the block -- the one path that returns `None` after the strip
    /// -- still reaches the counter. A record placed after that early return
    /// would miss exactly these requests while the lane denominator counted
    /// them, reading the action rate low for the case that strips the most.
    #[test]
    fn a_system_collapsing_to_none_still_counts_the_policy_action() {
        // Arrange
        let req = req_with_system(SystemContent::Blocks(vec![block(
            "x-anthropic-billing-header: v=1; fp=secret",
        )]));

        // Act
        let before = fingerprint_strip_count();
        let instructions = translate_and_flush(&req);
        let after = fingerprint_strip_count();

        // Assert
        assert!(
            instructions.is_none(),
            "a pure-billing system must collapse to None, got: {instructions:?}"
        );
        assert_eq!(
            after - before,
            1,
            "a request whose system collapsed to None still stripped a block"
        );
    }

    /// The positive control on the counter: a system carrying no billing block
    /// leaves the key untouched, so the delta assertions above cannot pass on
    /// a counter that bumps for every request.
    #[test]
    fn a_system_with_no_billing_block_records_no_policy_action() {
        // Arrange
        let req = req_with_system(SystemContent::Blocks(vec![block("you are helpful")]));

        // Act
        let before = fingerprint_strip_count();
        let instructions = translate_and_flush(&req).expect("the prompt survives");
        let after = fingerprint_strip_count();

        // Assert
        assert_eq!(instructions, "you are helpful");
        assert_eq!(after, before, "nothing was stripped, so nothing is counted");
    }
}
