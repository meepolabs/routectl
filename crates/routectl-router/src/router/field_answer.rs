//! What a learned refusal does to later requests on its lane, for the surfaces
//! that show one without a request in hand.
//!
//! A refusal due for a re-test acts on nothing, so it is answered with that
//! fact alone, and with nothing while a request holds the re-test ([`is_due`]).
//!
//! A `field:` refusal is answered from the gates pre-flight clears, below. Any
//! other key's action is the precedence resolution's; what is answered here is
//! whether the lane sends what was refused, so that dispatch does there what
//! the action names ([`resolution_holds`]).
//!
//! [`blocked_reason`] is the lane-level reading of the gates pre-flight clears
//! before it repairs a request. The fidelity status row and [`RefusalAnswer`]
//! both ask it, and it is built from the pieces the planner itself calls: the
//! attributability decision, the lane's row view, the confirmations that back an
//! incarnation, the class gate and the stored edit.
//!
//! What only a request decides is not answered here: a replacement value that is
//! refused too, a limit already within the learned one, or a needed feature the
//! lane also refused. An answer says what normally happens.

use std::collections::{BTreeMap, HashSet};
use std::time::Instant;

use routectl_core::capability::{COMPUTER_USE, MODEL_ACCESS, STRUCTURED_OUTPUT};
use routectl_core::wire_check::{EgressKind, forwards_unknowns};
use routectl_core::{ChatRequest, CustomTool, RequestProvenance, ToolDef};
use routectl_providers::anthropic_api::is_hosted_search_type;
use serde_json::json;

use crate::beta_capability::{beta_flag_of, refuses_beta_bag_key};
use crate::capability_precedence::{LearnedInput, Resolution, Routing};
use crate::capability_strip::ADVISOR;
use crate::config::Config;
use crate::factory::egress_ships_withheld_flag;
use crate::feature_keys::{
    FORCED_TOOL_CHOICE, FREEFORM_TOOL, SearchDelivery, TOOL_CHANGES, hosted_search_keys,
    request_can_yield,
};
use crate::field_capability::capability_key_is_field_verdict;
use crate::field_verdict::{FieldVerdictKey, Lifecycle};
use crate::field_verdict_value::VerdictValue;
use crate::learned_capability::{LearnedRegistryEntry, RecordedLearnedEntry, StandingRow};
use crate::learned_replay::ReplayLearnKey;
use crate::state_key::StateKey;

use super::Router;
use super::feature_filter::LaneWire;
use super::fidelity_status::PreflightBlockedReason;
use super::field_preflight::{PreflightEdit, stored_edit};
use super::field_repair::{
    AttributableLane, ClassRefusal, FieldRepairRow, FieldRepairTable, FieldSurface, TransformClass,
    attributable_field_lane, carried_member_path_of_capability_key, repairable_field_lane,
    transform_class_of_capability_key,
};
use super::model_access::own_codex_login;

/// What routectl does before sending to a refused setting on a request whose
/// target keeps its place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestEdit {
    /// The setting is left out of the request.
    Removed,
    /// The setting is sent with another value.
    Changed,
}

impl RequestEdit {
    /// What `edit` of `row` does to the request. Left out of its own block, a
    /// search result still goes out, as data.
    fn of_row(row: &FieldRepairRow, edit: PreflightEdit) -> Self {
        if row.surface == FieldSurface::SearchResultBlock {
            Self::Changed
        } else {
            Self::of(edit)
        }
    }

    const fn of(edit: PreflightEdit) -> Self {
        match edit {
            PreflightEdit::Drop => Self::Removed,
            PreflightEdit::Rewrite(_) | PreflightEdit::Ceiling(_) => Self::Changed,
        }
    }
}

/// What a learned refusal that acts normally does to a later request that
/// carries what was refused, or that the refusal is due for a re-test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalAnswer {
    /// The field is removed or changed and the target keeps its place.
    /// `None` when that happens only after the target has refused the request.
    Adjust(Option<RequestEdit>),
    /// The target is tried after the others in its chain.
    MoveTarget,
    /// Neither: the target keeps its place and gets the field as asked.
    SendAsAsked,
    /// Not a field refusal: dispatch does on this lane what the precedence
    /// resolution decides for the capability.
    ConfirmsResolved,
    /// The refusal is due for a re-test and no request holds it.
    Due,
}

/// The [`RefusalAnswer`] of each resident refusal, by lane and capability key.
#[derive(Debug, Clone, Default)]
pub struct LearnedRefusalAnswers(BTreeMap<(String, String), RefusalAnswer>);

impl LearnedRefusalAnswers {
    /// The answers a router started on a ledger holding `entries` would give at
    /// `now`: a start seeds every replayed refusal as confirmed as often as it
    /// was observed, suspends none, holds no re-test, and begins with a healthy
    /// writer.
    #[must_use]
    pub fn at_start(config: &Config, entries: &[LearnedRegistryEntry], now: Instant) -> Self {
        let standing = |entry: &LearnedRegistryEntry| Standing {
            is_suspended: false,
            confirmations: Some(entry.observations),
            is_held: false,
        };
        Self::collect(
            config,
            now,
            entries.iter().map(|entry| (entry, standing(entry))),
            |lane, entry, standing| {
                let gates = FieldGates {
                    config,
                    table: FieldRepairTable::default(),
                    lane,
                    capability_key: &entry.feature_key,
                    is_masked: false,
                    writes_durable: true,
                    is_suspended: standing.is_suspended,
                    confirmations: standing.confirmations,
                    admits_prefix_impact: super::field_preflight::PREFIX_IMPACT_ADMITTED,
                };
                answer(&gates, entry.value)
            },
        )
    }

    /// The answer for `capability_key` on `lane`; `None` for a key with no
    /// resident entry, for one whose resolved action dispatch does not carry
    /// out there, and for a due one whose re-test a request holds.
    #[must_use]
    pub fn get(&self, lane: &str, capability_key: &str) -> Option<RefusalAnswer> {
        self.0
            .get(&(lane.to_string(), capability_key.to_string()))
            .copied()
    }

    /// `answer_of` answers for a field refusal that is not due at `now`, from
    /// what `rows` pairs it with.
    fn collect<'a>(
        config: &Config,
        now: Instant,
        rows: impl Iterator<Item = (&'a LearnedRegistryEntry, Standing)>,
        answer_of: impl Fn(&StateKey, &LearnedRegistryEntry, Standing) -> RefusalAnswer,
    ) -> Self {
        Self(
            rows.filter_map(|(entry, standing)| {
                let lane = StateKey::parse(&entry.state_key)?;
                let answer = if is_due(entry, now) {
                    if standing.is_held {
                        return None;
                    }
                    RefusalAnswer::Due
                } else if capability_key_is_field_verdict(&entry.feature_key) {
                    answer_of(&lane, entry, standing)
                } else if resolution_holds(config, &lane, &entry.feature_key) {
                    RefusalAnswer::ConfirmsResolved
                } else {
                    return None;
                };
                Some(((entry.state_key.clone(), entry.feature_key.clone()), answer))
            })
            .collect(),
        )
    }
}

/// This router's learned entries and what it does about each refusal among
/// them, read together.
#[derive(Debug, Clone)]
pub struct AnsweredCapabilities {
    /// Every resident entry, as [`Router::learned_capability_snapshot`] reports
    /// them.
    pub entries: Vec<LearnedRegistryEntry>,
    /// The answer of each refusal in `entries`.
    pub answers: LearnedRefusalAnswers,
    /// The instant the answers hold at.
    pub now: Instant,
}

impl Router {
    /// Every resident learned entry with the answer of each refusal among them,
    /// against this router's live state.
    ///
    /// The rows come from one read of the registry, the canary states, the
    /// stored values and the held re-tests from one read each. The re-tests are
    /// read first: a refusal whose re-test settles meanwhile then shows the
    /// result, not that it is still due. States and values count for a row only
    /// at the row's own incarnation, and an entry shows the value its answer
    /// rests on: once a store has moved on to another lifecycle, the row has
    /// none.
    ///
    /// `clock` gives the instant the refusals act or have lapsed at. It runs
    /// while the registry is held, so with `Instant::now` every entry's
    /// `first_seen` and `last_seen` lie at or before
    /// [`AnsweredCapabilities::now`]; it must not call back into this router.
    ///
    /// Takes no exclusive registry lock and mutates nothing, so a polled
    /// surface may call it. An operator override is not read: it can differ per
    /// nickname, and the precedence resolution applies it above the learned
    /// tier.
    #[must_use]
    pub fn answered_capability_snapshot(
        &self,
        clock: impl FnOnce() -> Instant,
    ) -> AnsweredCapabilities {
        let held = HeldRetests::read(self);
        let (rows, now) = self
            .learned_capabilities
            .owned_snapshot_with_standing(clock, |state_key| {
                self.provider_kind_for_state_key(state_key)
            });
        let lifecycles: Vec<_> = rows
            .iter()
            .map(|row| field_lifecycle(&row.recorded))
            .collect();
        self.field_verdicts().pause_before_state_read();
        let states = self.field_verdicts().canaries().snapshots_at(&lifecycles);
        let values = self.field_verdicts().verdict_values(&lifecycles);

        let table = self.field_repair_table();
        let mut entries = Vec::with_capacity(rows.len());
        let mut standings = Vec::with_capacity(rows.len());
        for (((row, lifecycle), state), value) in
            rows.into_iter().zip(&lifecycles).zip(states).zip(values)
        {
            let StandingRow {
                recorded,
                acts,
                is_claimed,
            } = row;
            standings.push(Standing {
                is_held: is_claimed || held.contains(&recorded, lifecycle.as_ref()),
                is_suspended: state.is_some_and(|s| s.preflight_suspended),
                confirmations: state
                    .filter(|_| acts)
                    .and_then(|s| s.confirmations_backing(recorded.incarnation)),
            });
            entries.push(recorded.with_stored_value(table, value).into_entry());
        }
        let writes_durable = self.capability_writes_durable();
        let answers = LearnedRefusalAnswers::collect(
            &self.config,
            now,
            entries.iter().zip(standings),
            |lane, entry, standing| {
                let gates = FieldGates {
                    config: &self.config,
                    table,
                    lane,
                    capability_key: &entry.feature_key,
                    is_masked: false,
                    writes_durable,
                    is_suspended: standing.is_suspended,
                    confirmations: standing.confirmations,
                    admits_prefix_impact: self.prefix_impact_admitted(),
                };
                answer(&gates, entry.value)
            },
        );
        AnsweredCapabilities {
            entries,
            answers,
            now,
        }
    }
}

/// What stands beside a row: the canary state of its own lifecycle, and whether
/// a request holds its re-test.
struct Standing {
    is_suspended: bool,
    confirmations: Option<u32>,
    is_held: bool,
}

/// Whether `entry` is a refusal due for a re-test at `now`, by the lapse rule
/// every display surface reads.
fn is_due(entry: &LearnedRegistryEntry, now: Instant) -> bool {
    matches!(
        LearnedInput::from_entry(entry, now),
        Some(LearnedInput::Lapsed { .. })
    )
}

/// The re-tests held outside the registry's own slots: a field repair and a
/// reasoning carry each claim theirs in their own lifecycle.
struct HeldRetests {
    fields: HashSet<FieldVerdictKey>,
    replays: HashSet<ReplayLearnKey>,
}

impl HeldRetests {
    fn read(router: &Router) -> Self {
        Self {
            fields: router.field_verdicts().held_keys(),
            replays: router.learned_replay.held_keys(),
        }
    }

    fn contains(&self, recorded: &RecordedLearnedEntry, lifecycle: Option<&Lifecycle>) -> bool {
        lifecycle.is_some_and(|(key, _)| self.fields.contains(key))
            || self.replays.iter().any(|key| key.names(recorded))
    }
}

/// The lifecycle `recorded` was read at; `None` for a key outside the field
/// namespace, which has neither a canary state nor a value.
fn field_lifecycle(recorded: &RecordedLearnedEntry) -> Option<Lifecycle> {
    let entry = &recorded.entry;
    if !capability_key_is_field_verdict(&entry.feature_key) {
        return None;
    }
    let key = FieldVerdictKey::from_capability_key(
        StateKey::parse(&entry.state_key)?,
        entry.feature_key.clone(),
        recorded.provider_kind.clone(),
    );
    Some((key, recorded.incarnation))
}

/// Whether dispatch carries out on `lane` what the precedence resolution decides
/// for a learned refusal of `capability_key`, a key outside the field namespace.
///
/// - A beta flag: the lane's wire has a slot for flags, the router withholds
///   this one, and the egress does not ship it anyway. A forwarded credential
///   withholds nothing.
/// - Model access: the chain filter reads it for a stored Codex login only.
/// - Any other key: the chain filter can read it off a request, which is what
///   both the reorder and the strip in place start from, and the lane sends the
///   capability ([`lane_sends`]). A target that is not sent a tool can serve the
///   request in its place, without it.
fn resolution_holds(config: &Config, lane: &StateKey, capability_key: &str) -> bool {
    let Some(entry) = config.providers.get(lane.provider_entry()) else {
        return false;
    };
    let egress = entry.egress_kind();
    if let Some(flag) = beta_flag_of(capability_key) {
        return sends_beta_flags(egress)
            && entry.forwarded_base_url().is_none()
            && !egress_ships_withheld_flag(config, entry, flag);
    }
    if capability_key == MODEL_ACCESS {
        return own_codex_login(entry).is_some();
    }
    request_can_yield(capability_key) && lane_sends(egress, lane.upstream(), capability_key)
}

/// Whether dispatch carries out on `lane` what `resolution` decides for
/// `capability_key`, for a cell decided by a tier other than the learned one: an
/// operator override, the lane's representability or the shipped seed. A learned
/// refusal has its own answer, [`Resolution::refusal_effect`].
///
/// - A `field:` key: a request can carry it to the chain filter, which reads the
///   unscoped table.
/// - An override that drops the target: the filter drops it whether or not the
///   lane is sent the capability, unless the turn runs without what the lane
///   leaves out.
/// - Anything else: the rule a learned refusal is held to (`resolution_holds`).
///
/// Limits:
///
/// - It answers for the lane, not for one request, so it says what normally
///   happens.
/// - It sees no chain. A lane that leaves freeform tools out answers no for
///   them, although the filter drops it while another usable target of the chain
///   is sent them.
/// - A beta flag the egress can add back answers no, although a request that
///   gives it no reason to goes out without the flag.
/// - It does not say whether `resolution` restricts anything: a capability sent
///   as asked may answer yes.
/// - A provider entry `config` does not hold answers no.
#[must_use]
pub fn dispatch_carries_out(
    config: &Config,
    lane: &StateKey,
    capability_key: &str,
    resolution: &Resolution,
) -> bool {
    let Some(entry) = config.providers.get(lane.provider_entry()) else {
        return false;
    };
    if capability_key_is_field_verdict(capability_key) {
        return FieldRepairTable::default()
            .names_row(capability_key)
            .is_some();
    }
    let wire = LaneWire {
        egress: Some(entry.egress_kind()),
        upstream: lane.upstream(),
    };
    resolution_holds(config, lane, capability_key)
        || (resolution.routing() == Routing::Drop && must_support(wire, capability_key))
}

/// Whether the chain filter holds a target on `wire` to the capability behind
/// `key` for a request that uses it, in at least one form clients send it in. A
/// dated search type has no second form: with another date the filter reads it
/// as a tool of its own, not as that search.
fn must_support(wire: LaneWire<'_>, key: &str) -> bool {
    let forms = match key {
        FORCED_TOOL_CHOICE => vec![forced_call()],
        FREEFORM_TOOL => vec![responses_tool(key)],
        _ => vec![anthropic_tool(key), responses_tool(key)],
    };
    let uses_it =
        |req: &&ChatRequest| !is_hosted_search_type(key) || hosted_search_keys(req).contains(&key);
    request_can_yield(key)
        && forms
            .iter()
            .filter(uses_it)
            .any(|req| wire.left_out(req, key).is_none())
}

/// Whether bodies of the Anthropic format, with what routectl does not model in
/// them, go out on `egress` as the client wrote them.
fn speaks_anthropic(egress: EgressKind) -> bool {
    forwards_unknowns(RequestProvenance::AnthropicIngress, egress)
}

/// Whether `egress` has a slot for client beta flags: the Anthropic format's
/// own, or the Converse field bag.
fn sends_beta_flags(egress: EgressKind) -> bool {
    speaks_anthropic(egress) || egress == EgressKind::BedrockConverse
}

/// Whether the body `egress` builds for `upstream` carries the capability behind
/// `key`, a key a request can yield, in at least one form clients send it in.
/// Dispatch's own rules ([`LaneWire`]) decide each form.
///
/// A tool type routectl has no rule for could be any client's, so a lane is
/// taken to send it only when it sends the form of every client.
fn lane_sends(egress: EgressKind, upstream: &str, key: &str) -> bool {
    let wire = LaneWire {
        egress: Some(egress),
        upstream,
    };
    let carries = |req: &ChatRequest| {
        req.tools
            .iter()
            .flatten()
            .any(|td| wire.carries_tool(req, td))
    };
    match key {
        TOOL_CHANGES => speaks_anthropic(egress),
        // Converse has a slot for an output format only in the field bag that
        // carries the beta flags.
        STRUCTURED_OUTPUT => !refuses_beta_bag_key(Some(egress), upstream),
        FORCED_TOOL_CHOICE => !wire.withholds_freeform(&forced_call(), key),
        FREEFORM_TOOL => !wire.withholds_freeform(&responses_tool(key), key),
        ADVISOR => carries(&anthropic_tool(key)),
        COMPUTER_USE => {
            carries(&anthropic_tool(COMPUTER_TOOL)) || carries(&responses_tool(COMPUTER_TOOL))
        }
        _ if is_hosted_search_type(key) => [anthropic_tool(key), responses_tool(key)]
            .iter()
            .any(|req| wire.search_delivery(req, key) == Some(SearchDelivery::Sent)),
        _ => carries(&anthropic_tool(key)) && carries(&responses_tool(key)),
    }
}

/// The tool type both clients of [`COMPUTER_USE`] declare, dated or not.
const COMPUTER_TOOL: &str = "computer";

fn client_request(provenance: RequestProvenance, tool: ToolDef) -> ChatRequest {
    let mut req = ChatRequest {
        tools: Some(vec![tool]),
        ..Default::default()
    };
    req.routectl_internal.provenance = provenance;
    req
}

/// An Anthropic client's request with its built-in tool `kind`: a dated type
/// beside a name.
fn anthropic_tool(kind: &str) -> ChatRequest {
    let tool = json!({"type": format!("{kind}_20250101"), "name": kind});
    client_request(RequestProvenance::AnthropicIngress, ToolDef::Other(tool))
}

/// A Responses client's request with a tool of type `kind`. Only its freeform
/// tools have a name.
fn responses_tool(kind: &str) -> ChatRequest {
    let tool = if kind == FREEFORM_TOOL {
        json!({"type": kind, "name": "tool"})
    } else {
        json!({"type": kind})
    };
    client_request(RequestProvenance::ResponsesIngress, ToolDef::Other(tool))
}

/// A request that must call its one function tool.
fn forced_call() -> ChatRequest {
    let tool = ToolDef::Custom(CustomTool {
        name: "tool".into(),
        description: None,
        input_schema: json!({"type": "object"}),
        cache_control: None,
        defer_loading: None,
        strict: None,
        type_tag: None,
        extras: serde_json::Map::new(),
        chat_function: None,
    });
    ChatRequest {
        tool_choice: Some(json!("required")),
        ..client_request(RequestProvenance::OpenaiIngress, tool)
    }
}

#[cfg(test)]
impl Router {
    /// The display-mode resolution of the resident refusal of `capability_key`
    /// on `lane` for the model `nickname`, with `answers` standing for the
    /// router's own reading.
    pub(super) fn displayed_refusal_for_tests(
        &self,
        lane: &str,
        nickname: &str,
        capability_key: &str,
        answers: &LearnedRefusalAnswers,
    ) -> crate::capability_precedence::Resolution {
        use crate::capability_precedence::{
            CellContext, DisplayInputs, LearnedInput, operator_pins_capability, resolve_display,
        };
        let state_key = StateKey::parse(lane).expect("a lane key");
        let entry = self
            .learned_capability_snapshot()
            .into_iter()
            .find(|entry| entry.state_key == lane && entry.feature_key == capability_key)
            .expect("the refusal is resident");
        resolve_display(DisplayInputs {
            pinned: operator_pins_capability(
                &self.config,
                state_key.provider_entry(),
                &BTreeMap::new(),
                capability_key,
            ),
            override_verdict: self.override_registry().resolve(
                state_key.provider_entry(),
                nickname,
                capability_key,
                self.provider_kind_for_state_key(lane),
            ),
            learned: LearnedInput::from_entry(&entry, Instant::now()),
            refusal_answer: answers.get(lane, capability_key),
            seed: None,
            ctx: CellContext::for_lane(
                &self.config,
                state_key.provider_entry(),
                state_key.upstream(),
                capability_key,
            ),
        })
    }

    /// The `(action, refusal effect)` tokens a status surface shows for the
    /// resident refusal of `capability_key` on `lane`.
    pub(super) fn shown_refusal_for_tests(
        &self,
        lane: &str,
        capability_key: &str,
    ) -> (&'static str, Option<&'static str>) {
        let answers = self.answered_capability_snapshot(Instant::now).answers;
        let shown = self.displayed_refusal_for_tests(lane, "", capability_key, &answers);
        (
            shown.as_str(),
            shown
                .refusal_effect()
                .map(crate::capability_precedence::RefusalEffect::as_str),
        )
    }
}

#[cfg(test)]
#[path = "field_answer_catalog_tests.rs"]
mod field_answer_catalog_tests;

#[cfg(test)]
#[path = "field_answer_read_tests.rs"]
mod field_answer_read_tests;

/// What the lane-level gates of one resident verdict are decided from.
pub(super) struct FieldGates<'a> {
    pub(super) config: &'a Config,
    /// The router's unscoped table; the lane's own view is taken from it.
    pub(super) table: FieldRepairTable,
    pub(super) lane: &'a StateKey,
    pub(super) capability_key: &'a str,
    /// Whether an operator override forces the capability supported.
    pub(super) is_masked: bool,
    /// Whether durable capability persistence can be guaranteed.
    pub(super) writes_durable: bool,
    /// Whether a disproving canary suspended the verdict.
    pub(super) is_suspended: bool,
    /// The acknowledged confirmations behind the acting incarnation; `None`
    /// when the verdict does not act or none backs that incarnation.
    pub(super) confirmations: Option<u32>,
    pub(super) admits_prefix_impact: bool,
}

/// Why pre-flight does not act on the verdict `gates` describes, or `None`
/// when nothing blocks it.
///
/// Ordered to match the planner's gate order. A suspension is reported with
/// its own token after the config, lane, and override gates; the planner folds
/// that state into not-eligible because its dispatch decision is the same, but
/// the status surface separates it because the operator action differs.
pub(super) fn blocked_reason(gates: &FieldGates<'_>) -> Option<PreflightBlockedReason> {
    // CONFIG-LEVEL gates, in the planner's own order. These outrank every
    // per-key check because they refuse the LANE, or the row on that lane,
    // not the verdict's evidence. A verdict here is real but can never fire.
    if !gates.config.capability.enabled {
        return Some(PreflightBlockedReason::CapabilityDisabled);
    }
    let class = stored_class(gates.config, gates.table, gates.lane, gates.capability_key);
    if !lane_supports_preflight(gates, class.is_some()) {
        return Some(PreflightBlockedReason::UnsupportedLane);
    }
    // The operator MASK, after the lane gates: the mask is about a specific
    // capability on a supported lane, not about a lane the stage would refuse
    // regardless.
    if gates.is_masked {
        return Some(PreflightBlockedReason::MaskedByOverride);
    }
    // PERSISTENCE, in the planner's own order: after the operator mask (which
    // is the operative reason at any writer health -- a healthy writer would
    // not change a masked row's fate) and ahead of every evidence gate (it is
    // not a verdict gate, so reporting a confirmation shortfall here would send
    // an operator looking for evidence that would never help).
    if !gates.writes_durable {
        return Some(PreflightBlockedReason::CapabilityWriterUnhealthy);
    }
    if gates.is_suspended {
        return Some(PreflightBlockedReason::CanarySuspended);
    }
    // A class this build does not carry is UNACTIONABLE, so it is blocked, not
    // unblocked: `None` would report a verdict nothing can act on as one that is
    // rewriting traffic. Not-eligible rather than below-quorum, because there is
    // no quorum for it to be short of.
    let (Some(confirmations), Some(class)) = (gates.confirmations, class) else {
        return Some(PreflightBlockedReason::NotEligible);
    };
    if confirmations < crate::field_verdict::MINIMUM_CONFIRMATIONS {
        return Some(PreflightBlockedReason::NotEligible);
    }
    match class.gate(confirmations, gates.admits_prefix_impact) {
        Ok(()) => None,
        Err(ClassRefusal::BelowQuorum) => Some(PreflightBlockedReason::BelowQuorum),
        Err(ClassRefusal::NoTargetOptIn) => Some(PreflightBlockedReason::NoTargetOptIn),
    }
}

/// Whether the lane this verdict's target sits on is one the pre-flight planner
/// acts on at all, for this verdict's row.
///
/// Reads only the shared attributability decision
/// (`field_repair::attributable_field_lane`) that `plan_field_preflight`
/// reads once per target: the entry exists, is of a kind field repair
/// admits, and carries an attributable base URL (not a forwarded
/// credential, a local hop, or none). The capability kill switch is not
/// read here; the caller checks it first and reports its own reason.
///
/// An attributable lane then also has to carry the row in its view
/// ([`lane_view_carries`]). A key this build's table has no row for
/// (`is_known` is false) skips that check: there is no row to place in or out
/// of a view, and the class gate reports it as not eligible.
fn lane_supports_preflight(gates: &FieldGates<'_>, is_known: bool) -> bool {
    attributable_field_lane(
        gates.config,
        gates.lane.provider_entry(),
        forwards_credential(gates),
    )
    .is_some_and(|lane| !is_known || lane_view_carries(gates, &lane))
}

/// Whether the lane's entry sends the client's own credential. A status read
/// has no `DispatchTarget`, so the fact is read off the operator's entry through
/// the same accessor the chain derives `DispatchTarget::use_forwarded_credential`
/// from, which keeps the two from disagreeing about the same provider.
fn forwards_credential(gates: &FieldGates<'_>) -> bool {
    gates
        .config
        .providers
        .get(gates.lane.provider_entry())
        .is_some_and(|entry| entry.forwarded_base_url().is_some())
}

/// Whether the row view pre-flight reads for `lane` carries the verdict's row.
///
/// The view comes from the same `for_lane` accessor, with the same entry
/// kind and egress, that the planner reads for an attributable target, so
/// a row the planner never considers on this lane is never reported as
/// waiting on evidence there. A carried-member key has no row and no view:
/// the planner considers it on the lane that learned it.
fn lane_view_carries(gates: &FieldGates<'_>, lane: &AttributableLane<'_>) -> bool {
    let view = gates.table.for_lane(lane.provider_kind, Some(lane.egress));
    view.names_row(gates.capability_key).is_some()
        || removable_member(gates.config, view, gates.lane, gates.capability_key)
}

/// The class of the edit a stored `key` stands for on `lane`: its row's, or a
/// removal's for a member the generic arm removes there.
pub(super) fn stored_class(
    config: &Config,
    table: FieldRepairTable,
    lane: &StateKey,
    key: &str,
) -> Option<TransformClass> {
    transform_class_of_capability_key(table, key)
        .or_else(|| removable_member(config, table, lane, key).then_some(TransformClass::Envelope))
}

/// Whether `key` names, on `lane`, a member the generic arm removes: one a client
/// carries, or a setting configured for every model of the lane.
fn removable_member(config: &Config, table: FieldRepairTable, lane: &StateKey, key: &str) -> bool {
    carried_member_path_of_capability_key(table, key).is_some()
        || (table.names_row(key).is_none()
            && crate::field_capability::field_capability_path(key)
                .is_some_and(|path| super::config_value::is_setting_of(config, lane, path)))
}

/// The answer for the verdict `gates` describes, with `value` stored for the
/// row's own incarnation.
///
/// The unscoped table is the vocabulary a request's field keys are read from, so
/// a key outside it never orders a chain: its field is repaired before sending
/// or after a refusal, wherever this build repairs the lane at all.
fn answer(gates: &FieldGates<'_>, value: Option<VerdictValue>) -> RefusalAnswer {
    let Some(row) = gates.table.names_row(gates.capability_key) else {
        let lane = repairable_field_lane(
            gates.config,
            gates.lane.provider_entry(),
            forwards_credential(gates),
        )
        .filter(|lane| lane_view_carries(gates, lane));
        let Some(lane) = lane else {
            return RefusalAnswer::SendAsAsked;
        };
        // A member the generic arm removes has no row; a row confined to some
        // lanes answers from its own.
        let edit = gates
            .table
            .for_lane(lane.provider_kind, Some(lane.egress))
            .names_row(gates.capability_key)
            .map_or(Ok(RequestEdit::Removed), |row| {
                stored_edit(row, value).map(|edit| RequestEdit::of_row(row, edit))
            });
        return RefusalAnswer::Adjust(edit.ok().filter(|_| blocked_reason(gates).is_none()));
    };
    match stored_edit(row, value) {
        Ok(edit) if blocked_reason(gates).is_none() => {
            RefusalAnswer::Adjust(Some(RequestEdit::of_row(row, edit)))
        }
        _ => RefusalAnswer::MoveTarget,
    }
}
