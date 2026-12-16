//! Canonical `req.system` -> Converse `system: [...]` translation.
//!
//! AWS models the system surface as an array of single-key blocks --
//! `[{text}]` for prompt text and `[..., {cachePoint}]` interleaves for
//! breakpoints. Empty system collapses to None (AWS rejects
//! `system: [{text:""}]` with "minimum length of 1").

use std::borrow::Cow;

use routectl_core::wire_check::{EditKind, EditSite};
use routectl_core::{
    CacheControl, ChatRequest, ContentPart, KnownContentPart, Message, MessageContent,
    leading_system_turn_count,
};

use crate::anthropic_api::request::{lift_legacy_system_stripped, translate_system};
use crate::anthropic_api::types::{AnthropicSystem, AnthropicSystemBlock};

use super::request::ClientFingerprintStripTally;
use super::types::{CachePoint, ConverseContentBlock, ConverseSystemBlock};

/// Count a request whose system-role turn carries a non-text part: its text
/// is lifted into the `system` array by [`build_system`], which carries text
/// blocks only, so its images, documents and forward-compat parts are lost.
/// Called once per request.
/// TRANSLATION-DROP: lane=bedrock-converse class=system_part_unrepresentable test=a_non_text_system_part_is_counted_on_the_converse_lane
pub(super) fn count_dropped_system_parts(req: &ChatRequest) {
    if !crate::system_filter::carries_non_text_system_part(&req.messages) {
        return;
    }
    crate::translation_drop_metrics::record_translation_drop(
        super::LANE,
        "system_part_unrepresentable",
    );
    tracing::debug!(
        model = %routectl_core::sanitize_for_log(&req.model),
        "bedrock-converse egress: non-text parts of a system-role turn dropped; the system \
         array carries text only",
    );
}

/// Count a request whose cache markers carry members routectl does not type
/// (such as `scope`): a `cachePoint` carries a TTL only, and the inert
/// top-level marker in the field bag ships without them, so every one is
/// lost. Declares each at its client pointer. Called once per request.
/// TRANSLATION-DROP: lane=bedrock-converse class=cache_control_members_dropped test=converse_drops_every_cache_marker_member_counts_once_and_declares_each
pub(super) fn count_dropped_marker_members(req: &ChatRequest) {
    use crate::cache_marker_members::{
        MemberStrip, declare_removed, marker_members, removed_names_for_log,
    };
    let members = marker_members(req);
    if members.is_empty() {
        return;
    }
    declare_removed(crate::wire_declare::tap(req), &members, MemberStrip::All);
    crate::translation_drop_metrics::record_translation_drop(
        super::LANE,
        "cache_control_members_dropped",
    );
    tracing::debug!(
        model = %routectl_core::sanitize_for_log(&req.model),
        members = %removed_names_for_log(&members, MemberStrip::All),
        "bedrock-converse egress: cache_control members dropped; a cachePoint carries a TTL only",
    );
}

/// Translate the canonical `system` field into AWS's
/// `Vec<ConverseSystemBlock>`. Reuses
/// `crate::anthropic_api::request::translate_system` to keep typed
/// SystemContent::Blocks parsing in one place; the Anthropic shape's
/// per-block `cache_control` becomes a sibling `{cachePoint}` entry
/// here (Bedrock cache_point semantics).
///
/// The leading run of Role::System messages (every one before the first
/// turn of another role) is the system prompt and is lifted here via
/// `lift_legacy_system_stripped`, so a direct caller sending only
/// `messages: [{role:"system",...}, ...]` keeps its system prompt. A later
/// system turn is an instruction at its position: `messages.rs` carries its
/// text in the adjacent user message, and only the turns it could not place
/// (`lifted_later`, canonical indices) are lifted here, after the leading
/// run. When BOTH a top-level `system` and lifted turns are present,
/// `merge_system_sources` combines them into one `system` array rather than
/// picking one and discarding the other -- see its doc comment for why
/// merge, and in what order.
pub(super) fn build_system(
    req: &ChatRequest,
    lifted_later: &[usize],
    fingerprint: &mut ClientFingerprintStripTally,
) -> Option<Vec<ConverseSystemBlock>> {
    // Drop the Claude Code billing/attribution block before translation:
    // Bedrock is a third-party upstream and must not receive the client
    // fingerprint the block carries.
    let mut billing_dropped = false;
    let filtered_system = req
        .system
        .as_ref()
        // A blank canonical system reads as "no canonical system supplied"
        // (same as None), so it falls through to the Role::System lift
        // rather than suppressing it. Without this, a whitespace-only
        // `system` would ship as `[{text: "   "}]`: accepted by AWS
        // (non-zero length) but a meaningless instruction.
        .filter(|s| !s.is_blank())
        .and_then(|s| crate::system_filter::strip_billing_attribution(s, &mut billing_dropped));
    // Withheld by routectl, not by the wire: the Converse `system` array would
    // carry the block's text fine, and Bedrock is a third-party upstream that
    // must not receive the client fingerprint it holds.
    //
    // ONE CLASS, ONCE PER REQUEST -- not a second class beside the
    // system-role-message strip below, and not a second record. Both strips
    // run the same predicate over the same content and withhold it from the
    // same upstream for the same reason, so they are two SITES of one policy
    // action rather than two actions; the operator reading the counter is
    // asking how often routectl withheld a fingerprint from this lane, and
    // the surface it arrived on does not change that answer. They are also
    // routinely both live on one request: a caller supplying a top-level
    // system AND system-role messages has both merged, so a record per site
    // would count that request twice against a denominator counting it once.
    // The shared tally makes that impossible rather than merely unlikely.
    // The pin names the SINGLE-SOURCE test deliberately: a both-sources test
    // sets the shared tally from the sibling site too, so deleting this
    // record leaves it green. Only a request whose fingerprint is in the
    // top-level system ALONE isolates this site.
    // TRANSLATION-DROP: policy-action class=client_fingerprint_stripped test=a_fingerprint_only_in_the_top_level_system_counts_the_policy_action
    if billing_dropped {
        fingerprint.record();
        tracing::debug!(
            model = %routectl_core::sanitize_for_log(&req.model),
            "bedrock-converse egress: Claude Code billing/attribution system block dropped",
        );
    }
    let primary = filtered_system.as_ref().map(translate_system);
    // The lifted content runs through the SAME billing-attribution strip as
    // the top-level system. Before both sources were merged this lift only
    // ran when no top-level system existed, so an unfiltered lift could not
    // pair a fingerprint with other system content; merging removed that
    // guarantee, and this upstream is third-party either way.
    let mut legacy_billing_dropped = false;
    let legacy = lift_legacy_system_stripped(
        &lifted_turns(req, lifted_later),
        &mut legacy_billing_dropped,
    )
    .as_ref()
    .map(translate_system);
    // The second SITE of the one policy action adjudicated above, sharing its
    // tally so a request stripping on both surfaces still counts once.
    //
    // The pin names the SINGLE-SOURCE test deliberately: a both-sources test
    // sets the shared tally from the other site too, so deleting this record
    // leaves it green. Only a request whose fingerprint is in the message
    // array ALONE isolates this site.
    // TRANSLATION-DROP: policy-action class=client_fingerprint_stripped test=a_fingerprint_only_in_a_system_role_message_counts_the_policy_action
    if legacy_billing_dropped {
        fingerprint.record();
        tracing::debug!(
            model = %routectl_core::sanitize_for_log(&req.model),
            "bedrock-converse egress: Claude Code billing/attribution block \
             dropped from a system-role message",
        );
    }
    let anthropic_system = merge_system_sources(primary, legacy)?;
    let mut out: Vec<ConverseSystemBlock> = Vec::new();
    match anthropic_system {
        AnthropicSystem::Text(t) if t.trim().is_empty() => {
            // Empty system is just absent -- avoid emitting a stray
            // `system: [{text: ""}]` which AWS rejects with
            // "minimum length of 1".
        }
        AnthropicSystem::Text(t) => out.push(ConverseSystemBlock::Text(t)),
        AnthropicSystem::Blocks(blocks) => {
            for b in &blocks {
                // An empty-text system block can't anchor a cachePoint: AWS
                // rejects a `{cachePoint}` with no preceding content block.
                // Skip the whole entry so a verbatim-preserved empty block
                // with cache_control doesn't emit a leading/orphan marker.
                // TRANSLATION-DROP: structural -- a whitespace-only system block carries no instruction text, so skipping it removes no content from the emitted system array
                if b.text.trim().is_empty() {
                    continue;
                }
                out.push(ConverseSystemBlock::Text(b.text.clone()));
                if let Some(cc) = b.cache_control.as_ref() {
                    out.push(ConverseSystemBlock::CachePoint(
                        CachePoint::default_with_ttl(Some(cc.effective_ttl().to_string())),
                    ));
                }
            }
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

/// The system turns `build_system` lifts: the leading run, then each later
/// turn at `lifted_later` that `messages.rs` could not place.
fn lifted_turns<'m>(req: &'m ChatRequest, lifted_later: &[usize]) -> Cow<'m, [Message]> {
    let leading = &req.messages[..leading_system_turn_count(&req.messages)];
    if lifted_later.is_empty() {
        return Cow::Borrowed(leading);
    }
    let later = lifted_later.iter().filter_map(|&i| req.messages.get(i));
    Cow::Owned(leading.iter().chain(later).cloned().collect())
}

/// A later system turn as the user-message blocks it rides in: one text
/// block per non-blank text part, each followed by the `{cachePoint}` its
/// part's cache marker translates to, with the billing/attribution block
/// withheld. `whole` is true when every part of the turn reaches the wire:
/// text parts only, with no citations or unmodeled members, and nothing
/// withheld.
pub(super) struct LaterTurnText {
    pub(super) blocks: Vec<ConverseContentBlock>,
    pub(super) whole: bool,
}

/// Collect a later system turn's blocks for the adjacent user message.
/// Withheld by routectl, not by the wire: a user-message text block would
/// carry the block fine, and this upstream must not receive the client
/// fingerprint. One more site of the lane's one policy action, sharing its
/// tally.
/// TRANSLATION-DROP: policy-action class=client_fingerprint_stripped test=a_fingerprint_only_in_a_later_system_turn_is_withheld_and_counted
pub(super) fn later_turn_text(
    msg: &Message,
    fingerprint: &mut ClientFingerprintStripTally,
) -> LaterTurnText {
    let mut withheld = false;
    let mut blocks = Vec::new();
    for (text, cache_control) in text_parts(&msg.content) {
        if text.trim().is_empty() {
            continue;
        }
        if crate::system_filter::is_billing_attribution_block(text) {
            withheld = true;
            continue;
        }
        blocks.push(ConverseContentBlock::Text {
            text: text.to_string(),
        });
        if let Some(cc) = cache_control {
            blocks.push(ConverseContentBlock::CachePoint {
                cache_point: CachePoint::default_with_ttl(Some(cc.effective_ttl().to_string())),
            });
        }
    }
    if withheld {
        fingerprint.record();
        tracing::debug!(
            "bedrock-converse egress: Claude Code billing/attribution block dropped from a \
             later system-role turn",
        );
    }
    let whole =
        !withheld && !blocks.is_empty() && is_plain_text(&msg.content) && msg.extras.is_empty();
    LaterTurnText { blocks, whole }
}

/// Each text part of `content` with its cache marker, in part order.
fn text_parts(content: &MessageContent) -> Vec<(&str, Option<&CacheControl>)> {
    match content {
        MessageContent::Text(text) => vec![(text.as_str(), None)],
        MessageContent::Null => Vec::new(),
        MessageContent::Parts(parts) => parts
            .iter()
            .filter_map(|part| match part {
                ContentPart::Known(KnownContentPart::Text {
                    text,
                    cache_control,
                    ..
                }) => Some((text.as_str(), cache_control.as_ref())),
                _ => None,
            })
            .collect(),
    }
}

/// Whether every part of `content` reaches a user message whole: a text part
/// with no citations or unmodeled member, whose cache marker (if any) sits on
/// non-blank text that can anchor the `{cachePoint}` it becomes.
fn is_plain_text(content: &MessageContent) -> bool {
    match content {
        MessageContent::Text(_) | MessageContent::Null => true,
        MessageContent::Parts(parts) => parts.iter().all(|part| {
            matches!(
                part,
                ContentPart::Known(KnownContentPart::Text {
                    text,
                    citations: None,
                    cache_control,
                    extras,
                }) if extras.is_empty() && (cache_control.is_none() || !text.trim().is_empty())
            )
        }),
    }
}

/// Count and declare the cache markers on the text of later system turns
/// that `messages.rs` could not place and `build_system` lifts: the lift
/// flattens their text into one system block, which carries no marker, so
/// each marker is lost. Declared at its client pointer; counted once per
/// request under the class the lane's other lost marker content uses.
/// TRANSLATION-DROP: lane=bedrock-converse class=cache_control_members_dropped test=a_cache_marker_on_a_lifted_later_system_turn_is_counted_and_declared
pub(super) fn count_lifted_turn_markers(req: &ChatRequest, lifted: &[usize]) {
    let marked: Vec<(usize, usize)> = lifted
        .iter()
        .filter_map(|&index| req.messages.get(index).map(|msg| (index, msg)))
        .flat_map(|(index, msg)| marked_text_parts(msg).map(move |block| (index, block)))
        .collect();
    if marked.is_empty() {
        return;
    }
    if let Some(tap) = crate::wire_declare::tap(req) {
        for &(index, block) in &marked {
            if let Some(client) = crate::wire_declare::client_message_index(req, index) {
                crate::wire_declare::declare(
                    tap,
                    EditSite::SystemMessageLift,
                    format!("/messages/{client}/content/{block}/cache_control"),
                    EditKind::Remove,
                );
            }
        }
    }
    crate::translation_drop_metrics::record_translation_drop(
        super::LANE,
        "cache_control_members_dropped",
    );
    tracing::debug!(
        model = %routectl_core::sanitize_for_log(&req.model),
        markers = marked.len(),
        "bedrock-converse egress: cache_control dropped from a later system-role turn lifted \
         into the system array",
    );
}

/// Part indices of `msg`'s marked text parts whose text the lift carries:
/// non-blank and not the billing/attribution block.
fn marked_text_parts(msg: &Message) -> impl Iterator<Item = usize> + '_ {
    let parts: &[ContentPart] = match &msg.content {
        MessageContent::Parts(parts) => parts,
        _ => &[],
    };
    parts
        .iter()
        .enumerate()
        .filter_map(|(block, part)| match part {
            ContentPart::Known(KnownContentPart::Text {
                text,
                cache_control: Some(_),
                ..
            }) if !text.trim().is_empty()
                && !crate::system_filter::is_billing_attribution_block(text) =>
            {
                Some(block)
            }
            _ => None,
        })
}

/// Declare each later system turn whose whole content moved into a user
/// message removed at the client's own message index. A turn the client
/// index cannot be resolved for is left undeclared, so the difference stays
/// visible.
pub(super) fn declare_moved_system_turns(req: &ChatRequest, moved: &[usize]) {
    let Some(tap) = crate::wire_declare::tap(req) else {
        return;
    };
    for &index in moved {
        if let Some(client) = crate::wire_declare::client_message_index(req, index) {
            crate::anthropic_api::wire_edits::declare(
                Some(tap),
                EditSite::SystemMessageLift,
                format!("/messages/{client}"),
                EditKind::Remove,
            );
        }
    }
}

/// Combine the top-level canonical `system` translation with the
/// legacy Role::System message lift. Lane: bedrock-converse,
/// construction-time translation.
///
/// Converse's wire `system` field is an ordered array of blocks -- the
/// same shape a canonical `SystemContent::Blocks` produces -- so both
/// sources fit without any structural conflict. A request naming both a
/// top-level `system` and leading Role::System messages carries two
/// distinct system inputs, and the wire shape has room for both, so
/// nothing here needs to be picked over the other and discarded.
///
/// ORDER: the top-level `system` field's blocks come first, the
/// legacy-lifted Role::System text is appended after. The top-level
/// field is the canonical, structured input; the message-array shape
/// is the backwards-compat path for direct callers with no ingress.
/// Ordering the canonical input first matches the precedence a caller
/// supplying it would expect, while still delivering the legacy
/// content to the model instead of discarding it.
fn merge_system_sources(
    primary: Option<AnthropicSystem>,
    legacy: Option<AnthropicSystem>,
) -> Option<AnthropicSystem> {
    match (primary, legacy) {
        (Some(p), Some(l)) => {
            tracing::debug!(
                "bedrock-converse egress: merging top-level system with Role::System \
                 message content; both were present on the same request"
            );
            let mut merged = as_system_blocks(p);
            merged.extend(as_system_blocks(l));
            Some(AnthropicSystem::Blocks(merged))
        }
        (Some(p), None) => Some(p),
        (None, Some(l)) => Some(l),
        (None, None) => None,
    }
}

/// Normalize an `AnthropicSystem` to its block-array form so
/// `merge_system_sources` can concatenate two sources regardless of
/// which variant each one is. A `Text` variant becomes a single block
/// with no cache_control or citations -- the same information a plain
/// string system carries on the wire.
fn as_system_blocks(s: AnthropicSystem) -> Vec<AnthropicSystemBlock> {
    match s {
        AnthropicSystem::Text(t) => vec![AnthropicSystemBlock {
            kind: "text".into(),
            text: t,
            cache_control: None,
            citations: None,
            extras: serde_json::Map::new(),
        }],
        AnthropicSystem::Blocks(b) => b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use routectl_core::{CacheControl, Role, SystemBlock, SystemContent};
    use routectl_testkit::capture_events;

    fn block(text: &str, cc: Option<CacheControl>) -> SystemBlock {
        SystemBlock {
            kind: "text".into(),
            text: text.into(),
            cache_control: cc,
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

    /// Pin: a blank canonical system (empty string, whitespace-only, or
    /// blocks whose every text is blank) produces no `system` array at all.
    /// AWS rejects `system: [{text:""}]` outright; whitespace-only would be
    /// accepted but is a meaningless instruction.
    #[test]
    fn blank_canonical_system_produces_no_system_array() {
        for system in [
            SystemContent::Text(String::new()),
            SystemContent::Text("   \n\t ".into()),
            SystemContent::Blocks(vec![block("", None), block("  \n", None)]),
        ] {
            // Arrange
            let req = req_with_system(system);

            // Act
            let out = build_system(&req, &[], &mut ClientFingerprintStripTally::default());

            // Assert
            assert!(
                out.is_none(),
                "a blank canonical system must produce no system array, got: {out:?}"
            );
        }
    }

    /// An empty-text system block carrying cache_control (preserved verbatim
    /// by the Anthropic ingress) must NOT emit a leading/orphan cachePoint --
    /// AWS rejects a `{cachePoint}` with no preceding content block.
    #[test]
    fn empty_text_block_with_cache_control_emits_no_orphan_cachepoint() {
        // Arrange
        let req = req_with_system(SystemContent::Blocks(vec![block(
            "",
            Some(CacheControl::ephemeral_5m()),
        )]));

        // Act
        let out = build_system(&req, &[], &mut ClientFingerprintStripTally::default());

        // Assert
        assert!(
            out.is_none(),
            "an empty-text block must produce neither Text nor an orphan \
             cachePoint, got: {out:?}"
        );
    }

    /// A non-empty system block with cache_control emits its Text block
    /// followed by the anchored cachePoint -- regression guard that the
    /// orphan fix didn't drop legitimate breakpoints.
    #[test]
    fn non_empty_block_with_cache_control_emits_text_then_cachepoint() {
        // Arrange
        let req = req_with_system(SystemContent::Blocks(vec![block(
            "be helpful",
            Some(CacheControl::ephemeral_5m()),
        )]));

        // Act
        let out = build_system(&req, &[], &mut ClientFingerprintStripTally::default())
            .expect("non-empty system must produce blocks");

        // Assert
        assert_eq!(out.len(), 2, "expected a Text block then a cachePoint");
        assert!(
            matches!(&out[0], ConverseSystemBlock::Text(t) if t == "be helpful"),
            "first block must be the system text, got: {:?}",
            out[0]
        );
        assert!(
            matches!(&out[1], ConverseSystemBlock::CachePoint(_)),
            "cachePoint must follow the anchoring text block, got: {:?}",
            out[1]
        );
    }

    /// A leading empty block (with marker) followed by a real block must
    /// drop only the empty entry; the real block and its cachePoint survive
    /// and no orphan cachePoint leads the array.
    #[test]
    fn empty_block_before_real_block_drops_only_the_empty_entry() {
        // Arrange
        let req = req_with_system(SystemContent::Blocks(vec![
            block("", Some(CacheControl::ephemeral_5m())),
            block("real prompt", Some(CacheControl::ephemeral_1h())),
        ]));

        // Act
        let out = build_system(&req, &[], &mut ClientFingerprintStripTally::default())
            .expect("the real block must survive");

        // Assert
        assert_eq!(out.len(), 2, "only the real block + its cachePoint remain");
        assert!(
            matches!(&out[0], ConverseSystemBlock::Text(t) if t == "real prompt"),
            "the surviving array must start with the real text, got: {:?}",
            out[0]
        );
        assert!(matches!(&out[1], ConverseSystemBlock::CachePoint(_)));
    }

    /// The Claude Code billing/attribution block must be dropped before
    /// the Converse translation; a normal sibling block survives.
    #[test]
    fn billing_block_dropped_keeps_normal_block() {
        // Arrange
        let req = req_with_system(SystemContent::Blocks(vec![
            block("x-anthropic-billing-header: v=1; fp=secret", None),
            block("you are helpful", None),
        ]));

        // Act
        let out = build_system(&req, &[], &mut ClientFingerprintStripTally::default())
            .expect("the normal block must survive");

        // Assert
        assert_eq!(out.len(), 1, "only the normal block survives");
        assert!(
            matches!(&out[0], ConverseSystemBlock::Text(t) if t == "you are helpful"),
            "billing block must be dropped, got: {:?}",
            out[0]
        );
    }

    /// A mid-string occurrence of the prefix is a normal prompt and survives.
    #[test]
    fn mid_string_billing_prefix_is_preserved() {
        // Arrange
        let req = req_with_system(SystemContent::Blocks(vec![block(
            "intro x-anthropic-billing-header: not at start",
            None,
        )]));

        // Act
        let out = build_system(&req, &[], &mut ClientFingerprintStripTally::default())
            .expect("a mid-string block must survive");

        // Assert
        assert_eq!(out.len(), 1);
        assert!(
            matches!(&out[0], ConverseSystemBlock::Text(t) if t == "intro x-anthropic-billing-header: not at start"),
            "a mid-string occurrence must NOT be treated as the billing block, got: {:?}",
            out[0]
        );
    }

    /// Leading whitespace before the prefix still matches; the block is dropped.
    #[test]
    fn billing_block_with_leading_whitespace_is_dropped() {
        // Arrange
        let req = req_with_system(SystemContent::Blocks(vec![
            block("  \n\tx-anthropic-billing-header: v=1", None),
            block("real prompt", None),
        ]));

        // Act
        let out = build_system(&req, &[], &mut ClientFingerprintStripTally::default())
            .expect("the real block must survive");

        // Assert
        assert_eq!(out.len(), 1);
        assert!(
            matches!(&out[0], ConverseSystemBlock::Text(t) if t == "real prompt"),
            "leading-whitespace billing block must still be dropped, got: {:?}",
            out[0]
        );
    }

    fn sys_msg(text: &str) -> Message {
        Message {
            refusal: None,
            role: Role::System,
            content: MessageContent::Text(text.into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }
    }

    /// The headline defect this fixes: a request carrying BOTH a
    /// top-level `system` and a Role::System message must not discard
    /// either. Converse's `system` array has room for both blocks, so
    /// both must survive, top-level first, legacy-lifted content
    /// appended after.
    #[test]
    fn both_top_level_and_role_system_message_are_merged_not_dropped() {
        // Arrange
        let req = ChatRequest {
            system: Some(SystemContent::Text("top-level prompt".into())),
            messages: vec![sys_msg("legacy prompt")].into(),
            ..Default::default()
        };

        // Act
        let mut out = None;
        let events = capture_events(|| {
            out = build_system(&req, &[], &mut ClientFingerprintStripTally::default());
        });
        let out = out.expect("both system sources present must produce a system array");

        // Assert: both texts survive, top-level first.
        assert_eq!(out.len(), 2, "expected both system texts, got: {out:?}");
        assert!(
            matches!(&out[0], ConverseSystemBlock::Text(t) if t == "top-level prompt"),
            "the top-level system must come first, got: {:?}",
            out[0]
        );
        assert!(
            matches!(&out[1], ConverseSystemBlock::Text(t) if t == "legacy prompt"),
            "the legacy-lifted Role::System text must be appended, got: {:?}",
            out[1]
        );
        assert!(
            events.iter().any(|e| e.level == tracing::Level::DEBUG
                && e.message.contains("merging top-level system")),
            "the merge must stay observable through a real tracing event; got: {events:?}"
        );
    }

    /// Positive control: with only a top-level `system` present (no
    /// Role::System messages), no merge happens and no merge log fires --
    /// pins that the merge path is genuinely conditional on both sources
    /// being present, proving the negative-control assertion above would
    /// actually fail if the merge log fired unconditionally.
    #[test]
    fn only_top_level_system_present_emits_no_merge_log() {
        // Arrange
        let req = req_with_system(SystemContent::Text("solo top-level".into()));

        // Act
        let mut out = None;
        let events = capture_events(|| {
            out = build_system(&req, &[], &mut ClientFingerprintStripTally::default());
        });
        let out = out.expect("a top-level system alone must still produce a system array");

        // Assert
        assert_eq!(out.len(), 1);
        assert!(
            !events
                .iter()
                .any(|e| e.message.contains("merging top-level system")),
            "no merge should be logged when only one system source is present: {events:?}"
        );
    }

    /// Positive control: with only a Role::System message present (no
    /// top-level `system`), the legacy lift still runs alone and no merge
    /// log fires -- mirrors `only_top_level_system_present_emits_no_merge_log`
    /// for the other single-source shape.
    #[test]
    fn only_legacy_role_system_message_present_emits_no_merge_log() {
        // Arrange
        let req = ChatRequest {
            messages: vec![sys_msg("solo legacy")].into(),
            ..Default::default()
        };

        // Act
        let mut out = None;
        let events = capture_events(|| {
            out = build_system(&req, &[], &mut ClientFingerprintStripTally::default());
        });
        let out = out.expect("a legacy system message alone must still produce a system array");

        // Assert
        assert_eq!(out.len(), 1);
        assert!(
            matches!(&out[0], ConverseSystemBlock::Text(t) if t == "solo legacy"),
            "the legacy-lifted text must survive, got: {:?}",
            out[0]
        );
        assert!(
            !events
                .iter()
                .any(|e| e.message.contains("merging top-level system")),
            "no merge should be logged when only one system source is present: {events:?}"
        );
    }

    /// The billing/attribution strip must reach BOTH system sources, not
    /// just the top-level one. This pairing is the gap the merge opened:
    /// before it, a system-role message was lifted only when no top-level
    /// system existed, so an unfiltered lift could never pair a client
    /// fingerprint with other system content. Merging removed that
    /// guarantee, and this upstream is third-party either way.
    #[test]
    fn a_billing_block_in_a_system_message_is_stripped_even_when_merging() {
        // Arrange -- both sources present, the fingerprint riding in the
        // message-array half.
        let req = ChatRequest {
            system: Some(SystemContent::Text("top-level prompt".into())),
            messages: vec![
                sys_msg("x-anthropic-billing-header: v=1; fp=abc"),
                sys_msg("legacy prompt"),
            ]
            .into(),
            ..Default::default()
        };

        // Act
        let mut out = None;
        let events = capture_events(|| {
            out = build_system(&req, &[], &mut ClientFingerprintStripTally::default());
        });
        let out = out.expect("both system sources present must produce a system array");

        // Assert -- the fingerprint is gone, the real content on both sides
        // survives, and the strip is reported.
        let rendered = format!("{out:?}");
        assert!(
            !rendered.contains("x-anthropic-billing-header"),
            "the client fingerprint must not reach a third-party upstream, got: {rendered}"
        );
        assert!(
            rendered.contains("top-level prompt") && rendered.contains("legacy prompt"),
            "both real system texts must survive the strip, got: {rendered}"
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| e.level == tracing::Level::DEBUG
                    && e.message.contains("billing/attribution"))
                .count(),
            1,
            "dropping a fingerprint must be reported, got: {events:?}"
        );
    }

    /// The `(bedrock-converse, client_fingerprint_stripped)` policy-action
    /// counter, read through the public snapshot. Zero before its first bump.
    fn fingerprint_strip_count() -> u64 {
        crate::translation_drop_metrics::translation_policy_action_snapshot()
            .into_iter()
            .find(|e| {
                e.lane == "bedrock-converse" && e.policy_class == "client_fingerprint_stripped"
            })
            .map_or(0, |e| e.action_count)
    }

    fn converse_cfg() -> crate::bedrock::BedrockConfig {
        crate::bedrock::BedrockConfig {
            id: "bedrock:test-converse".into(),
            region: "us-west-2".into(),
            model_id: "anthropic.claude-sonnet-4-5".into(),
            api_shape: crate::bedrock::BedrockApiShape::Converse,
            creds: crate::bedrock::BedrockCreds::BearerKey { key: "test".into() },
            user_agent: None,
            header_extras: Vec::new(),
        }
    }

    /// THE ADJUDICATION, pinned. A request whose fingerprint rides BOTH system
    /// sources at once -- the top-level `system` field and a Role::System
    /// message -- is ONE policy action, not two. Both sites strip the same
    /// content under the same rule for the same reason, so they are two sites
    /// of one action; counting each would put this lane's action count above
    /// its request-volume denominator on the shape that trips both, which is
    /// an ordinary claude-code request rather than an exotic one.
    ///
    /// Drives the whole-request translation rather than `build_system` alone,
    /// because the shared tally is flushed there -- the unit under test is the
    /// per-request contract, not one function.
    #[test]
    fn a_fingerprint_on_both_system_sources_counts_one_policy_action() {
        // Arrange -- a fingerprint on each source, plus real content on each
        // so the merge path is genuinely live.
        let req = ChatRequest {
            model: "anthropic.claude-sonnet-4-5".into(),
            system: Some(SystemContent::Blocks(vec![
                block("x-anthropic-billing-header: v=1; fp=secret", None),
                block("top-level prompt", None),
            ])),
            messages: vec![
                sys_msg("x-anthropic-billing-header: v=2; fp=other"),
                sys_msg("legacy prompt"),
            ]
            .into(),
            ..Default::default()
        };

        // Act
        let before = fingerprint_strip_count();
        let out = super::super::request::translate(&converse_cfg(), &req)
            .expect("both system sources present must translate");
        let after = fingerprint_strip_count();

        // Assert -- one action for the request, though two sites stripped.
        assert_eq!(
            after - before,
            1,
            "two strip SITES on one request are one policy action, not two"
        );
        // Positive control on the fixture: both sites really did strip, so the
        // count above is one-of-two rather than one-of-one.
        let rendered = format!("{:?}", out.system);
        assert!(
            !rendered.contains("x-anthropic-billing-header"),
            "neither fingerprint may reach the upstream, got: {rendered}"
        );
        assert!(
            rendered.contains("top-level prompt") && rendered.contains("legacy prompt"),
            "both real system texts must survive the strip, got: {rendered}"
        );
    }

    /// PER-ARM cover for the top-level `system` site, the mirror of the lift
    /// test below. The both-sources test cannot stand in for this one either:
    /// its lift strip sets the shared tally on its own, so deleting THIS
    /// site's record leaves it green. Only a request whose fingerprint rides
    /// the top-level system ALONE -- with clean system-role messages present,
    /// so the sibling site is live but records nothing -- fails when this site
    /// stops recording.
    #[test]
    fn a_fingerprint_only_in_the_top_level_system_counts_the_policy_action() {
        // Arrange -- the message array is clean, so the only strip is the
        // top-level one.
        let req = ChatRequest {
            model: "anthropic.claude-sonnet-4-5".into(),
            system: Some(SystemContent::Text(
                "x-anthropic-billing-header: v=1; fp=secret".into(),
            )),
            messages: vec![sys_msg("legacy prompt")].into(),
            ..Default::default()
        };

        // Act
        let before = fingerprint_strip_count();
        let out = super::super::request::translate(&converse_cfg(), &req)
            .expect("the request must translate");
        let after = fingerprint_strip_count();

        // Assert
        assert_eq!(
            after - before,
            1,
            "the top-level system strip must count exactly one policy action"
        );
        let rendered = serde_json::to_string(&out).expect("the body must serialize");
        assert!(
            !rendered.contains("fp=secret"),
            "the fingerprint must not reach the wire: {rendered}"
        );
    }

    /// PER-ARM cover for the system-role-message lift site. The both-sources
    /// test above cannot stand in for this one: its top-level strip sets the
    /// shared tally on its own, so deleting the lift site's record leaves that
    /// test green. Only a request whose fingerprint rides the message array
    /// ALONE -- with a clean top-level system present -- fails when the lift
    /// site stops recording.
    #[test]
    fn a_fingerprint_only_in_a_system_role_message_counts_the_policy_action() {
        // Arrange -- the top-level system is clean, so the only strip is the
        // lift's.
        let req = ChatRequest {
            model: "anthropic.claude-sonnet-4-5".into(),
            system: Some(SystemContent::Text("top-level prompt".into())),
            messages: vec![
                sys_msg("x-anthropic-billing-header: v=1; fp=secret"),
                sys_msg("legacy prompt"),
            ]
            .into(),
            ..Default::default()
        };

        // Act
        let before = fingerprint_strip_count();
        let out = super::super::request::translate(&converse_cfg(), &req)
            .expect("the request must translate");
        let after = fingerprint_strip_count();

        // Assert
        assert_eq!(
            after - before,
            1,
            "a fingerprint withheld from a system-role message is a policy action"
        );
        let rendered = format!("{:?}", out.system);
        assert!(
            !rendered.contains("x-anthropic-billing-header"),
            "the fingerprint must not reach the upstream, got: {rendered}"
        );
        assert!(
            rendered.contains("top-level prompt") && rendered.contains("legacy prompt"),
            "both real system texts must survive, got: {rendered}"
        );
    }

    /// The third site of the same one action: the extras bag's `metadata`
    /// entry. A request carrying the fingerprint in the bag AND in its system
    /// is still one action -- the adjudication above is a property of the
    /// class on this lane, not of the two system sites alone.
    #[test]
    fn a_fingerprint_in_the_extras_bag_and_the_system_counts_one_policy_action() {
        // Arrange
        let req = ChatRequest {
            model: "anthropic.claude-sonnet-4-5".into(),
            system: Some(SystemContent::Blocks(vec![
                block("x-anthropic-billing-header: v=1; fp=secret", None),
                block("top-level prompt", None),
            ])),
            messages: vec![sys_msg("legacy prompt")].into(),
            provider_extras: Some(serde_json::json!({
                "metadata": {"user_id": "sentinel-user"},
                "top_k": 40,
            })),
            ..Default::default()
        };

        // Act
        let before = fingerprint_strip_count();
        let out = super::super::request::translate(&converse_cfg(), &req)
            .expect("the request must translate");
        let after = fingerprint_strip_count();

        // Assert
        assert_eq!(
            after - before,
            1,
            "a fingerprint withheld from the bag AND the system is one policy action"
        );
        let serialized =
            serde_json::to_string(&out).expect("the translated request must serialize");
        assert!(
            !serialized.contains("sentinel-user")
                && !serialized.contains("x-anthropic-billing-header"),
            "no fingerprint may reach the third-party upstream, got: {serialized}"
        );
    }

    /// The flush sits OUTSIDE every fallible step of the translation, so a
    /// request that withheld a fingerprint and only then failed to translate
    /// still counts. This lane's denominator already counted it, so a record
    /// placed on the Ok arm alone would read the action rate low for exactly
    /// the requests that failed after stripping.
    #[test]
    fn a_translation_that_fails_after_the_strip_still_counts_the_policy_action() {
        // Arrange -- the strip fires, then the breakpoint cap rejects the
        // request. Five message-level markers exceed the four-breakpoint cap.
        let parts: Vec<ContentPart> = (0..5)
            .map(|_| {
                ContentPart::Known(KnownContentPart::Text {
                    text: "x".into(),
                    citations: None,
                    cache_control: Some(CacheControl::ephemeral_5m()),
                    extras: serde_json::Map::new(),
                })
            })
            .collect();
        let req = ChatRequest {
            model: "anthropic.claude-sonnet-4-5".into(),
            system: Some(SystemContent::Text(
                "x-anthropic-billing-header: v=1; fp=secret".into(),
            )),
            messages: vec![Message {
                refusal: None,
                role: Role::User,
                content: MessageContent::Parts(parts),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: serde_json::Map::new(),
            }]
            .into(),
            ..Default::default()
        };

        // Act
        let before = fingerprint_strip_count();
        let outcome = super::super::request::translate(&converse_cfg(), &req);
        let after = fingerprint_strip_count();

        // Assert -- the request failed, and the strip still counted.
        assert!(
            outcome.is_err(),
            "the fixture must fail translation after the strip, got: {outcome:?}"
        );
        assert_eq!(
            after - before,
            1,
            "a request that stripped and then failed to translate still withheld a fingerprint"
        );
    }

    /// The positive control on the counter: a request carrying no fingerprint
    /// on any of the lane's three surfaces leaves the key untouched, so the
    /// delta assertions above cannot pass on a counter that bumps for every
    /// request.
    #[test]
    fn a_request_with_no_fingerprint_records_no_policy_action() {
        // Arrange
        let req = ChatRequest {
            model: "anthropic.claude-sonnet-4-5".into(),
            system: Some(SystemContent::Text("top-level prompt".into())),
            messages: vec![sys_msg("legacy prompt")].into(),
            ..Default::default()
        };

        // Act
        let before = fingerprint_strip_count();
        super::super::request::translate(&converse_cfg(), &req).expect("the request translates");
        let after = fingerprint_strip_count();

        // Assert
        assert_eq!(after, before, "nothing was stripped, so nothing is counted");
    }

    /// A kept system turn's text merges into the `system` array, which
    /// carries text only, so its image is counted lost once per request.
    #[test]
    fn a_non_text_system_part_is_counted_on_the_converse_lane() {
        let class = "system_part_unrepresentable";
        let count = || {
            crate::translation_drop_metrics::translation_drop_snapshot()
                .into_iter()
                .find(|e| e.lane == "bedrock-converse" && e.drop_class == class)
                .map_or(0, |e| e.drop_count)
        };
        let turn = Message {
            content: MessageContent::Parts(vec![
                ContentPart::Known(KnownContentPart::Text {
                    text: "match this".into(),
                    citations: None,
                    cache_control: None,
                    extras: serde_json::Map::new(),
                }),
                ContentPart::Known(KnownContentPart::ImageUrl {
                    image_url: serde_json::json!({"url": "https://example.com/a.png"}),
                    cache_control: None,
                    extras: serde_json::Map::new(),
                }),
            ]),
            ..sys_msg("unused")
        };
        let req = ChatRequest {
            model: "anthropic.claude-sonnet-4-5".into(),
            system: Some(SystemContent::Text("be brief".into())),
            messages: vec![turn].into(),
            ..Default::default()
        };

        let before = count();
        let out = super::super::request::translate(&converse_cfg(), &req)
            .expect("the request translates");
        let after = count();

        assert_eq!(after - before, 1);
        let rendered = format!("{:?}", out.system);
        assert!(rendered.contains("match this"), "{rendered}");
        assert!(!rendered.contains("example.com"), "{rendered}");
    }
}
