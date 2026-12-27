//! Capability strip policy + the single request interceptor.
//!
//! Two decisions live here, both data-driven and const-style like
//! `capability_matcher.rs`:
//!
//! - [`action_for`] -- the single policy consult point. Given a feature
//!   key, decide whether a target that only-fails on it should be routed
//!   away from ([`CapabilityAction::RouteAway`]) or have the capability
//!   stripped in place ([`CapabilityAction::Strip`]). The essentials
//!   (`structured_output`, `computer_use`, `web_search`) are listed
//!   EXPLICITLY as route-away for intent; the droppables come from the
//!   `STRIP_ACTIONS` table (also what [`strippable_keys`] enumerates, so
//!   the two can never disagree), and a key in neither falls through to
//!   the fail-closed default -- an unmapped key is treated as essential
//!   and never auto-stripped, because silently corrupting the request
//!   semantics is the non-recoverable harm.
//! - [`strip_plan`] -- the per-key transform. Data-driven and able to
//!   remove a capability across MORE THAN ONE request surface (a tool in
//!   `tools`, a token in `anthropic_beta`, a key in `provider_extras`),
//!   not a single-path delete.
//!
//! [`StripKind::AssistantReasoning`] has no `strip_plan` row and is applied
//! nowhere in this module: which replayed reasoning artifacts are portable
//! depends on the TARGET LANE's replay scheme, not on the capability key
//! alone, so that transform lives in the router's replay-repair module behind
//! the wrapper that also re-stamps the calibration estimate.
//!
//! [`StripInterceptor`] applies the transform under the snapshot ->
//! strip -> validate -> rollback discipline: detect before any mutation,
//! snapshot the touched fields, remove in sorted key order,
//! then a NARROW post-strip check for strip-CREATED hazards only. On a
//! hazard the snapshot is restored and the caller falls back to
//! route-away for that attempt.
//!
//! # Seeded table (precision over recall)
//!
//! - `advisor` -> `Strip(ToolParam)`. A real Anthropic server tool that
//!   Bedrock InvokeModel rejects; stripping the tool shape lets the
//!   request proceed. Its RELATED beta token is not determinable from
//!   the current codebase, so none is fabricated: advisor strips only
//!   its grounded surface, the tool shape.
//! - `context_management` -> `Strip(BetaFlag)` primary, but its
//!   transform spans TWO grounded surfaces: the `context-management-*`
//!   `anthropic_beta` token AND the `context_management` `provider_extras`
//!   body key. This is the grounded multi-surface droppable.
//!
//! - `tool_changes` -> `Strip(HistoryBlocks)`. The `tool_addition` /
//!   `tool_removal` blocks of prior system turns, which a model that does
//!   not take mid-conversation tool changes refuses (a captured Bedrock
//!   400). The turn's text stays; only the blocks go.
//!
//! Further beta-flag / body-key droppables are added only when grounded
//! in a real capability key; an unverified droppable stays out, since
//! the route-away default is always safe.

use serde_json::Value;

use routectl_core::capability::{COMPUTER_USE, REASONING_REPLAY, STRUCTURED_OUTPUT, WEB_SEARCH};
use routectl_core::error::Error;
use routectl_core::tool_def::{AllowedTools, freeform_tool_name};
use routectl_core::{ChatRequest, ContentPart, MessageContent, RefusalReason, Role, ToolDef};
use routectl_providers::anthropic_api::CONTEXT_MANAGEMENT_BETA;

use crate::beta_capability::capability_key_is_beta;
use crate::feature_keys::{TOOL_CHANGES, is_tool_change_block, strip_date_suffix};

/// Feature key for the Anthropic `advisor` server tool.
pub const ADVISOR: &str = "advisor";
/// Feature key for the Anthropic context-management beta.
pub const CONTEXT_MANAGEMENT: &str = "context_management";

/// What to do with a target that only fails on a given capability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapabilityAction {
    /// The capability is essential (or unknown): route the request to a
    /// target that supports it; never strip.
    RouteAway,
    /// The capability is droppable: strip it in place and proceed. The
    /// carried [`StripKind`] names the primary surface for intent; the
    /// full transform lives in [`strip_plan`] and may span more.
    Strip(StripKind),
}

/// The request surface a strip primarily touches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StripKind {
    /// A tool definition in `ChatRequest::tools`.
    ToolParam,
    /// A token in `ChatRequest::anthropic_beta`.
    BetaFlag,
    /// Content blocks inside prior `role: "system"` turns of
    /// `ChatRequest::messages`; the turns themselves stay.
    HistoryBlocks,
    /// Replayed reasoning artifacts echoed on assistant turns. Unlike the
    /// other kinds this transform is LANE-PARAMETERIZED -- which artifacts
    /// are portable depends on the target lane's replay scheme -- so it lives
    /// in the router's replay-repair module rather than in the key-only
    /// [`strip_plan`] table, and the interceptor skips it.
    AssistantReasoning,
}

/// The result of running the interceptor over a request.
#[derive(Debug)]
pub enum Outcome {
    /// Nothing matched; the request is untouched.
    Unchanged,
    /// At least one capability was stripped and the result passed the
    /// post-strip check.
    Stripped,
    /// The request was NOT dispatched: a rolled-back post-strip hazard
    /// (snapshot restored).
    Reject(Error),
}

/// The vetted inputs for one interceptor run: the capability keys the
/// dispatch layer has decided to strip.
#[derive(Debug, Clone, Default)]
pub struct StripContext {
    /// Capability keys to strip. De-duplicated and sorted internally, so
    /// call order never affects the output.
    pub keys: Vec<String>,
}

/// The droppable namespace: every key that strips, paired with the primary
/// surface its strip touches. THE single source for both directions of the
/// question -- [`action_for`] resolves a `Strip` verdict through this table
/// and [`strippable_keys`] enumerates it -- so a new droppable added here
/// widens the config accept set in the same edit, and no second list can
/// fall behind. A key absent from the table falls through to the
/// fail-closed `RouteAway` default.
const STRIP_ACTIONS: &[(&str, StripKind)] = &[
    (ADVISOR, StripKind::ToolParam),
    (CONTEXT_MANAGEMENT, StripKind::BetaFlag),
    (TOOL_CHANGES, StripKind::HistoryBlocks),
    (REASONING_REPLAY, StripKind::AssistantReasoning),
];

/// The single policy consult point. See the module docs.
///
/// Every key in the beta-flag namespace strips as [`StripKind::BetaFlag`]
/// through a namespace arm rather than a [`STRIP_ACTIONS`] row: the namespace
/// is open-ended, so it widens neither [`strippable_keys`] nor the operator
/// `[capability] essential` accept set.
pub fn action_for(feature_key: &str) -> CapabilityAction {
    match feature_key {
        WEB_SEARCH | COMPUTER_USE | STRUCTURED_OUTPUT => CapabilityAction::RouteAway,
        _ if capability_key_is_beta(feature_key) => CapabilityAction::Strip(StripKind::BetaFlag),
        _ => STRIP_ACTIONS
            .iter()
            .find(|(key, _)| *key == feature_key)
            .map_or(CapabilityAction::RouteAway, |(_, kind)| {
                CapabilityAction::Strip(*kind)
            }),
    }
}

/// Every key [`action_for`] maps to a `Strip` action, derived from the one
/// [`STRIP_ACTIONS`] table that produces those verdicts. Config validation
/// reads it so the operator-facing accept set auto-extends the moment a new
/// droppable lands in the table.
///
/// `pub` only because this whole module is `pub(crate)`: the effective
/// visibility is crate-internal, and this is not a public-API commitment.
pub fn strippable_keys() -> impl Iterator<Item = &'static str> {
    STRIP_ACTIONS.iter().map(|(key, _)| *key)
}

/// Whether [`action_for`] maps `feature_key` to a `Strip` action.
pub fn is_strippable(feature_key: &str) -> bool {
    strippable_keys().any(|key| key == feature_key)
}

/// [`action_for`] as an operator's `[capability] essential` list modifies
/// it: a listed key becomes [`CapabilityAction::RouteAway`], every other
/// key keeps its baked verdict. A stateless query-time transform, re-read
/// from config on every consult -- it holds no state and expires nothing.
///
/// Tightening only: a listed key that already routes away is unchanged,
/// and no list entry can ever turn a baked route-away into a strip.
///
/// `action_for` itself stays a pure baked table because the interceptor
/// documents purity in `(req, ctx)`; an essential-flagged key is routed
/// away upstream of dispatch and so never reaches the interceptor.
///
/// `pub` only because this whole module is `pub(crate)` -- see
/// [`strippable_keys`].
pub fn effective_action_for(feature_key: &str, essential: &[String]) -> CapabilityAction {
    if essential.iter().any(|key| key == feature_key) {
        return CapabilityAction::RouteAway;
    }
    action_for(feature_key)
}

/// The surfaces a single capability's strip touches. A `None`/empty
/// field means that surface carries no target for this capability.
struct StripPlan {
    /// Date-stripped tool `type` to remove from `tools`.
    tool_type: Option<&'static str>,
    /// Whether the tool-change blocks of prior system turns are removed.
    tool_change_blocks: bool,
    /// `anthropic_beta` tokens to remove (exact match).
    beta_tokens: &'static [&'static str],
    /// `provider_extras` top-level keys to remove.
    body_keys: &'static [&'static str],
}

/// The `anthropic_beta` tokens a strip of `feature_key` removes. Empty
/// for route-away keys, unknowns, and strip keys with no beta surface.
/// The dispatch layer's operator-floor-pin guard reads this: a strip
/// whose beta token an operator pins to the wire is re-added downstream
/// (the Bedrock egress spares and the Anthropic-API egress re-adds the
/// `operator_betas` floor), so
/// stripping such a token is a false success -- the feature must route
/// away instead of stripping.
pub fn strip_beta_tokens(feature_key: &str) -> &'static [&'static str] {
    strip_plan(feature_key).map_or(&[], |plan| plan.beta_tokens)
}

/// The per-key transform, mirroring the const-style table of
/// `action_for`. `None` for any key with no strip transform (route-away
/// keys and unknowns).
///
/// [`REASONING_REPLAY`] deliberately has no row: its transform depends on
/// the TARGET LANE, not on the key alone, so it lives in
/// `strip_replay_artifacts` and the interceptor skips it.
fn strip_plan(feature_key: &str) -> Option<StripPlan> {
    match feature_key {
        ADVISOR => Some(StripPlan {
            tool_type: Some(ADVISOR),
            tool_change_blocks: false,
            beta_tokens: &[],
            body_keys: &[],
        }),
        CONTEXT_MANAGEMENT => Some(StripPlan {
            tool_type: None,
            tool_change_blocks: false,
            beta_tokens: &[CONTEXT_MANAGEMENT_BETA],
            body_keys: &[CONTEXT_MANAGEMENT],
        }),
        TOOL_CHANGES => Some(StripPlan {
            tool_type: None,
            tool_change_blocks: true,
            beta_tokens: &[],
            body_keys: &[],
        }),
        _ => None,
    }
}

/// The single request interceptor. One trait, one impl, one call site
/// (foundations defers the framework to a second consumer).
pub trait RequestInterceptor {
    /// Apply the interceptor to a per-attempt request clone. Pure in
    /// `(req, ctx)`: two runs over identical input produce byte-identical
    /// output. The caller's original request is never passed here.
    fn apply(&self, req: &mut ChatRequest, ctx: &StripContext) -> Outcome;
}

/// Strips droppable capabilities under the snapshot / validate / rollback
/// discipline.
#[derive(Debug, Default, Clone, Copy)]
pub struct StripInterceptor;

/// One surface's rollback state: either it was never touched, or it
/// carries the pre-strip value to restore. Avoids an `Option<Option<T>>`
/// for the fields that are themselves `Option`.
enum FieldSnapshot<T> {
    Untouched,
    Restore(T),
}

impl<T> FieldSnapshot<T> {
    /// Capture the surface only when a matched plan touches it, so an
    /// untouched surface is never cloned.
    fn capture(touched: bool, value: impl FnOnce() -> T) -> Self {
        if touched {
            Self::Restore(value())
        } else {
            Self::Untouched
        }
    }
}

/// The surfaces a strip touched, held for rollback. A single-surface
/// strip never clones the others (`tools` can carry many verbose
/// schemas; `provider_extras` is a deep tree). `tool_choice` is absent
/// entirely: it is only READ by `validate_post_strip`, never mutated.
struct Snapshot {
    tools: FieldSnapshot<Option<Vec<ToolDef>>>,
    messages: FieldSnapshot<std::sync::Arc<[routectl_core::Message]>>,
    anthropic_beta: FieldSnapshot<Vec<String>>,
    provider_extras: FieldSnapshot<Option<Value>>,
}

impl RequestInterceptor for StripInterceptor {
    fn apply(&self, req: &mut ChatRequest, ctx: &StripContext) -> Outcome {
        let mut keys: Vec<&str> = ctx.keys.iter().map(String::as_str).collect();
        keys.sort_unstable();
        keys.dedup();

        // Detection only -- no mutation before every key is classified.
        let would_strip: Vec<&str> = keys
            .into_iter()
            .filter(|key| {
                // A beta-namespace key has no StripPlan: the provider withholds
                // its flag at egress, so this interceptor has nothing to remove.
                if capability_key_is_beta(key) {
                    return false;
                }
                match action_for(key) {
                    // The lane-parameterized surface is not a key-only
                    // transform and has no StripPlan by design; it runs
                    // through `strip_replay_artifacts`, not this
                    // interceptor.
                    CapabilityAction::Strip(StripKind::AssistantReasoning)
                    | CapabilityAction::RouteAway => return false,
                    CapabilityAction::Strip(_) => {}
                }
                match strip_plan(key) {
                    Some(plan) => plan_matches(req, &plan),
                    // action_for and strip_plan must stay in lockstep: a
                    // Strip action with no transform would degrade silently
                    // to Unchanged. Fail loud in debug/test; stay
                    // fail-closed (route-away) in release.
                    None => {
                        debug_assert!(
                            false,
                            "action_for maps `{key}` to Strip but strip_plan has no transform"
                        );
                        false
                    }
                }
            })
            .collect();

        if would_strip.is_empty() {
            return Outcome::Unchanged;
        }

        // Snapshot only the surfaces the matched plans actually touch.
        let mut touch_tools = false;
        let mut touch_messages = false;
        let mut touch_beta = false;
        let mut touch_body = false;
        for key in &would_strip {
            if let Some(plan) = strip_plan(key) {
                touch_tools |= plan.tool_type.is_some();
                touch_messages |= plan.tool_change_blocks;
                touch_beta |= !plan.beta_tokens.is_empty();
                touch_body |= !plan.body_keys.is_empty();
            }
        }
        let snapshot = Snapshot {
            tools: FieldSnapshot::capture(touch_tools, || req.tools.clone()),
            messages: FieldSnapshot::capture(touch_messages, || req.messages.clone()),
            anthropic_beta: FieldSnapshot::capture(touch_beta, || req.anthropic_beta.clone()),
            provider_extras: FieldSnapshot::capture(touch_body, || req.provider_extras.clone()),
        };

        for key in &would_strip {
            if let Some(plan) = strip_plan(key) {
                apply_plan(req, &plan);
            }
        }

        if let Err(err) = validate_post_strip(req, touch_tools) {
            restore(req, snapshot);
            return Outcome::Reject(err);
        }

        Outcome::Stripped
    }
}

/// True when at least one of the plan's surfaces carries a target in the
/// request. Read-only.
fn plan_matches(req: &ChatRequest, plan: &StripPlan) -> bool {
    let tool_hit = plan
        .tool_type
        .is_some_and(|tool_type| tools_contains_type(req, tool_type));
    let beta_hit = plan
        .beta_tokens
        .iter()
        .any(|token| req.anthropic_beta.iter().any(|b| b == token));
    let body_hit = plan.body_keys.iter().any(|key| body_contains_key(req, key));
    let history_hit = plan.tool_change_blocks && carries_tool_change_block(req);
    tool_hit || beta_hit || body_hit || history_hit
}

/// Remove every surface named by the plan from the request in place.
fn apply_plan(req: &mut ChatRequest, plan: &StripPlan) {
    if plan.tool_change_blocks {
        strip_tool_change_blocks(req);
    }
    if let Some(tool_type) = plan.tool_type {
        if let Some(tools) = req.tools.as_mut() {
            tools.retain(|tool| !tool_matches_type(tool, tool_type));
        }
        // Normalize an emptied list back to None so egress serialization
        // never emits `tools: []` (skip_serializing_if only skips None).
        // The Anthropic API answers a request with an empty list; what
        // Bedrock Invoke does with one is unmeasured. Done outside
        // the as_mut borrow and only when this plan touched the tools
        // surface, so a beta/body-only strip never disturbs (or fails to
        // snapshot) an untouched tools field.
        if req.tools.as_ref().is_some_and(Vec::is_empty) {
            req.tools = None;
        }
    }
    if !plan.beta_tokens.is_empty() {
        req.anthropic_beta
            .retain(|token| !plan.beta_tokens.contains(&token.as_str()));
    }
    if !plan.body_keys.is_empty()
        && let Some(obj) = req.provider_extras.as_mut().and_then(Value::as_object_mut)
    {
        for key in plan.body_keys {
            obj.remove(*key);
        }
    }
}

/// Remove every tool-change block from the system turns of `req`, keeping
/// each turn and its other parts. A turn left with no parts keeps its place
/// as an empty turn, which the egress omits as it omits any empty system
/// turn. Returns the `(message, part)` positions removed, in order.
pub fn strip_tool_change_blocks(req: &mut ChatRequest) -> Vec<(usize, usize)> {
    let mut removed = Vec::new();
    let mut messages = req.messages.to_vec();
    for (index, msg) in messages.iter_mut().enumerate() {
        if !matches!(msg.role, Role::System) {
            continue;
        }
        let MessageContent::Parts(parts) = &mut msg.content else {
            continue;
        };
        let mut position = 0usize;
        parts.retain(|part: &ContentPart| {
            let keep = !is_tool_change_block(part);
            if !keep {
                removed.push((index, position));
            }
            position += 1;
            keep
        });
    }
    if !removed.is_empty() {
        req.messages = messages.into();
    }
    removed
}

/// Narrow checker for strip-CREATED hazards ONLY -- not a general
/// `ChatRequest` validator. `stripped_tools` says whether the strip
/// actually touched the tools surface; when it did not, no tool-surface
/// hazard can be strip-created, so a pre-existing invalid request (e.g. a
/// mandatory `tool_choice` over no tools before this run) is never
/// misclassified as a strip rollback. The two hazards the seeded table
/// can create are a forced `tool_choice` that now names a removed tool,
/// and a mandatory `tool_choice` whose tools the strip emptied.
fn validate_post_strip(req: &ChatRequest, stripped_tools: bool) -> Result<(), Error> {
    if !stripped_tools {
        return Ok(());
    }
    if let Some(forced) = forced_tool_name(req.tool_choice.as_ref())
        && !tools_contains_name(req, forced)
    {
        return Err(Error::Validation(
            format!("capability strip removed tool `{forced}` still forced by tool_choice"),
            RefusalReason::Unrepresentable,
        ));
    }
    if tool_choice_is_mandatory(req.tool_choice.as_ref()) && tools_are_empty(req) {
        return Err(Error::Validation(
            "capability strip emptied tools while tool_choice mandates a tool".to_string(),
            RefusalReason::Unrepresentable,
        ));
    }
    Ok(())
}

/// True when `tool_choice` requires the model to call some tool, across
/// both dialects: Anthropic `{"type":"any"}` / `{"type":"tool"}` and
/// OpenAI `"required"` (string) / `{"type":"function"}` / a list of allowed
/// tools that demands a call. Auto / none / absent do not mandate a tool.
pub fn tool_choice_is_mandatory(tool_choice: Option<&Value>) -> bool {
    let Some(choice) = tool_choice else {
        return false;
    };
    if choice.as_str() == Some("required")
        || AllowedTools::of(choice).is_some_and(|list| list.is_required())
    {
        return true;
    }
    matches!(
        choice
            .as_object()
            .and_then(|obj| obj.get("type"))
            .and_then(Value::as_str),
        Some("any" | "tool" | "function")
    )
}

/// True when the request carries no usable tool (`None` after the
/// emptied-list normalization, or an empty list defensively).
fn tools_are_empty(req: &ChatRequest) -> bool {
    req.tools.as_ref().is_none_or(|tools| tools.is_empty())
}

/// Restore the touched surfaces, undoing a strip. An `Untouched` field
/// was never captured, so it is left as-is.
fn restore(req: &mut ChatRequest, snapshot: Snapshot) {
    if let FieldSnapshot::Restore(tools) = snapshot.tools {
        req.tools = tools;
    }
    if let FieldSnapshot::Restore(messages) = snapshot.messages {
        req.messages = messages;
    }
    if let FieldSnapshot::Restore(anthropic_beta) = snapshot.anthropic_beta {
        req.anthropic_beta = anthropic_beta;
    }
    if let FieldSnapshot::Restore(provider_extras) = snapshot.provider_extras {
        req.provider_extras = provider_extras;
    }
}

/// Whether a system turn of `req` carries a tool-change block.
fn carries_tool_change_block(req: &ChatRequest) -> bool {
    req.messages.iter().any(|msg| {
        matches!(msg.role, Role::System)
            && matches!(&msg.content, MessageContent::Parts(parts)
                if parts.iter().any(is_tool_change_block))
    })
}

fn tools_contains_type(req: &ChatRequest, tool_type: &str) -> bool {
    req.tools
        .as_ref()
        .is_some_and(|tools| tools.iter().any(|tool| tool_matches_type(tool, tool_type)))
}

/// A builtin (`Other`) tool whose date-stripped `type` equals
/// `tool_type`. `Custom` tools are caller-executed functions in every wire
/// form (an OpenAI Chat function included), never builtins, so they never
/// match a tool-type key (mirrors the feature-key derivation).
fn tool_matches_type(tool: &ToolDef, tool_type: &str) -> bool {
    match tool {
        ToolDef::Other(v) => {
            v.get("type").and_then(Value::as_str).map(strip_date_suffix) == Some(tool_type)
        }
        ToolDef::Custom(_) => false,
    }
}

fn tools_contains_name(req: &ChatRequest, name: &str) -> bool {
    req.tools
        .as_ref()
        .is_some_and(|tools| tools.iter().any(|tool| tool_name(tool) == Some(name)))
}

fn tool_name(tool: &ToolDef) -> Option<&str> {
    match tool {
        ToolDef::Custom(c) => Some(c.name.as_str()),
        ToolDef::Other(v) => {
            freeform_tool_name(v).or_else(|| v.get("name").and_then(Value::as_str))
        }
    }
}

fn body_contains_key(req: &ChatRequest, key: &str) -> bool {
    req.provider_extras
        .as_ref()
        .and_then(Value::as_object)
        .is_some_and(|obj| obj.contains_key(key))
}

/// The tool name a forced `tool_choice` names, if any. Handles the
/// Anthropic (`{"type":"tool","name":X}`) and OpenAI
/// (`{"type":"function","function":{"name":X}}`) shapes; every other
/// shape (auto / any / none / string) forces no specific tool.
fn forced_tool_name(tool_choice: Option<&Value>) -> Option<&str> {
    let obj = tool_choice?.as_object()?;
    match obj.get("type").and_then(Value::as_str) {
        Some("tool") => obj.get("name").and_then(Value::as_str),
        Some("function") => obj
            .get("function")
            .and_then(Value::as_object)
            .and_then(|f| f.get("name"))
            .and_then(Value::as_str),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use routectl_core::capability::WELL_KNOWN_CAPABILITY_KEYS;
    use routectl_core::{
        BEDROCK_MANTLE, Message, MessageContent, ReasoningDetail, ReasoningDetailKind, Role,
    };
    use serde_json::json;

    fn other_tool(value: Value) -> ToolDef {
        ToolDef::Other(value)
    }

    fn ctx(keys: &[&str]) -> StripContext {
        StripContext {
            keys: keys.iter().map(|k| (*k).to_string()).collect(),
        }
    }

    // --- action_for table ---

    #[test]
    fn essentials_route_away() {
        // Arrange / Act / Assert -- the three essentials are explicit
        // route-away for intent.
        for key in [WEB_SEARCH, COMPUTER_USE, STRUCTURED_OUTPUT] {
            assert_eq!(action_for(key), CapabilityAction::RouteAway, "key {key}");
        }
    }

    #[test]
    fn advisor_strips_as_tool_param() {
        // Act
        let action = action_for("advisor");

        // Assert
        assert_eq!(action, CapabilityAction::Strip(StripKind::ToolParam));
    }

    #[test]
    fn context_management_strips_as_beta_flag() {
        // Act
        let action = action_for("context_management");

        // Assert
        assert_eq!(action, CapabilityAction::Strip(StripKind::BetaFlag));
    }

    #[test]
    fn tool_changes_strips_its_blocks_and_keeps_the_turn() {
        // Arrange
        let parts: Vec<routectl_core::ContentPart> = serde_json::from_value(json!([
            {"type": "tool_addition", "tools": [{"name": "lookup"}]},
            {"type": "text", "text": "lookup is available"},
            {"type": "tool_removal", "tools": [{"name": "old"}]},
        ]))
        .expect("client blocks decode");
        let mut req = ChatRequest {
            model: "m".into(),
            messages: vec![
                Message {
                    refusal: None,
                    role: Role::User,
                    content: MessageContent::Text("hi".into()),
                    reasoning: None,
                    reasoning_details: vec![],
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                    extras: serde_json::Map::new(),
                },
                Message {
                    refusal: None,
                    role: Role::System,
                    content: MessageContent::Parts(parts),
                    reasoning: None,
                    reasoning_details: vec![],
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                    extras: serde_json::Map::new(),
                },
            ]
            .into(),
            ..Default::default()
        };

        // Act
        let action = action_for(TOOL_CHANGES);
        let outcome = StripInterceptor.apply(&mut req, &ctx(&[TOOL_CHANGES]));
        let again = StripInterceptor.apply(&mut req, &ctx(&[TOOL_CHANGES]));

        // Assert
        assert_eq!(action, CapabilityAction::Strip(StripKind::HistoryBlocks));
        assert!(matches!(outcome, Outcome::Stripped), "{outcome:?}");
        assert!(matches!(again, Outcome::Unchanged), "{again:?}");
        assert_eq!(req.messages.len(), 2);
        assert_eq!(
            serde_json::to_value(&req.messages[1].content).expect("serializes"),
            json!([{"type": "text", "text": "lookup is available"}])
        );
    }

    #[test]
    fn unknown_key_routes_away_fail_closed() {
        // An unmapped key is treated as essential and never stripped.
        for key in ["prefill", "some_future_tool", ""] {
            assert_eq!(action_for(key), CapabilityAction::RouteAway, "key {key}");
        }
    }

    #[test]
    fn forced_tool_choice_routes_away_and_is_not_strippable() {
        assert_eq!(
            action_for("forced_tool_choice"),
            CapabilityAction::RouteAway
        );
        assert!(!is_strippable("forced_tool_choice"));
    }

    #[test]
    fn interceptor_never_modifies_a_forced_tool_choice() {
        // Arrange: a forced request whose only strip key is the forced
        // tool_choice itself.
        for tc in [
            json!({"type": "any"}),
            json!({"type": "tool", "name": "lookup"}),
            json!("required"),
        ] {
            let mut req = ChatRequest {
                model: "m".into(),
                messages: vec![].into(),
                tools: Some(vec![other_tool(
                    json!({"type": "custom", "name": "lookup"}),
                )]),
                tool_choice: Some(tc.clone()),
                ..Default::default()
            };
            let before = serde_json::to_value(&req).expect("request serializes");

            // Act
            let outcome = StripInterceptor.apply(&mut req, &ctx(&["forced_tool_choice"]));

            // Assert
            assert!(matches!(outcome, Outcome::Unchanged), "tool_choice {tc}");
            assert_eq!(
                serde_json::to_value(&req).expect("request serializes"),
                before,
                "tool_choice {tc}"
            );
        }
    }

    #[test]
    fn every_strip_action_key_has_a_transform() {
        // action_for and strip_plan must stay in lockstep: a Strip action
        // with no transform would degrade silently to Unchanged. The
        // lane-parameterized reasoning surface is exempt -- it is applied
        // by strip_replay_artifacts, not by the interceptor.
        for key in [ADVISOR, CONTEXT_MANAGEMENT, TOOL_CHANGES] {
            assert!(
                matches!(action_for(key), CapabilityAction::Strip(_)),
                "key {key}"
            );
            assert!(strip_plan(key).is_some(), "key {key}");
        }
        assert_eq!(
            action_for(REASONING_REPLAY),
            CapabilityAction::Strip(StripKind::AssistantReasoning)
        );
        assert!(strip_plan(REASONING_REPLAY).is_none());

        // `strippable_keys` and the Strip set are the same table by
        // construction, so the risk this guards is the table growing a row
        // whose key is not really strippable, or a key becoming strippable
        // outside the table. Sweep a candidate set wider than the table --
        // every well-known capability key, the table's own keys, and
        // plausible future keys -- and assert set-equality between the keys
        // action_for maps to Strip and the enumeration.
        let candidates: Vec<&str> = WELL_KNOWN_CAPABILITY_KEYS
            .iter()
            .copied()
            .chain(strippable_keys())
            .chain([
                "advisor",
                "context_management",
                "prefill",
                "prefill_probe",
                "citations",
                "tool_choice",
                "some_future_tool",
                "",
            ])
            .collect();
        let stripping: std::collections::BTreeSet<&str> = candidates
            .iter()
            .copied()
            .filter(|key| matches!(action_for(key), CapabilityAction::Strip(_)))
            .collect();
        let enumerated: std::collections::BTreeSet<&str> = strippable_keys().collect();
        assert_eq!(
            stripping, enumerated,
            "the keys action_for strips must be exactly what strippable_keys enumerates -- \
             a droppable reachable outside STRIP_ACTIONS would shrink the operator-facing \
             accept set below the real namespace"
        );
    }

    // --- effective_action_for: the operator essential list ---

    #[test]
    fn essential_list_turns_a_baked_strip_into_route_away() {
        // Arrange
        let essential = vec![ADVISOR.to_string()];

        // Act / Assert -- the listed key tightens to route-away while its
        // droppable sibling keeps the baked verdict.
        assert_eq!(
            effective_action_for(ADVISOR, &essential),
            CapabilityAction::RouteAway
        );
        assert_eq!(
            effective_action_for(CONTEXT_MANAGEMENT, &essential),
            CapabilityAction::Strip(StripKind::BetaFlag)
        );
    }

    #[test]
    fn an_empty_essential_list_reproduces_the_baked_table() {
        for key in [
            ADVISOR,
            CONTEXT_MANAGEMENT,
            REASONING_REPLAY,
            WEB_SEARCH,
            COMPUTER_USE,
            STRUCTURED_OUTPUT,
            "prefill",
            "",
        ] {
            assert_eq!(
                effective_action_for(key, &[]),
                action_for(key),
                "key {key} must be unchanged by an empty essential list"
            );
        }
    }

    #[test]
    fn listing_an_already_route_away_key_is_idempotent() {
        // Tightening a key that already routes away is a no-op, not an
        // error -- the accept set admits such declarations.
        let essential = vec![WEB_SEARCH.to_string()];
        assert_eq!(
            effective_action_for(WEB_SEARCH, &essential),
            CapabilityAction::RouteAway
        );
    }

    #[test]
    fn interceptor_ignores_the_lane_parameterized_reasoning_key() {
        // The key-only interceptor has no transform for it by design: it
        // must report Unchanged, not debug-assert on a missing plan.
        let mut req = ChatRequest {
            messages: Arc::from(vec![Message {
                role: Role::Assistant,
                content: MessageContent::Text("answer".to_string()),
                reasoning: None,
                reasoning_details: vec![ReasoningDetail {
                    kind: ReasoningDetailKind::Encrypted,
                    id: Some("rs_foreign".to_string()),
                    format: Some(BEDROCK_MANTLE.to_string()),
                    index: None,
                    payload: json!({"encrypted_content": "rsn_opaque"}),
                }],
                refusal: None,
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: serde_json::Map::new(),
            }]),
            ..Default::default()
        };
        let before = serde_json::to_value(&req).unwrap();

        // Act
        let outcome = StripInterceptor.apply(&mut req, &ctx(&[REASONING_REPLAY]));

        // Assert
        assert!(matches!(outcome, Outcome::Unchanged));
        assert_eq!(serde_json::to_value(&req).unwrap(), before);
    }

    #[test]
    fn strip_beta_tokens_names_the_beta_surface_only() {
        // context_management rides a beta token -> the guard sees it.
        assert_eq!(
            strip_beta_tokens(CONTEXT_MANAGEMENT),
            &[CONTEXT_MANAGEMENT_BETA]
        );
        // advisor strips a tool shape, not a beta token -> empty.
        assert!(strip_beta_tokens(ADVISOR).is_empty());
        // route-away and unknown keys carry no strip transform -> empty.
        for key in [WEB_SEARCH, "prefill", ""] {
            assert!(strip_beta_tokens(key).is_empty(), "key {key}");
        }
    }

    // --- apply: per-surface removal ---

    #[test]
    fn tool_param_removes_matching_tool() {
        // Arrange -- an advisor builtin (date-suffixed) plus a keeper.
        let mut req = ChatRequest {
            tools: Some(vec![
                other_tool(json!({"type": "advisor_20250101", "name": "advisor"})),
                other_tool(json!({"type": "web_search_20250305", "name": "search"})),
            ]),
            ..Default::default()
        };

        // Act
        let outcome = StripInterceptor.apply(&mut req, &ctx(&["advisor"]));

        // Assert
        assert!(matches!(outcome, Outcome::Stripped));
        let remaining: Vec<&str> = req
            .tools
            .as_ref()
            .unwrap()
            .iter()
            .filter_map(tool_name)
            .collect();
        assert_eq!(remaining, vec!["search"]);
    }

    #[test]
    fn beta_flag_removes_matching_token() {
        // Arrange
        let mut req = ChatRequest {
            anthropic_beta: vec![
                "context-management-2025-06-27".to_string(),
                "prompt-caching-2024-07-31".to_string(),
            ],
            ..Default::default()
        };

        // Act
        let outcome = StripInterceptor.apply(&mut req, &ctx(&["context_management"]));

        // Assert
        assert!(matches!(outcome, Outcome::Stripped));
        assert_eq!(req.anthropic_beta, vec!["prompt-caching-2024-07-31"]);
    }

    #[test]
    fn body_key_removes_matching_provider_extra() {
        // Arrange
        let mut req = ChatRequest {
            provider_extras: Some(json!({
                "context_management": {"applied_edits": []},
                "service_tier": "auto"
            })),
            ..Default::default()
        };

        // Act
        let outcome = StripInterceptor.apply(&mut req, &ctx(&["context_management"]));

        // Assert
        assert!(matches!(outcome, Outcome::Stripped));
        let extras = req.provider_extras.as_ref().unwrap().as_object().unwrap();
        assert!(!extras.contains_key("context_management"));
        assert_eq!(extras.get("service_tier").unwrap(), "auto");
    }

    #[test]
    fn multi_field_key_removes_across_both_surfaces() {
        // Arrange -- context_management rides BOTH a beta token and a
        // provider_extras body key; one strip removes both.
        let mut req = ChatRequest {
            anthropic_beta: vec!["context-management-2025-06-27".to_string()],
            provider_extras: Some(json!({"context_management": {"applied_edits": []}})),
            ..Default::default()
        };

        // Act
        let outcome = StripInterceptor.apply(&mut req, &ctx(&["context_management"]));

        // Assert
        assert!(matches!(outcome, Outcome::Stripped));
        assert!(req.anthropic_beta.is_empty());
        let extras = req.provider_extras.as_ref().unwrap().as_object().unwrap();
        assert!(!extras.contains_key("context_management"));
    }

    // --- apply: rollback, determinism, no-op ---

    #[test]
    fn dangling_forced_tool_choice_rolls_back() {
        // Arrange -- tool_choice forces the advisor tool that the strip
        // removes, a strip-created hazard.
        let mut req = ChatRequest {
            tools: Some(vec![other_tool(
                json!({"type": "advisor", "name": "advisor"}),
            )]),
            tool_choice: Some(json!({"type": "tool", "name": "advisor"})),
            ..Default::default()
        };

        // Act
        let outcome = StripInterceptor.apply(&mut req, &ctx(&["advisor"]));

        // Assert -- rejected AND the snapshot restored (tool + choice back).
        assert!(matches!(outcome, Outcome::Reject(Error::Validation(..))));
        assert_eq!(req.tools.as_ref().unwrap().len(), 1);
        assert_eq!(
            req.tool_choice.as_ref().unwrap(),
            &json!({"type": "tool", "name": "advisor"})
        );
    }

    #[test]
    fn forced_tool_choice_survives_when_forced_tool_kept() {
        for (kept, choice) in [
            (
                json!({"type": "web_search_20250305", "name": "search"}),
                json!({"type": "tool", "name": "search"}),
            ),
            (
                json!({"type": "custom", "custom": {"name": "free"}}),
                json!({"type": "function", "function": {"name": "free"}}),
            ),
        ] {
            // Arrange -- strip advisor while tool_choice forces a DIFFERENT,
            // surviving tool; no hazard.
            let mut req = ChatRequest {
                tools: Some(vec![
                    other_tool(json!({"type": "advisor", "name": "advisor"})),
                    other_tool(kept.clone()),
                ]),
                tool_choice: Some(choice),
                ..Default::default()
            };

            // Act
            let outcome = StripInterceptor.apply(&mut req, &ctx(&["advisor"]));

            // Assert
            assert!(matches!(outcome, Outcome::Stripped), "{kept}");
            assert_eq!(req.tools.as_ref().unwrap().len(), 1, "{kept}");
        }
    }

    #[test]
    fn beta_only_strip_leaves_tools_untouched() {
        // A BetaFlag-only strip must not snapshot or disturb req.tools:
        // the tools list is byte-identical before and after.
        let tools = vec![
            other_tool(json!({"type": "web_search_20250305", "name": "search"})),
            other_tool(json!({"type": "bash_20250124", "name": "bash"})),
        ];
        let mut req = ChatRequest {
            tools: Some(tools.clone()),
            anthropic_beta: vec!["context-management-2025-06-27".to_string()],
            ..Default::default()
        };
        let tools_before = serde_json::to_value(&tools).unwrap();

        // Act
        let outcome = StripInterceptor.apply(&mut req, &ctx(&["context_management"]));

        // Assert -- beta gone, tools identical.
        assert!(matches!(outcome, Outcome::Stripped));
        assert!(req.anthropic_beta.is_empty());
        assert_eq!(
            serde_json::to_value(req.tools.unwrap()).unwrap(),
            tools_before
        );
    }

    #[test]
    fn rollback_restores_every_touched_surface() {
        // Arrange -- a mixed strip: advisor (tool) removal dangles the
        // forced tool_choice AND context_management (beta) is stripped in
        // the same pass. The rollback must restore BOTH touched surfaces.
        let mut req = ChatRequest {
            tools: Some(vec![other_tool(
                json!({"type": "advisor", "name": "advisor"}),
            )]),
            anthropic_beta: vec!["context-management-2025-06-27".to_string()],
            tool_choice: Some(json!({"type": "tool", "name": "advisor"})),
            ..Default::default()
        };

        // Act
        let outcome = StripInterceptor.apply(&mut req, &ctx(&["advisor", "context_management"]));

        // Assert -- rejected; tool AND beta token both restored.
        assert!(matches!(outcome, Outcome::Reject(Error::Validation(..))));
        assert_eq!(req.tools.as_ref().unwrap().len(), 1);
        assert_eq!(req.anthropic_beta, vec!["context-management-2025-06-27"]);
    }

    #[test]
    fn two_applies_over_identical_input_are_byte_identical() {
        // Arrange -- keys supplied in unsorted, duplicated order to prove
        // the sort/dedup makes output order-independent.
        let base = ChatRequest {
            tools: Some(vec![
                other_tool(json!({"type": "advisor_20250101", "name": "advisor"})),
                other_tool(json!({"type": "bash_20250124", "name": "bash"})),
            ]),
            anthropic_beta: vec![
                "context-management-2025-06-27".to_string(),
                "prompt-caching-2024-07-31".to_string(),
            ],
            provider_extras: Some(json!({"context_management": {}, "service_tier": "auto"})),
            ..Default::default()
        };
        let keys = ctx(&["context_management", "advisor", "advisor"]);

        // Act
        let mut a = base.clone();
        let mut b = base.clone();
        let out_a = StripInterceptor.apply(&mut a, &keys);
        let out_b = StripInterceptor.apply(&mut b, &keys);

        // Assert
        assert!(matches!(out_a, Outcome::Stripped));
        assert!(matches!(out_b, Outcome::Stripped));
        assert_eq!(
            serde_json::to_value(&a).unwrap(),
            serde_json::to_value(&b).unwrap()
        );
    }

    #[test]
    fn nothing_matching_yields_unchanged() {
        // Arrange -- a strip key that matches no surface in the request.
        let mut req = ChatRequest {
            tools: Some(vec![other_tool(
                json!({"type": "web_search_20250305", "name": "search"}),
            )]),
            ..Default::default()
        };
        let before = serde_json::to_value(&req).unwrap();

        // Act
        let outcome = StripInterceptor.apply(&mut req, &ctx(&["advisor"]));

        // Assert
        assert!(matches!(outcome, Outcome::Unchanged));
        assert_eq!(serde_json::to_value(&req).unwrap(), before);
    }

    #[test]
    fn route_away_key_is_never_stripped_even_if_listed() {
        // Defensive: an essential key handed in the strip list is ignored
        // (action_for gates strip on Strip(_) only).
        let mut req = ChatRequest {
            tools: Some(vec![other_tool(
                json!({"type": "web_search_20250305", "name": "search"}),
            )]),
            ..Default::default()
        };

        // Act
        let outcome = StripInterceptor.apply(&mut req, &ctx(&["web_search"]));

        // Assert
        assert!(matches!(outcome, Outcome::Unchanged));
        assert_eq!(req.tools.as_ref().unwrap().len(), 1);
    }

    // --- emptied-tools normalization + mandatory tool_choice ---

    #[test]
    fn sole_stripped_tool_normalizes_tools_to_none() {
        // The advisor is the only tool: after the retain the list is empty
        // and must normalize to None, not serialize as `[]`.
        let mut req = ChatRequest {
            tools: Some(vec![other_tool(
                json!({"type": "advisor", "name": "advisor"}),
            )]),
            ..Default::default()
        };

        // Act
        let outcome = StripInterceptor.apply(&mut req, &ctx(&["advisor"]));

        // Assert
        assert!(matches!(outcome, Outcome::Stripped));
        assert!(
            req.tools.is_none(),
            "an emptied tools list normalizes to None, not Some([])",
        );
    }

    #[test]
    fn tool_choice_is_mandatory_recognizes_every_demanding_shape() {
        for choice in [
            json!({"type": "any"}),
            json!({"type": "tool"}),
            json!("required"),
            json!({"type": "function"}),
            json!({"type": "allowed_tools", "mode": "required", "tools": ["advisor"]}),
        ] {
            assert!(
                tool_choice_is_mandatory(Some(&choice)),
                "mandatory shape {choice}",
            );
        }
        for choice in [
            json!({"type": "auto"}),
            json!({"type": "none"}),
            json!("auto"),
            json!("none"),
            json!({"type": "allowed_tools", "mode": "auto", "tools": ["advisor"]}),
        ] {
            assert!(
                !tool_choice_is_mandatory(Some(&choice)),
                "non-mandatory shape {choice}",
            );
        }
        assert!(!tool_choice_is_mandatory(None));
    }

    #[test]
    fn mandatory_choice_emptying_tools_rolls_back_for_every_shape() {
        // For each mandatory shape, stripping the sole tool empties the
        // list; the post-strip check rejects and rollback restores the
        // original Some([...]) and the original tool_choice.
        for choice in [
            json!({"type": "any"}),
            json!({"type": "tool"}),
            json!("required"),
            json!({"type": "function"}),
            json!({"type": "allowed_tools", "mode": "required", "tools": ["advisor"]}),
        ] {
            let mut req = ChatRequest {
                tools: Some(vec![other_tool(
                    json!({"type": "advisor", "name": "advisor"}),
                )]),
                tool_choice: Some(choice.clone()),
                ..Default::default()
            };

            // Act
            let outcome = StripInterceptor.apply(&mut req, &ctx(&["advisor"]));

            // Assert -- rejected, and the original Some([...]) restored.
            assert!(
                matches!(outcome, Outcome::Reject(Error::Validation(..))),
                "shape {choice} must reject",
            );
            assert_eq!(
                req.tools.as_ref().map(Vec::len),
                Some(1),
                "rollback restores the original Some([...]) for shape {choice}",
            );
            assert_eq!(
                req.tool_choice.as_ref(),
                Some(&choice),
                "rollback leaves tool_choice untouched for shape {choice}",
            );
        }
    }

    #[test]
    fn a_forced_chat_tool_survives_a_builtin_strip() {
        // Arrange -- a Chat client's function tool, parsed as the Chat
        // ingress parses it, forced by name beside a strippable builtin.
        let chat_tool: ToolDef = serde_json::from_value(json!({
            "type": "function",
            "function": {"name": "lookup", "parameters": {"type": "object"}}
        }))
        .expect("a Chat function tool");
        let mut req = ChatRequest {
            tools: Some(vec![
                other_tool(json!({"type": "advisor", "name": "advisor"})),
                chat_tool,
            ]),
            tool_choice: Some(json!({"type": "function", "function": {"name": "lookup"}})),
            ..Default::default()
        };

        // Act
        let outcome = StripInterceptor.apply(&mut req, &ctx(&["advisor"]));

        // Assert
        assert!(matches!(outcome, Outcome::Stripped), "{outcome:?}");
        let names: Vec<Option<&str>> = req
            .tools
            .as_ref()
            .expect("the forced tool remains")
            .iter()
            .map(tool_name)
            .collect();
        assert_eq!(names, [Some("lookup")]);
    }

    #[test]
    fn mandatory_choice_with_surviving_tool_is_not_rejected() {
        // Stripping advisor leaves a surviving tool, so a mandatory choice
        // is still satisfiable -- no hazard, no rollback.
        let mut req = ChatRequest {
            tools: Some(vec![
                other_tool(json!({"type": "advisor", "name": "advisor"})),
                other_tool(json!({"type": "web_search_20250305", "name": "search"})),
            ]),
            tool_choice: Some(json!({"type": "any"})),
            ..Default::default()
        };

        // Act
        let outcome = StripInterceptor.apply(&mut req, &ctx(&["advisor"]));

        // Assert
        assert!(matches!(outcome, Outcome::Stripped));
        assert_eq!(req.tools.as_ref().unwrap().len(), 1);
    }

    #[test]
    fn preexisting_mandatory_no_tools_is_not_misclassified_as_rollback() {
        // The request is ALREADY invalid (mandatory choice, no tools)
        // before this run; a beta-only strip does not touch the tools
        // surface, so the pre-existing invalidity must not be read as a
        // strip-created hazard and rolled back.
        let mut req = ChatRequest {
            tools: None,
            tool_choice: Some(json!({"type": "any"})),
            anthropic_beta: vec!["context-management-2025-06-27".to_string()],
            ..Default::default()
        };

        // Act
        let outcome = StripInterceptor.apply(&mut req, &ctx(&["context_management"]));

        // Assert -- the beta strip proceeds; pre-existing invalidity is not
        // the strip's hazard.
        assert!(matches!(outcome, Outcome::Stripped));
        assert!(req.anthropic_beta.is_empty());
    }

    #[test]
    fn rejection_message_distinguishes_named_from_mandatory() {
        // named-tool-removed: tool_choice forces the removed tool by name.
        let mut named = ChatRequest {
            tools: Some(vec![other_tool(
                json!({"type": "advisor", "name": "advisor"}),
            )]),
            tool_choice: Some(json!({"type": "tool", "name": "advisor"})),
            ..Default::default()
        };
        match StripInterceptor.apply(&mut named, &ctx(&["advisor"])) {
            Outcome::Reject(Error::Validation(msg, reason)) => {
                assert_eq!(reason, RefusalReason::Unrepresentable);
                assert!(msg.contains("removed tool `advisor`"), "{msg}");
            }
            other => panic!("expected named-tool rejection, got {other:?}"),
        }

        // mandatory-choice-no-tools: tool_choice mandates a tool but names
        // none, and the strip emptied the list.
        let mut mandatory = ChatRequest {
            tools: Some(vec![other_tool(
                json!({"type": "advisor", "name": "advisor"}),
            )]),
            tool_choice: Some(json!({"type": "any"})),
            ..Default::default()
        };
        match StripInterceptor.apply(&mut mandatory, &ctx(&["advisor"])) {
            Outcome::Reject(Error::Validation(msg, reason)) => {
                assert_eq!(reason, RefusalReason::Unrepresentable);
                assert!(msg.contains("emptied tools"), "{msg}");
                assert!(!msg.contains("removed tool"), "{msg}");
            }
            other => panic!("expected mandatory-choice rejection, got {other:?}"),
        }
    }
}
