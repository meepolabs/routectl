//! The generic arm of the reactive field repair: a member the client sent in
//! a node carrier (message, content part, custom tool, system block) or as a
//! top-level `provider_extras` key, or a setting of the operator's
//! `payload_extras` at any depth, refused by name.
//!
//! The closed table cannot name such a member: its name is the client's or the
//! config's. A setting is removed at exactly the place the refusal was laid to.
//! For a client's member this arm acts only on a path that is EXACTLY the
//! position of a member a carrier holds, segment for segment, and removes that
//! key from every carrier at that position and nothing else. A parent, a child,
//! or a typed field at the same position names no carried member, so it removes
//! nothing; typed fields never sit in a carrier, so no typed field is
//! reachable. Verbatim nodes (`ContentPart::Other`, `ToolDef::Other`) and
//! sidecars are not carriers.
//!
//! A member step settles through the plan like a closed-table step: it is
//! pending until the repaired retry succeeds or is refused for a different
//! field, and only then commits `field:<path>` through its own guard.

use std::sync::Arc;
use std::time::Instant;

use routectl_core::capability::SignalTier;
use routectl_core::wire_check::{EditKind, EditSite, IngressDialect, WirePath};
use routectl_core::{
    ChatRequest, ContentPart, Message, MessageContent, Role, SystemContent, ToolDef,
};
use routectl_providers::openai_compat::PARALLEL_TOOL_CALLS_KEY;
use serde_json::{Map, Value};

use crate::field_verdict::{FieldAdmission, FieldRepairGuard, FieldVerdictKey};

use super::super::super::DispatchMeta;
use super::super::super::config_value;
use super::super::super::edit_declare::declare;
use super::super::super::rejection_parser::{FieldIdentity, RawPath};
use super::super::super::repair_budget::RepairBudget;
use super::super::{FIELD_ACTION_DROP_REPAIR, FIELD_ACTION_LOSSY_DROP_REPAIR, FieldRepairHandle};
use super::{FieldRepairPlan, PastValue, SettledStep};

/// The top-level member a Messages request names its region in.
pub(in crate::router) const INFERENCE_GEO_KEY: &str = "inference_geo";

/// The region the provider documents as its default: leaving it out asks for
/// the same.
const DEFAULT_REGION: &str = "global";

/// Whether the member at `path` is, or lies in, a region `req` asks for that is
/// not exactly [`DEFAULT_REGION`]. Leaving that out would move the request to
/// another place without telling the client.
pub(in crate::router) fn is_chosen_region<S: AsRef<str>>(req: &ChatRequest, path: &[S]) -> bool {
    path.first()
        .is_some_and(|root| root.as_ref() == INFERENCE_GEO_KEY)
        && req
            .provider_extras
            .as_ref()
            .and_then(|extras| extras.get(INFERENCE_GEO_KEY))
            .is_some_and(|region| region.as_str() != Some(DEFAULT_REGION))
}

/// Where a node carrier sits in a canonical request. [`Carrier::position`] is
/// the index-free segments of the wire path its members are emitted under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Carrier {
    /// The client's top-level `provider_extras` keys.
    TopLevel,
    /// `Message.extras`.
    Message,
    /// The extras of a typed content part.
    Part,
    /// `CustomTool.extras`.
    Tool,
    /// `SystemBlock.extras`.
    SystemBlock,
}

impl Carrier {
    const ALL: [Self; 5] = [
        Self::TopLevel,
        Self::Message,
        Self::Part,
        Self::Tool,
        Self::SystemBlock,
    ];

    /// The position in a body of the format `wire`, or `None` when that format
    /// has no such node.
    const fn position(self, wire: IngressDialect) -> Option<&'static [&'static str]> {
        Some(match (self, wire) {
            (Self::TopLevel, _) => &[],
            (Self::Message, IngressDialect::Responses) => &["input"],
            (Self::Part, IngressDialect::Responses) => &["input", "content"],
            (Self::SystemBlock, IngressDialect::Responses) => return None,
            (Self::Message, _) => &["messages"],
            (Self::Part, _) => &["messages", "content"],
            (Self::Tool, _) => &["tools"],
            (Self::SystemBlock, _) => &["system"],
        })
    }
}

/// The wire pointer pattern a removal of `key` from every carrier at `position`
/// is declared under: each segment of a position names a list.
fn pointer(position: &[&str], key: &str) -> String {
    let lists: String = position.iter().map(|list| format!("/{list}/*")).collect();
    format!("{lists}/{key}")
}

/// Whether `key` in a carrier of `kind` is a member the client sent
/// unmodeled. A top-level extras key spelled as a canonical request field is
/// one routectl writes itself, never a client unknown.
fn is_client_member(kind: Carrier, key: &str) -> bool {
    kind != Carrier::TopLevel || !routectl_core::is_canonical_request_key(key)
}

/// Whether the content parts of `message` sit at the part position of `wire`: a
/// Responses body holds those of a tool's output under `output` instead.
fn holds_parts(message: &Message, wire: IngressDialect) -> bool {
    wire != IngressDialect::Responses || !matches!(message.role, Role::Tool)
}

/// The carrier maps of `kind` in `req`, sent in the format `wire`.
fn carriers(req: &ChatRequest, kind: Carrier, wire: IngressDialect) -> Vec<&Map<String, Value>> {
    match kind {
        Carrier::TopLevel => req
            .provider_extras
            .as_ref()
            .and_then(Value::as_object)
            .into_iter()
            .collect(),
        Carrier::Message => req.messages.iter().map(|message| &message.extras).collect(),
        Carrier::Part => req
            .messages
            .iter()
            .filter(|message| holds_parts(message, wire))
            .filter_map(|message| match &message.content {
                MessageContent::Parts(parts) => Some(parts),
                _ => None,
            })
            .flatten()
            .filter_map(|part| match part {
                ContentPart::Known(known) => Some(part_extras(known)),
                ContentPart::Other { .. } => None,
            })
            .collect(),
        Carrier::Tool => req
            .tools
            .iter()
            .flatten()
            .filter_map(|tool| match tool {
                ToolDef::Custom(tool) => Some(&tool.extras),
                ToolDef::Other(_) => None,
            })
            .collect(),
        Carrier::SystemBlock => match &req.system {
            Some(SystemContent::Blocks(blocks)) => {
                blocks.iter().map(|block| &block.extras).collect()
            }
            _ => Vec::new(),
        },
    }
}

/// Apply `remove` to every carrier map of `kind` in `req`. Clones the shared
/// message list only when `kind` lives in it.
fn for_each_carrier_mut(
    req: &mut ChatRequest,
    kind: Carrier,
    wire: IngressDialect,
    mut remove: impl FnMut(&mut Map<String, Value>),
) {
    match kind {
        Carrier::TopLevel => {
            if let Some(extras) = req.provider_extras.as_mut().and_then(Value::as_object_mut) {
                remove(extras);
            }
        }
        Carrier::Message => {
            for message in Arc::make_mut(&mut req.messages) {
                remove(&mut message.extras);
            }
        }
        Carrier::Part => {
            for message in Arc::make_mut(&mut req.messages)
                .iter_mut()
                .filter(|message| holds_parts(message, wire))
            {
                if let MessageContent::Parts(parts) = &mut message.content {
                    for part in parts {
                        if let ContentPart::Known(known) = part {
                            remove(part_extras_mut(known));
                        }
                    }
                }
            }
        }
        Carrier::Tool => {
            for tool in req.tools.iter_mut().flatten() {
                if let ToolDef::Custom(tool) = tool {
                    remove(&mut tool.extras);
                }
            }
        }
        Carrier::SystemBlock => {
            if let Some(SystemContent::Blocks(blocks)) = &mut req.system {
                for block in blocks {
                    remove(&mut block.extras);
                }
            }
        }
    }
}

const fn part_extras(part: &routectl_core::KnownContentPart) -> &Map<String, Value> {
    use routectl_core::KnownContentPart as Part;
    match part {
        Part::Text { extras, .. }
        | Part::Image { extras, .. }
        | Part::ImageUrl { extras, .. }
        | Part::File { extras, .. }
        | Part::Document { extras, .. }
        | Part::ToolUse { extras, .. }
        | Part::ToolResult { extras, .. }
        | Part::Thinking { extras, .. }
        | Part::RedactedThinking { extras, .. } => extras,
    }
}

const fn part_extras_mut(part: &mut routectl_core::KnownContentPart) -> &mut Map<String, Value> {
    use routectl_core::KnownContentPart as Part;
    match part {
        Part::Text { extras, .. }
        | Part::Image { extras, .. }
        | Part::ImageUrl { extras, .. }
        | Part::File { extras, .. }
        | Part::Document { extras, .. }
        | Part::ToolUse { extras, .. }
        | Part::ToolResult { extras, .. }
        | Part::Thinking { extras, .. }
        | Part::RedactedThinking { extras, .. } => extras,
    }
}

/// The carrier kind holding the member `path` names in `req`, sent in the format
/// `wire`, or `None` when no carrier holds exactly that member.
fn carried_member(req: &ChatRequest, path: &[&str], wire: IngressDialect) -> Option<Carrier> {
    let (key, position) = path.split_last()?;
    Carrier::ALL.into_iter().find(|&kind| {
        kind.position(wire) == Some(position)
            && is_client_member(kind, key)
            && carriers(req, kind, wire)
                .into_iter()
                .any(|map| map.contains_key(*key))
    })
}

/// Whether a carrier of `req`, sent in the format `wire`, holds exactly the member
/// `path` names.
pub(in crate::router) fn carries_member(
    req: &ChatRequest,
    path: &RawPath,
    wire: IngressDialect,
) -> bool {
    let segments: Vec<&str> = path.segments().collect();
    carried_member(req, &segments, wire).is_some()
}

/// Remove the member `key` from every carrier of `kind` in `req`, returning how
/// many carriers held it.
fn remove_member(req: &mut ChatRequest, kind: Carrier, wire: IngressDialect, key: &str) -> usize {
    let mut removed = 0;
    for_each_carrier_mut(req, kind, wire, |map| {
        removed += usize::from(map.remove(key).is_some());
    });
    removed
}

/// Whose member a refusal was attributed to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::router) enum MemberOwner {
    /// A setting of the operator's `payload_extras`, at exactly the refused
    /// path.
    Config,
    Client,
}

/// Where a member the generic arm may remove sits.
#[derive(Clone, Copy)]
enum MemberPlace {
    /// A setting of the operator's `payload_extras`, at any depth, with
    /// whatever the client set under it.
    Config,
    /// A client's member, in a body of the format.
    Carried(Carrier, IngressDialect),
}

impl MemberPlace {
    /// Take the member `path` names off `req`, returning the wire pointer
    /// pattern the removal is declared under, or `None` when nothing was there.
    fn take(self, req: &mut ChatRequest, path: &[&str]) -> Option<String> {
        match self {
            Self::Config => {
                let (key, parents) = path.split_last()?;
                let taken = if path == [PARALLEL_TOOL_CALLS_KEY] {
                    routectl_providers::openai_compat::take_parallel_choice(req)
                } else {
                    parents
                        .iter()
                        .try_fold(req.provider_extras.as_mut()?, |node, key| node.get_mut(key))?
                        .as_object_mut()?
                        .remove(*key)
                        .is_some()
                };
                taken.then(|| WirePath::from_segments(path.iter().copied()).pattern())
            }
            Self::Carried(kind, wire) => {
                let (key, position) = path.split_last()?;
                (remove_member(req, kind, wire, key) > 0).then(|| pointer(position, key))
            }
        }
    }
}

/// The carrier kind whose members sit at exactly `segments` in a body of the
/// format `wire`: a carrier position plus one client member key that the
/// capability strip does not own. A structural answer, so it holds for a persisted path whatever a
/// request carries.
fn member_carrier(segments: &[&str], wire: IngressDialect) -> Option<Carrier> {
    let (key, position) = segments.split_last()?;
    if crate::capability_strip::strippable_keys().any(|owned| owned == *key) {
        return None;
    }
    Carrier::ALL
        .into_iter()
        .find(|&kind| kind.position(wire) == Some(position) && is_client_member(kind, key))
}

/// Whether the index-free dotted `path` names a carried client member the
/// generic arm can remove in some format: the paths its verdicts are keyed on.
pub(in crate::router) fn is_carried_member_path(path: &str) -> bool {
    let segments: Vec<&str> = path.split('.').collect();
    IngressDialect::ALL
        .into_iter()
        .any(|wire| member_carrier(&segments, wire).is_some())
}

/// The index-free dotted paths of every client member `req` carries in a
/// carrier, as a body of the format `wire` places it, each once, in sorted order.
pub(in crate::router) fn carried_member_paths(
    req: &ChatRequest,
    wire: IngressDialect,
) -> Vec<String> {
    let mut paths = std::collections::BTreeSet::new();
    for kind in Carrier::ALL {
        let Some(position) = kind.position(wire) else {
            continue;
        };
        for map in carriers(req, kind, wire) {
            for key in map.keys() {
                let segments: Vec<&str> = position.iter().copied().chain([key.as_str()]).collect();
                if member_carrier(&segments, wire).is_some() {
                    paths.insert(segments.join("."));
                }
            }
        }
    }
    paths.into_iter().collect()
}

/// A clone of `req` without the member `path` names, a config setting or, on a
/// lane that sends the client's format `wire`, a member of any carrier at that
/// exact position, with the wire pointer pattern
/// the removal is declared under. `None` when no carrier held it, or it is still carried after.
pub(in crate::router) fn without_carried_member(
    req: &ChatRequest,
    path: &str,
    wire: Option<IngressDialect>,
) -> Option<(ChatRequest, String)> {
    let segments: Vec<&str> = path.split('.').collect();
    let place = if config_value::sets(req, &segments) {
        MemberPlace::Config
    } else {
        let wire = wire?;
        MemberPlace::Carried(member_carrier(&segments, wire)?, wire)
    };
    let mut scratch = req.clone();
    let pointer = place.take(&mut scratch, &segments)?;
    wire.is_none_or(|wire| carried_member(&scratch, &segments, wire).is_none())
        .then_some((scratch, pointer))
}

/// Whether the body `req` becomes states the client's request for one tool
/// call per reply, with a tool to call. `asked` is
/// [`asks_one_call`](config_value::asks_one_call) of the client's request.
pub(in crate::router) fn states_client_choice(req: &ChatRequest, asked: bool) -> bool {
    states_one_call(req) && config_value::is_one_call_the_clients(req, asked)
}

/// Whether the member drop that made `after` loses the client's request for
/// one tool call per reply. `was_stated` is [`states_client_choice`] of the
/// request before the drop.
pub(in crate::router) fn member_drop_loses_choice(was_stated: bool, after: &ChatRequest) -> bool {
    was_stated && !states_one_call(after)
}

fn states_one_call(req: &ChatRequest) -> bool {
    req.routectl_internal
        .egress
        .is_some_and(|egress| routectl_providers::egress_states_one_call(egress, req))
}

/// Whether `req` carries any member the generic arm could be asked to
/// remove: a client top-level extras key or a non-empty node carrier.
pub(in crate::router) fn carries_unmodeled_members(req: &ChatRequest) -> bool {
    // Chat holds the parts of every message at one position, so this reads all.
    Carrier::ALL.into_iter().any(|kind| {
        carriers(req, kind, IngressDialect::Chat)
            .into_iter()
            .any(|map| !map.is_empty())
    })
}

/// One applied member removal awaiting settlement.
pub(super) struct MemberStep<'a> {
    path: RawPath,
    /// The index-free dotted path, the verdict key's path and the repair
    /// record's member path.
    dotted: String,
    /// The record's action token.
    action: &'static str,
    tier: SignalTier,
    reject_status: u16,
    handle: Option<FieldRepairHandle>,
    guard: Option<FieldRepairGuard<'a>>,
}

impl MemberStep<'_> {
    pub(super) fn identity(&self) -> FieldIdentity {
        FieldIdentity::of_member(self.path.segments())
    }

    /// Persist this step's verdict, or release its guard when it holds none.
    /// A member step answers a refused member, never a refused value, so it
    /// always teaches when it can settle.
    pub(super) fn commit(self, request_features: &[String], now: Instant) -> SettledStep {
        let learned = self.guard.and_then(|guard| {
            guard.commit(
                self.tier,
                None,
                self.reject_status,
                request_features.to_vec(),
                now,
            )
        });
        SettledStep {
            handle: self.handle,
            learned,
        }
    }
}

/// The guard a member step settles through, read before the mutation.
enum MemberClaim<'a> {
    Held(FieldRepairGuard<'a>),
    /// A non-settling plan, a sibling request holds the slot, or a verdict
    /// already acts: repair the attempt and settle nothing.
    Unheld,
}

impl<'a> FieldRepairPlan<'a> {
    /// Remove the member `path` names from `attempt_req`, for a rejection
    /// already attributed to its `owner`: a config setting, on any lane, or a
    /// member the client sent unchanged on a fidelity lane, from every carrier at
    /// exactly that position. A client's rejection never removes a setting.
    ///
    /// `Some(status)`: the member was removed, one repair was charged, the
    /// removal was declared, and a step awaits settlement. `None`: nothing
    /// changed and nothing was charged -- the owner holds no such member, it is
    /// a chosen region ([`is_chosen_region`]), this
    /// target already repaired it, the allowance is spent, or the verdict cannot
    /// be keyed or acts.
    pub(in crate::router) fn apply_member(
        &mut self,
        (path, owner): (&RawPath, MemberOwner),
        tier: SignalTier,
        attempt_req: &mut ChatRequest,
        meta: &mut DispatchMeta,
        budget: &mut RepairBudget,
        reject_status: u16,
    ) -> Option<u16> {
        let segments: Vec<&str> = path.segments().collect();
        let identity = FieldIdentity::of_member(segments.iter().copied());
        if self.past_values(&identity).next().is_some() {
            return None;
        }
        let place = match owner {
            MemberOwner::Config => MemberPlace::Config,
            MemberOwner::Client => {
                let wire = self.wire?;
                MemberPlace::Carried(carried_member(attempt_req, &segments, wire)?, wire)
            }
        };
        if is_chosen_region(attempt_req, &segments) {
            return None;
        }
        let dotted = segments.join(".");
        if !budget.check_or_mark_refusal() {
            return None;
        }
        let claim = self.claim_member(&dotted)?;
        let was_stated = states_client_choice(attempt_req, self.asked_one_call);
        let pointer = place.take(attempt_req, &segments)?;
        let charged = budget.draw();
        debug_assert!(charged, "check_or_mark_refusal held before the mutation");
        if self.wire.is_some() {
            declare(
                attempt_req,
                EditSite::FieldRepair,
                pointer,
                EditKind::Remove,
            );
        }
        for candidate in &mut self.candidates {
            drop(candidate.guard.take());
        }
        super::super::super::replay_repair::restamp_calibration_estimate(attempt_req, meta);
        self.history.push((identity, PastValue::Removed));
        self.members.push(MemberStep {
            path: path.clone(),
            dotted,
            action: if member_drop_loses_choice(was_stated, attempt_req) {
                FIELD_ACTION_LOSSY_DROP_REPAIR
            } else {
                FIELD_ACTION_DROP_REPAIR
            },
            tier,
            reject_status,
            handle: None,
            guard: match claim {
                MemberClaim::Held(guard) => Some(guard),
                MemberClaim::Unheld => None,
            },
        });
        self.applied = true;
        Some(reject_status)
    }

    /// The guard a member step on `dotted` settles through. A settling plan
    /// that cannot key the member, or whose admission is refused, repairs
    /// nothing; one on which a sibling holds the slot or a verdict already
    /// acts repairs without a guard.
    fn claim_member(&self, dotted: &str) -> Option<MemberClaim<'a>> {
        let Some(admission) = self.reclaim.as_ref() else {
            return Some(MemberClaim::Unheld);
        };
        let key = FieldVerdictKey::new(&admission.lane, dotted, admission.provider_kind)?;
        match admission.registry.admit_provisional_as(
            &key,
            &admission.base_url,
            admission.admission,
            Instant::now(),
        ) {
            FieldAdmission::Admitted(guard) => Some(MemberClaim::Held(guard)),
            FieldAdmission::Contended | FieldAdmission::Acting => Some(MemberClaim::Unheld),
            FieldAdmission::Refused => None,
        }
    }

    /// The latest member step's dotted path and action token, for its repair
    /// record.
    pub(in crate::router) fn latest_member_record(&self) -> Option<(String, &'static str)> {
        self.members
            .last()
            .map(|step| (step.dotted.clone(), step.action))
    }

    /// Bind the latest member step to the request record `handle` names.
    pub(in crate::router) fn stamp_latest_member(&mut self, handle: FieldRepairHandle) {
        if let Some(step) = self.members.last_mut() {
            step.handle = Some(handle);
        }
    }
}
