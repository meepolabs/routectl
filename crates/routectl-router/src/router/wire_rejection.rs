//! The wire side of a failed attempt: give back the sampler charge the
//! attempt took when its tap was installed, and, when the upstream rejected
//! the request, run the full request-leg check on it and classify where the
//! path the rejection names came from.
//!
//! A rejection is always checked, whatever the sampler decided: the
//! sampler counts successful attempts only. The classification is held on
//! [`DispatchMeta`] as a content-free pending record and joined at dispatch
//! end with what the repair answering it came to (a revert, a beta withhold,
//! a tool removal, or a field repair of the same path), because that repair runs
//! after the rejection and may never run at all.
//!
//! The same settlement says whether the body that went out carries the path
//! at all, which the learning engine reads to leave alone a rejection naming
//! a path routectl never sent, and to commit earlier repairs only when a
//! later rejection names a field the body is confirmed to carry.
//!
//! A rejected token count is only read for its site: its body is a
//! projection of the client's, so it is never compared or recorded.
//!
//! Reads only. Nothing here changes the request, the error, or the learned
//! state the repair settles.

use routectl_core::failure_class::classify;
use routectl_core::wire_check::{
    AttemptRecord, EditSite, EgressKind, IngressDialect, Lane, LaneClass, Leg, RejectionProvenance,
    WirePath, WireTap,
};
use routectl_core::{ChatRequest, Error, sanitize_for_log};
use routectl_providers::anthropic_api::place_of_sent_tool;
use serde_json::{Map, Value};

use super::class_observe::upstream_facts;
use super::config_value::refused_setting;
use super::field_repair::{class_can_name_a_field, repair_action_is_lossy};
use super::learn_engine::{EffortRank, RejectionSite, SentEffort, ThinkingShape};
use super::learn_revert::{
    EditAttribution, MatchedEdit, SentSlot, WireRevert, attributable, revert_outcome,
};
use super::rejection_parser::{
    CONVERSE_FIELD_BAG, NamedField, REJECTION_STATUSES, RawPath, RejectedWirePath,
    SEARCH_RESULT_PATH, error_param_path, rejected_wire_path,
};
use super::wire_check::{
    SampleCharge, attempt_lane, compare_parsed_request, lend_request_record, parsed_egress,
};
use super::{DispatchMeta, DispatchTarget, FieldRepair, Router};
use crate::wire_check_state::FieldRepairOutcome;

/// One rejected attempt, classified before any repair touched its request
/// and waiting for the repair outcome. Holds no body content: a
/// sanitized pointer, the unmasked field path the join needs (never
/// rendered, opaque to `Debug`), closed labels, the target's sanitized state
/// key and a position in the request's repair records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingWireRejection {
    lane: Lane,
    /// Where the rejection says the field sits in the request body; the
    /// root pointer when it named no path.
    path: WirePath,
    /// The canonical field path a repair record names, unmasked, when
    /// localized. Joined against repair records only; `path` is what renders.
    field: Option<RawPath>,
    provenance: RejectionProvenance,
    state_key: String,
    /// How many repair records the request held when the rejection
    /// arrived; a repair answering it can only be recorded after.
    repairs_before: usize,
    /// Whether the rejection was answered by leaving out beta flags, tools, an
    /// effort of "none" or Converse's search result block and an attempt without
    /// them succeeded.
    repaired_by_leaving_out: bool,
}

/// Mark the rejection at `position` among `meta`'s pending rejections as
/// answered by leaving out beta flags, tools, an effort of "none" or Converse's
/// search result block, in an attempt that succeeded.
pub(super) fn note_repaired_by_leaving_out(meta: &mut DispatchMeta, position: usize) {
    if let Some(pending) = meta.wire_rejections.get_mut(position) {
        pending.repaired_by_leaving_out = true;
    }
}

impl Router {
    /// Settle the wire check for an attempt that did not succeed. Gives back
    /// the attempt's sampler charge whether or not it was admitted, then,
    /// for a status in the rejection set, compares the request leg, records
    /// the rejection's provenance on `meta`, and returns where on the wire
    /// the rejection points. `None` when no rejection was recorded.
    ///
    /// Must run before anything mutates `attempt_req` or drains `tap`, so
    /// both still describe the body the upstream refused.
    pub(super) fn settle_failed_attempt(
        &self,
        target: &DispatchTarget,
        attempt_req: &ChatRequest,
        tap: Option<&WireTap>,
        charge: SampleCharge,
        err: &Error,
        meta: &mut DispatchMeta,
    ) -> Option<RejectionSite> {
        drop(charge);
        let (Some(tap), Some(lane)) = (tap, attempt_lane(target, attempt_req)) else {
            return None;
        };
        let status = upstream_facts(err)
            .status
            .filter(|status| REJECTION_STATUSES.contains(status))?;
        let rejected = rejected_wire_path(
            target.provider_kind.unwrap_or_default(),
            target.egress_kind,
            status,
            err.parsed_body(),
        );
        let pending = meta.wire_rejections.len();
        let site = lend_request_record(attempt_req, tap, |record| {
            let record = record?.with_rejection(err);
            let sent = parsed_egress(&record);
            compare_parsed_request(&self.wire_check, lane, &record, sent.as_ref());
            let rejected = rejected.map(|named| named.spelled_in(lane.egress(), sent.as_ref()));
            let config_place = config_place(target, err, rejected.as_ref());
            let site = read_site(
                lane,
                &record,
                sent.as_ref(),
                rejected.as_ref(),
                config_place.as_ref(),
                pending,
            );
            Some((site, rejected))
        });
        let Some((site, rejected)) = site else {
            self.wire_check.record_incomplete(lane);
            return None;
        };
        let may_name_an_edit = may_name_an_edit(rejected.as_ref());
        let (path, field) = rejected.map_or((WirePath::root(), None), |named| {
            (named.wire, Some(named.field))
        });
        if let Some(attribution) =
            EditAttribution::of(&site.matched_edit, site.provenance).filter(|_| may_name_an_edit)
        {
            self.warn_edit_rejected(lane, &path, attribution);
        }
        if site.matched_edit != MatchedEdit::None || site.config.is_some() {
            meta.wire_reverts.push(WireRevert::declined(pending));
        }
        meta.wire_rejections.push(PendingWireRejection {
            lane,
            path,
            field,
            provenance: site.provenance,
            state_key: sanitize_for_log(&target.state_key),
            repairs_before: meta.field_repairs.len(),
            repaired_by_leaving_out: false,
        });
        Some(site)
    }

    /// Where on the wire a rejected token count points, read from the
    /// attempt's `tap`, warning when the path is laid to a routectl edit.
    /// `None` when there is no tap, no lane, no rejection status, or no
    /// record to read.
    ///
    /// Reads the site only. A count body is an allowlist projection of the
    /// client's, so a fidelity compare would report every field it omits as
    /// lost: nothing is compared, no counter or sampler slot is touched, and
    /// no rejection or revert is held on the dispatch meta.
    ///
    /// Must run before anything mutates `attempt_req` or drains `tap`.
    pub(super) fn read_count_rejection_site(
        &self,
        target: &DispatchTarget,
        attempt_req: &ChatRequest,
        tap: Option<&WireTap>,
        err: &Error,
    ) -> Option<RejectionSite> {
        let (Some(tap), Some(lane)) = (tap, attempt_lane(target, attempt_req)) else {
            return None;
        };
        let status = upstream_facts(err)
            .status
            .filter(|status| REJECTION_STATUSES.contains(status))?;
        let rejected = rejected_wire_path(
            target.provider_kind.unwrap_or_default(),
            target.egress_kind,
            status,
            err.parsed_body(),
        );
        // A count body is a projection that omits the effort, so its absence
        // there says nothing about the request.
        let site = lend_request_record(attempt_req, tap, |record| {
            let record = record?;
            let sent = parsed_egress(&record);
            let rejected = rejected.map(|named| named.spelled_in(lane.egress(), sent.as_ref()));
            let config_place = config_place(target, err, rejected.as_ref());
            let site = RejectionSite {
                sent_effort: SentEffort::Unknown,
                ..read_site(
                    lane,
                    &record,
                    sent.as_ref(),
                    rejected.as_ref(),
                    config_place.as_ref(),
                    0,
                )
            };
            Some((site, rejected))
        });
        let (site, rejected) = site?;
        if let Some(attribution) = EditAttribution::of(&site.matched_edit, site.provenance)
            .filter(|_| may_name_an_edit(rejected.as_ref()))
        {
            let path = rejected.map_or_else(WirePath::root, |named| named.wire);
            self.warn_edit_rejected(lane, &path, attribution);
        }
        Some(site)
    }

    /// Record every rejection the request drew, each with what its repair
    /// made of it. Called once, when the dispatch has resolved and every
    /// repair record is final.
    ///
    /// A rejection a revert answered takes the outcome of that revert. One
    /// answered by leaving out a part ([`note_repaired_by_leaving_out`]), in an
    /// attempt that succeeded, is lossy: the request served lacked something the
    /// client sent, or sent its search results as data, which cannot be cited.
    /// Every other, a declined revert and a failed retry included, takes what
    /// field repair made of it.
    pub(super) fn emit_wire_rejections(&self, meta: &DispatchMeta) {
        for (position, pending) in meta.wire_rejections.iter().enumerate() {
            let outcome = revert_outcome(position, &meta.wire_reverts)
                .or_else(|| {
                    pending
                        .repaired_by_leaving_out
                        .then_some(FieldRepairOutcome::RepairedLossy)
                })
                .unwrap_or_else(|| field_repair_outcome(pending, &meta.field_repairs));
            self.wire_check.record_rejection(
                pending.lane,
                Leg::Request,
                &pending.path,
                pending.provenance,
                outcome,
            );
        }
    }
}

/// The place a config value may be read at: the location `rejected` names, as the
/// body that went out spells it ([`RejectedWirePath::spelled_in`]), else
/// `error.param`, which a value refusal can carry in words no template covers.
/// Only the undo of a config value acts on the latter.
fn config_place(
    target: &DispatchTarget,
    err: &Error,
    rejected: Option<&RejectedWirePath>,
) -> Option<RawPath> {
    if let Some(named) = rejected {
        return (!named.wire.is_coarsened()).then(|| named.locator.clone());
    }
    let kind = target.provider_kind?;
    if !class_can_name_a_field(&classify(err, Some(kind)).class, kind) {
        return None;
    }
    error_param_path(kind, err.parsed_body()?)
}

/// What the attempt's record says about the location `rejected` names:
/// where it came from, whether the body that went out carries it, and the
/// declared edits that put it there. `body` is the record's egress body,
/// parsed by the caller; `None` when there is none or it is not JSON.
/// `pending` is the rejection's position among the request's pending
/// rejections.
fn read_site(
    lane: Lane,
    record: &AttemptRecord<'_>,
    body: Option<&Value>,
    rejected: Option<&RejectedWirePath>,
    config_place: Option<&RawPath>,
    pending: usize,
) -> RejectionSite {
    let path = exact_locator(rejected);
    let (sent_effort, thinking) = body
        .filter(|body| body.is_object())
        .map_or((SentEffort::Unknown, ThinkingShape::Unknown), |body| {
            effort_and_thinking(lane.egress(), body)
        });
    let sent = path.and(body);
    let provenance = provenance_of(lane, record, path, sent);
    let in_egress = path
        .zip(sent)
        .and_then(|(path, sent)| egress_location(lane.egress(), sent, path))
        .filter(|&carried| carried || absence_is_evidence(rejected));
    let matched_edit = match rejected {
        Some(named) if named.may_name_an_edit && attributable(provenance, in_egress) => {
            let path = declared_path(lane, record.canonical(), named);
            MatchedEdit::among(record.edits(Leg::Request), &path, provenance)
        }
        _ => MatchedEdit::None,
    };
    RejectionSite {
        provenance,
        in_egress,
        matched_edit,
        locator: rejected
            .filter(|named| !named.wire.is_coarsened())
            .map(|named| named.locator.clone()),
        sent: path
            .zip(sent)
            .map(|(path, sent)| SentSlot::at(sent, path))
            .unwrap_or_default(),
        config: config_place
            .zip(body)
            .and_then(|(place, sent)| refused_setting(record.canonical(), sent, place.as_slice())),
        pending,
        sent_effort,
        thinking,
        is_second_limit: rejected.is_some_and(|named| named.is_second_limit),
        search_added_include: record
            .edits(Leg::Request)
            .iter()
            .any(|edit| edit.site() == EditSite::SearchSourcesInclude),
    }
}

/// The path a declared edit names the location `named` by. An upstream counts
/// the tools it was sent; a declaration on an Anthropic body counts the
/// client's, which may include tools that were left out.
fn declared_path(lane: Lane, attempt_req: &ChatRequest, named: &RejectedWirePath) -> WirePath {
    named
        .locator
        .tool_index()
        .filter(|_| lane.ingress() == IngressDialect::Anthropic)
        .and_then(|sent| place_of_sent_tool(attempt_req, sent))
        .map_or_else(
            || named.wire.clone(),
            |place| named.locator.with_tool_index(place.client).to_wire(),
        )
}

/// Whether the location `rejected` names may be laid to a routectl edit, so
/// matched against the declared edits and warned about. An unlocalized
/// rejection names no location and may.
fn may_name_an_edit(rejected: Option<&RejectedWirePath>) -> bool {
    rejected.is_none_or(|named| named.may_name_an_edit)
}

/// The effort level and thinking shape `sent`, the body that went out on an
/// `egress` lane, carries where that egress spells them: at the root of an
/// Anthropic Messages body, inside the Converse field bag, at
/// `reasoning.effort` on OpenAI Responses and at `reasoning_effort` on OpenAI
/// Chat (each direct or through Mantle), which have no thinking object.
/// Every other egress is unknown for both, so nothing downstream acts on a
/// shape it cannot read.
pub(super) fn effort_and_thinking(egress: EgressKind, sent: &Value) -> (SentEffort, ThinkingShape) {
    match egress {
        EgressKind::AnthropicApi | EgressKind::BedrockInvoke => anthropic_effort_and_thinking(sent),
        EgressKind::BedrockConverse => sent
            .get(CONVERSE_FIELD_BAG)
            .map_or((SentEffort::Absent, ThinkingShape::Absent), |bag| {
                anthropic_effort_and_thinking(bag)
            }),
        EgressKind::OpenaiResponses | EgressKind::OpenaiResponsesMantle => (
            openai_effort_of(sent.get("reasoning").and_then(|r| r.get("effort"))),
            ThinkingShape::NoThinkingObject,
        ),
        EgressKind::OpenaiCompat | EgressKind::OpenaiCompatMantle => (
            openai_effort_of(sent.get("reasoning_effort")),
            ThinkingShape::NoThinkingObject,
        ),
        EgressKind::AnthropicApiMantle | EgressKind::Gemini | EgressKind::Local => {
            (SentEffort::Unknown, ThinkingShape::Unknown)
        }
    }
}

/// The `output_config.effort` and `thinking.type` of an Anthropic Messages
/// shaped object.
fn anthropic_effort_and_thinking(fields: &Value) -> (SentEffort, ThinkingShape) {
    let effort = fields.get("output_config").and_then(|oc| oc.get("effort"));
    (
        sent_effort_of(effort),
        thinking_shape_of(fields.get("thinking")),
    )
}

/// The effort an OpenAI-format body sent, whose "none" turns reasoning off.
fn openai_effort_of(effort: Option<&Value>) -> SentEffort {
    let is_off = effort
        .and_then(Value::as_str)
        .is_some_and(routectl_core::ReasoningConfig::is_off_effort);
    if is_off {
        SentEffort::Off
    } else {
        sent_effort_of(effort)
    }
}

/// Where `effort` sits in the effort rank. A value that is not a string is
/// out of rank: it names no level.
fn sent_effort_of(effort: Option<&Value>) -> SentEffort {
    let Some(effort) = effort else {
        return SentEffort::Absent;
    };
    effort
        .as_str()
        .and_then(EffortRank::of_token)
        .map_or(SentEffort::OutOfRank, SentEffort::Rank)
}

/// The shape a `thinking` value names by its `type` tag.
fn thinking_shape_of(thinking: Option<&Value>) -> ThinkingShape {
    let Some(thinking) = thinking else {
        return ThinkingShape::Absent;
    };
    match thinking.get(UNION_TAG).and_then(Value::as_str) {
        Some("adaptive") => ThinkingShape::Adaptive,
        Some("enabled") => ThinkingShape::Enabled,
        Some("disabled") => ThinkingShape::Disabled,
        Some("between_tools") => ThinkingShape::BetweenTools,
        _ => ThinkingShape::Unknown,
    }
}

/// The unmasked location a rejection names, unless the parser could not
/// localize it or its pointer was coarsened to an ancestor of it.
fn exact_locator(rejected: Option<&RejectedWirePath>) -> Option<&[String]> {
    rejected
        .filter(|named| !named.wire.is_coarsened())
        .map(|named| named.locator.as_slice())
}

/// Whether a walk that misses the named location says the body lacks the
/// field the upstream read. Only a reason refusing something sent there
/// does; any other reason may name the location because it is missing.
fn absence_is_evidence(rejected: Option<&RejectedWirePath>) -> bool {
    rejected.is_some_and(|named| named.presupposes_presence)
}

/// Where the path a rejection names came from: looked up in the client's
/// body and in `sent`, the parsed body routectl sent. On a TRANSLATION lane
/// the two bodies do not share paths, so a located path is not applicable.
fn provenance_of(
    lane: Lane,
    record: &AttemptRecord<'_>,
    path: Option<&[String]>,
    sent: Option<&Value>,
) -> RejectionProvenance {
    let Some(path) = path else {
        return RejectionProvenance::Unlocalized;
    };
    if lane.class() == LaneClass::Translation {
        return RejectionProvenance::NotApplicable;
    }
    let received = serde_json::from_slice::<Value>(&record.ingress().bytes).ok();
    let (Some(sent), Some(received)) = (sent, received) else {
        return RejectionProvenance::Unlocalized;
    };
    match (locate(&received, path), locate(sent, path)) {
        (Some(client), Some(wire)) if client == wire => RejectionProvenance::ClientUnchanged,
        (Some(_), _) => RejectionProvenance::ClientChanged,
        (None, Some(_)) => RejectionProvenance::RoutectlAdded,
        (None, None) => RejectionProvenance::Unlocalized,
    }
}

/// Whether `sent`, the body that went out on an `egress` lane, carries the
/// location `path` a rejection names: `Some(false)` only when every segment
/// but the last resolved and the object reached lacks the last key. `None`
/// whenever the body and the path disagree about shape or the walk could
/// read a segment two ways, since then the absence is not evidence. A miss
/// before the last segment is `None` too: the segment may be a tag the
/// validator implied (an untagged union member's default) or one key of a
/// client's that contains a dot.
///
/// A path whose last segment is the value of a `type` tag
/// (`thinking.type.disabled`) is carried when the body holds that value
/// there; a different value says nothing either way.
///
/// On Converse the model names its own fields relative to the field bag and
/// the request validator names them from the root, bag included. A root path
/// Converse spells in `inferenceConfig` is looked for there, and any other
/// path the root lacks in the bag; one none of them carries is `None`, not
/// absent, because the model also reads fields the Converse body spells
/// elsewhere. A bag-prefixed path on any other egress names a shape that
/// body does not have.
fn egress_location(egress: EgressKind, sent: &Value, path: &[String]) -> Option<bool> {
    let bag_prefixed = path.first().map(String::as_str) == Some(CONVERSE_FIELD_BAG);
    if bag_prefixed && egress != EgressKind::BedrockConverse {
        return None;
    }
    match walk(sent, path, TagOrKey::Unresolved) {
        Walk::Found(_) => Some(true),
        Walk::Mismatch if carries_tag_value(sent, path) => Some(true),
        Walk::Mismatch | Walk::Ambiguous => None,
        Walk::Missing { .. } if egress == EgressKind::BedrockConverse && !bag_prefixed => {
            converse_location(sent, path)
        }
        Walk::Missing { last } => last.then_some(false),
    }
}

/// Where a Converse body carries a root path its root lacks: in
/// `inferenceConfig` for the fields Converse spells there, in a message for a
/// search result, else in the field bag. `Some(true)` when found, `None` otherwise.
fn converse_location(sent: &Value, path: &[String]) -> Option<bool> {
    if let Some(spelled) = converse_inference_spelling(path) {
        return sent
            .get(CONVERSE_INFERENCE_CONFIG)
            .and_then(|config| config.get(spelled))
            .map(|_| true);
    }
    if path == [SEARCH_RESULT_PATH] && holds_search_result(sent) {
        return Some(true);
    }
    let bag = sent.get(CONVERSE_FIELD_BAG)?;
    match walk(bag, path, TagOrKey::Unresolved) {
        Walk::Found(_) => Some(true),
        Walk::Mismatch if carries_tag_value(bag, path) => Some(true),
        _ => None,
    }
}

/// Whether a message of the Converse body `sent` holds a search result, itself
/// or in a tool result. Converse names the block without its place.
fn holds_search_result(sent: &Value) -> bool {
    fn list(value: Option<&Value>) -> impl Iterator<Item = &Value> {
        value.and_then(Value::as_array).into_iter().flatten()
    }
    let is_one = |block: &Value| block.get(SEARCH_RESULT_PATH).is_some();
    list(sent.get("messages"))
        .flat_map(|message| list(message.get("content")))
        .any(|block| is_one(block) || list(block.pointer("/toolResult/content")).any(is_one))
}

/// The Converse body object carrying the inference parameters.
const CONVERSE_INFERENCE_CONFIG: &str = "inferenceConfig";

/// The `inferenceConfig` key Converse spells a root request field as, for
/// the fields a Converse rejection names at the root.
fn converse_inference_spelling(path: &[String]) -> Option<&'static str> {
    match path {
        [field] if field == "temperature" => Some("temperature"),
        [field] if field == "max_tokens" => Some("maxTokens"),
        _ => None,
    }
}

/// Whether `body` holds the last segment of `path` as the value of the
/// `type` tag the segment before it names.
pub(super) fn carries_tag_value(body: &Value, path: &[String]) -> bool {
    let [prefix @ .., tag, value] = path else {
        return false;
    };
    if tag != UNION_TAG {
        return false;
    }
    let tag_path = &path[..=prefix.len()];
    matches!(
        walk(body, tag_path, TagOrKey::Unresolved),
        Walk::Found(Value::String(sent)) if sent == value
    )
}

/// The value at `path` (raw keys and indices) in `body`.
pub(super) fn locate<'v>(body: &'v Value, path: &[String]) -> Option<&'v Value> {
    match walk(body, path, TagOrKey::Key) {
        Walk::Found(value) => Some(value),
        Walk::Missing { .. } | Walk::Mismatch | Walk::Ambiguous => None,
    }
}

/// How a walk of a raw path through a body ended.
enum Walk<'v> {
    Found(&'v Value),
    /// An object on the path lacks the next key; `last` when that key is
    /// the path's final segment.
    Missing {
        last: bool,
    },
    /// The path asks something the body's shape cannot answer: a key of a
    /// scalar, an index of an object, a non-index of an array, an index past
    /// an array's end.
    Mismatch,
    /// An object carries the next segment both as its own key and as its
    /// `type` tag, and the walk was told not to pick.
    Ambiguous,
}

/// How a walk reads a segment an object carries both as a key and as its
/// `type` tag.
#[derive(Clone, Copy)]
enum TagOrKey {
    /// Descend into the key.
    Key,
    /// End the walk as [`Walk::Ambiguous`].
    Unresolved,
}

/// Walk `path` (raw keys and indices) through `body`. A rejection names a
/// tagged-union member by its tag (`thinking.enabled.display` for
/// `{"thinking": {"type": "enabled", "display": ..}}`), so a segment an
/// object lacks but carries as its own `type` tag is consumed without
/// descending. A segment the object carries both ways is read per `both`. The
/// object the path starts at is no union, so its `type` names no segment.
fn walk<'v>(body: &'v Value, path: &[String], both: TagOrKey) -> Walk<'v> {
    let mut node = body;
    for (at, key) in path.iter().enumerate() {
        node = match node {
            Value::Object(map) => {
                let tagged = at > 0 && is_tag_of(map, key);
                match (map.get(key), tagged, both) {
                    (Some(_), true, TagOrKey::Unresolved) => return Walk::Ambiguous,
                    (Some(child), _, _) => child,
                    (None, true, _) => node,
                    (None, false, _) if key.parse::<usize>().is_ok() => return Walk::Mismatch,
                    (None, false, _) => {
                        return Walk::Missing {
                            last: at + 1 == path.len(),
                        };
                    }
                }
            }
            Value::Array(items) => match key.parse::<usize>().ok().and_then(|i| items.get(i)) {
                Some(item) => item,
                None => return Walk::Mismatch,
            },
            _ => return Walk::Mismatch,
        };
    }
    Walk::Found(node)
}

/// The member a tagged union names its variant by.
const UNION_TAG: &str = "type";

/// Whether `name` is the variant `map` says it is.
pub(super) fn is_tag_of(map: &Map<String, Value>, name: &str) -> bool {
    map.get(UNION_TAG).and_then(Value::as_str) == Some(name)
}

/// What field repair made of `pending`: the first repair on the same target
/// for the same field recorded at or after the rejection, compared by field
/// identity, so the repair of a ranked row (`output_config.effort.<level>`)
/// answers a refusal naming the effort field. A repair whose
/// retry did not succeed left the rejection unrepaired. Whether a succeeded
/// repair was lossy is [`repair_action_is_lossy`], the same rule the lossy
/// repair counter reads.
fn field_repair_outcome(
    pending: &PendingWireRejection,
    repairs: &[FieldRepair],
) -> FieldRepairOutcome {
    let Some(field) = pending.field.as_ref() else {
        return FieldRepairOutcome::Unrepaired;
    };
    let named = NamedField::on(pending.lane.egress(), field);
    let repair = repairs
        .get(pending.repairs_before..)
        .unwrap_or_default()
        .iter()
        .find(|repair| {
            let repaired = repair.member_path.as_deref().unwrap_or(repair.field_path);
            repair.state_key == pending.state_key && named.is_repaired_at(repaired)
        });
    match repair {
        Some(repair) if repair.repair_succeeded => {
            if repair_action_is_lossy(repair.action) {
                FieldRepairOutcome::RepairedLossy
            } else {
                FieldRepairOutcome::Repaired
            }
        }
        _ => FieldRepairOutcome::Unrepaired,
    }
}

#[cfg(test)]
#[path = "wire_rejection_tests.rs"]
mod wire_rejection_tests;
