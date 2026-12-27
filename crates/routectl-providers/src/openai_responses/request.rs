//! Canonical -> OpenAI Responses API request body translation.
//!
//! Orchestrator pattern (mirrors `bedrock::converse::request::translate`):
//! call into the per-concern sub-modules in a deterministic order and
//! assemble the final `ResponsesRequest`. Each sub-module owns one
//! field family: `system.rs` -> `instructions`, `messages.rs` ->
//! `input`, `tools.rs` -> `tools`/`tool_choice`, `extras.rs` ->
//! `reasoning` + the 8-key provider_extras allowlist.
//!
//! `store` is `false` on every request; no `provider_extras["store"]` value
//! changes it. `parallel_tool_calls` carries the client's own choice, from
//! whichever format it came in, and otherwise defaults to `true`, matching
//! codex's `ResponsesApiRequest` default.

use routectl_core::cache_control::{BreakpointPosition, CacheBreakpointSource};
use routectl_core::tool_def::AllowedTools;
use routectl_core::wire_check::{EditKind, EditSite, WireTap};
use routectl_core::{
    ChatRequest, ContentPart, KnownContentPart, Message, MessageContent, RequestProvenance,
    ResponsesCacheBreakpoint, Result, Role,
};
use serde_json::Value;

use super::item_members;
use super::item_order::Placement;
use super::mantle_guard::{self, ForwardedItem};
use super::messages::{
    UnknownParts, build_request_input, restamp_namespaces, withholds_forwarded_file_url,
    withholds_user_file_url,
};
use super::system::{flush_fingerprint_tally, record_in_place_turn_withhold, translate_system};
use super::tools::{body_tool_choice, translate_tools};
use super::types::{ResponseInput, ResponseInputItem, ResponsesContentItem, ResponsesRequest};
use super::{AuthKind, OpenAiResponsesConfig, extras};
use crate::allowed_tools::{ListConversion, convert_list};
use crate::conversation_identity::Row;
use crate::hosted_search::{ConvertedSearch, convert_chat_option, convert_request};
use crate::managed_keys::{
    ForeignDialectExtraTally, claim_search_option, declare_foreign_keys, withhold_carried_members,
};
use crate::parallel_tools;
use crate::translation_drop_metrics::{
    ClientFingerprintStripTally, record_translation_drop, record_translation_lane_seen,
};

/// [`translate_with_row`] with the conversation-identity row derived from
/// `cfg`, as the provider derives it once at construction.
#[cfg(test)]
pub fn translate(cfg: &OpenAiResponsesConfig, req: &ChatRequest) -> Result<ResponsesRequest> {
    let row = crate::conversation_identity::row_for(&cfg.base_url, cfg.auth_kind.egress_kind());
    translate_with_row(cfg, row, req)
}

/// Build a fully-populated `ResponsesRequest` from a routectl
/// `ChatRequest`. The Provider's `complete()` toggles `stream` to
/// false / `stream()` toggles it true; this orchestrator builds with
/// `stream = false` and the caller flips as needed.
///
/// `row` is the provider's conversation-identity row: `None` when its host
/// and egress kind have none, and then no conversation id is added.
pub fn translate_with_row(
    cfg: &OpenAiResponsesConfig,
    row: Option<&Row>,
    req: &ChatRequest,
) -> Result<ResponsesRequest> {
    let req = &*crate::history_refusal::refusals_as_text_for_responses(req, cfg.auth_kind);
    let _observation = crate::translation_drop_metrics::ObservationScope::enter(req);
    // The ONE per-lane denominator site for `openai-responses`. Placed at the
    // top of the orchestrator rather than inside a sub-module: this is the
    // only function every request on this lane passes through exactly once,
    // and it runs before the first `?` so a request that FAILS translation
    // still counts toward the lane's volume -- a drop rate whose denominator
    // omitted the failures would read low for exactly the requests that went
    // worst.
    record_translation_lane_seen(super::LANE);
    crate::tool_calls::refuse_past_freeform_calls(&cfg.id, &req.messages)?;
    count_unmodeled_thinking_type(req);
    count_plaintext_reasoning(&cfg.id, cfg.auth_kind, req);
    let listed = convert_list(cfg.auth_kind.egress_kind(), &req.model, req);
    if let Some(listed) = &listed {
        count_allowed_list(&cfg.id, cfg.auth_kind, listed);
    }
    let req = listed.as_ref().map_or(req, |listed| &listed.request);
    withhold_foreign_extras(&cfg.id, cfg.auth_kind, req);
    log_dropped_cache_control(req);
    count_withheld_sampling_params(req);
    // The canonical sampling knobs have no Responses-API home and are gated
    // out of the provider_extras merge as canonical keys; log once at DEBUG
    // (an expected transform).
    crate::sampling_drop_guard::log_dropped_sampling_fields(&cfg.id, req, &[]);

    let tap = crate::wire_declare::tap(req);
    let mut fingerprint = ClientFingerprintStripTally::default();
    let mut cache_withheld = extras::PromptCacheWithheldTally::default();
    let mut member_withheld = extras::UnknownMemberWithheldTally::default();
    let instructions = translate_system(req, &mut fingerprint);
    declare_instructions(tap, instructions.is_some(), &fingerprint);
    record_in_place_turn_withhold(&req.messages, &mut fingerprint);
    let instructions = instructions.unwrap_or_default();
    let mut tallies = InputTallies {
        cache: &mut cache_withheld,
        member: &mut member_withheld,
    };
    let input = build_input_with_passthrough(&cfg.id, cfg.auth_kind, req, tap, &mut tallies);
    // The fingerprint, prompt-cache and withheld-member tallies are shared
    // with the fields built below, so each flushes once: here only when the
    // input build failed, so a request that withheld and then failed
    // translation still counts.
    let input = match input {
        Ok(input) => input,
        Err(e) => {
            flush_fingerprint_tally(&fingerprint);
            cache_withheld.flush();
            member_withheld.flush(req);
            return Err(e);
        }
    };
    let shows_searches = super::converts_search(req.routectl_internal.provenance, cfg.auth_kind);
    let search = if shows_searches {
        convert_request(req)
    } else if cfg.auth_kind == AuthKind::BedrockMantle {
        None
    } else {
        convert_chat_option(req)
    };
    let tooled = search.as_ref().map_or(req, |search| &search.request);
    let tools = translate_tools(tooled, cfg.auth_kind, tap, &mut member_withheld);
    let tool_choice = search
        .as_ref()
        .and_then(|search| search.choice.clone())
        .or_else(|| {
            let choice = listed.as_ref()?.request.tool_choice.as_ref()?;
            AllowedTools::of(choice).map(|_| choice.clone())
        })
        .or_else(|| body_tool_choice(tooled, cfg.auth_kind, tap, &mut member_withheld));

    let mut request = ResponsesRequest {
        model: req.model.clone(),
        instructions,
        input,
        tools,
        tool_choice,
        parallel_tool_calls: resolve_parallel_tool_calls(req).value,
        reasoning: None,
        store: false,
        stream: false,
        include: Vec::new(),
        service_tier: None,
        prompt_cache_key: None,
        prompt_cache_options: None,
        prompt_cache_retention: None,
        text: None,
        client_metadata: None,
        // Codex's `ResponsesApiRequest` has no `max_output_tokens` member,
        // and chatgpt.com's codex backend rejects fields the client never
        // sends. Other auth_kinds (ApiKey, BedrockMantle) accept it as a
        // documented top-level field, so forward the caller's ceiling there.
        // Baked seed verdict: this provider kind sits outside field repair,
        // and its refusal can arrive as a status-0 `response.failed` after
        // the stream has started, too late to retry invisibly.
        // SEED-VERDICT: acceptance-seed -- the refusal can arrive mid-stream
        // outside field repair, so the ceiling is withheld before send.
        max_output_tokens: if cfg.auth_kind.is_codex_lane() {
            None
        } else {
            req.max_tokens
        },
        carried: serde_json::Map::new(),
    };

    if let Some(tap) = tap {
        declare_lane_gates(tap, cfg.auth_kind, req);
    }
    extras::apply_reasoning(&mut request, req, tap);
    extras::merge_provider_extras(
        &mut request,
        req,
        cfg.auth_kind,
        tap,
        extras::ExtrasTallies {
            cache: &mut cache_withheld,
            member: &mut member_withheld,
            fingerprint: &mut fingerprint,
        },
    );
    flush_fingerprint_tally(&fingerprint);
    cache_withheld.flush();
    member_withheld.flush(req);
    // Runs after merge_provider_extras so a client or operator key wins.
    extras::apply_session_cache_key(&mut request, req, cfg.auth_kind, row, tap);
    // Runs after merge_provider_extras so the stamp lands on the merged
    // object; the resolved id wins over any request-carried value.
    extras::apply_installation_id(
        &mut request,
        cfg.client_identity,
        cfg.installation_id.as_deref(),
        tap,
    );
    // Honor the canonical structured-output directive onto `text.format`.
    // Runs after merge_provider_extras so a `verbosity` sibling lifted into
    // provider_extras["text"] survives and the format merges alongside it.
    extras::apply_response_format(&mut request, req, tap);
    // Runs after merge_provider_extras so an explicit `include` wins over
    // the encrypted-reasoning default.
    extras::finalize_reasoning_include(&mut request, req, tap);
    if let Some(search) = &search {
        if shows_searches {
            extras::include_search_sources(&mut request, req, tap);
        }
        apply_search_limit(&mut request, search, cfg.auth_kind, tap);
    }

    Ok(request)
}

/// Declare the client's list of allowed tools rewritten or removed, and count
/// it once when the choice sent in its place says less.
/// TRANSLATION-DROP: lane=openai-responses class=tool_choice_shape_unrepresentable test=a_list_that_demands_nothing_or_allows_nothing_that_is_sent_is_counted_once
fn count_allowed_list(provider_id: &str, auth_kind: AuthKind, listed: &ListConversion) {
    let site = if auth_kind == AuthKind::BedrockMantle {
        EditSite::AuthSurfaceGate
    } else {
        EditSite::DialectFieldStrip
    };
    let is_lossy = listed.account(site);
    if is_lossy {
        crate::translation_drop_metrics::record_translation_drop(
            super::LANE,
            "tool_choice_shape_unrepresentable",
        );
        tracing::debug!(
            provider = %provider_id,
            "openai-responses egress: dropping a list of allowed tools; this lane cannot be sent it",
        );
    }
}

/// Send the client's limit on searches as `max_tool_calls`, and count once a
/// search setting that is left out. That field limits every built-in tool
/// together, so it stands for the client's only when search is the one there
/// is.
///
/// Baked seed verdict: whether the ChatGPT login takes the field is not known,
/// this provider kind sits outside field repair, and a refusal would fail
/// every search.
/// SEED-VERDICT: acceptance-seed -- the refusal can arrive mid-stream outside
/// field repair, so the limit is withheld before send.
/// TRANSLATION-DROP: lane=openai-responses class=search_setting_unsupported test=a_search_limit_is_sent_only_where_it_means_the_same_and_counts_where_it_is_not
fn apply_search_limit(
    request: &mut ResponsesRequest,
    search: &ConvertedSearch,
    auth_kind: AuthKind,
    tap: Option<&WireTap>,
) {
    let is_sent = search.is_only_builtin && !auth_kind.is_codex_lane();
    match &search.max_uses {
        Some(limit) if is_sent => {
            request
                .carried
                .insert("max_tool_calls".into(), limit.clone());
        }
        Some(_) => {
            if let Some(tap) = tap {
                let site = if search.is_only_builtin {
                    EditSite::AuthSurfaceGate
                } else {
                    EditSite::DialectFieldStrip
                };
                crate::wire_declare::declare(tap, site, "/tools/*/max_uses", EditKind::Remove);
            }
        }
        None => {}
    }
    if search.lost_member || (search.max_uses.is_some() && !is_sent) {
        record_translation_drop(super::LANE, "search_setting_unsupported");
        tracing::debug!(
            "openai-responses egress: dropping a web search setting this request cannot carry"
        );
    }
}

/// The per-request tallies the input build records withholds on.
struct InputTallies<'t> {
    cache: &'t mut extras::PromptCacheWithheldTally,
    member: &'t mut extras::UnknownMemberWithheldTally,
}

/// Build the `input[]` array: the modeled items translated from the
/// canonical `messages[]`, with any Responses item kinds this hub does
/// not model spliced back into their original inbound positions from
/// `req.routectl_internal.responses_input_passthrough`.
///
/// On Bedrock Mantle only the items [`mantle_guard`] reviewed are spliced,
/// and no `function_call` gets back a namespace (Mantle receives no
/// container); see that module.
///
/// The passthrough items are the Responses ingress's capture of
/// codex-only kinds (`local_shell_call`, `custom_tool_call(_output)`,
/// `tool_search_call`, `agent_message`, ...) that no canonical field
/// models; replaying them keeps a codex multi-turn conversation whole
/// instead of dropping them. [`merge_passthrough`] places each at its
/// original position. Preserve-and-passthrough only: the raw JSON is
/// forwarded unchanged, no cross-dialect translation. Empty for every
/// request that did not enter through the Responses ingress.
fn build_input_with_passthrough(
    id: &str,
    auth_kind: AuthKind,
    req: &ChatRequest,
    tap: Option<&WireTap>,
    tallies: &mut InputTallies<'_>,
) -> Result<Vec<ResponseInput>> {
    let provenance = req.routectl_internal.provenance;
    let mut placement = Placement::for_request(req);
    let mut items = build_request_input(
        id,
        auth_kind,
        req,
        tap,
        tallies.cache,
        tallies.member,
        &mut placement,
    );
    if provenance == RequestProvenance::ResponsesIngress {
        if let Ok(items) = items.as_mut() {
            let members = &req.routectl_internal.responses_namespaces.members;
            if mantle_guard::takes_namespace_stamps(
                id,
                auth_kind,
                items,
                members,
                tap,
                tallies.member,
            ) {
                restamp_namespaces(items, members);
            }
            place_item_members(id, auth_kind, items, req, &placement, tap, tallies.member);
        }
        place_cache_breakpoints(
            id,
            auth_kind,
            &req.routectl_internal.responses_cache_breakpoints,
            &req.messages,
            items.as_deref_mut().ok(),
            tap,
            tallies.cache,
        );
    }
    let passthrough = mantle_guard::forwarded_passthrough(
        id,
        auth_kind,
        &req.routectl_internal.responses_input_passthrough,
        tap,
        tallies.member,
    );
    let items = items?;
    let modeled: Vec<ResponseInput> = items.into_iter().map(ResponseInput::Item).collect();
    let merged = merge_passthrough(modeled, &passthrough, &placement);
    if let Some(tap) = tap
        && !placement.follows_client()
    {
        declare_passthrough_relocations(tap, &merged, &passthrough);
    }
    Ok(merged)
}

/// Put the recorded members of the client's `function_call` and
/// `reasoning` items back on the items emitted under the same identity. On
/// Bedrock Mantle none ships: each is declared removed and counted with the
/// lane's other withholds (see [`mantle_guard`]).
fn place_item_members(
    id: &str,
    auth_kind: AuthKind,
    items: &mut [ResponseInputItem],
    req: &ChatRequest,
    placement: &Placement<'_>,
    tap: Option<&WireTap>,
    withheld: &mut extras::UnknownMemberWithheldTally,
) {
    let record = &req.routectl_internal.responses_item_members;
    if auth_kind == AuthKind::BedrockMantle {
        let carriers = mantle_guard::WithheldCarriers::default();
        item_members::withhold_all(record, &carriers);
        carriers.flush(id, tap, withheld);
        return;
    }
    item_members::emit(id, items, record, placement, tap, withheld);
}

/// Put each client `prompt_cache_breakpoint` back on the `input_text` block
/// it came from. Only the api-key surface takes one; the ChatGPT-OAuth and
/// Mantle surfaces have no recorded acceptance of the field.
///
/// A block is identified by its ordinal in [`super::breakpoint_blocks`],
/// the one rule the ingress and this egress share, and by the digest of its
/// text: both must match, so a breakpoint never lands on a block whose text
/// changed between ingress and egress.
/// Every breakpoint left unplaced (refused by the surface, on a leading
/// system turn lifted into `instructions`, moved, rewritten, or `items` absent because the input
/// build failed) is recorded in `cache_withheld` and declared as a Remove
/// at the client's block: an auth-surface gate on a surface that takes
/// none, a dialect strip where the block it named is gone.
/// TRANSLATION-DROP: lane=openai-responses class=prompt_cache_field_withheld test=unplaced_breakpoints_count_once_and_declare
fn place_cache_breakpoints(
    id: &str,
    auth_kind: AuthKind,
    breakpoints: &[ResponsesCacheBreakpoint],
    messages: &[Message],
    items: Option<&mut [ResponseInputItem]>,
    tap: Option<&WireTap>,
    cache_withheld: &mut extras::PromptCacheWithheldTally,
) {
    if breakpoints.is_empty() {
        return;
    }
    let mut placed = vec![false; breakpoints.len()];
    let surface_accepts =
        extras::PromptCacheField::Breakpoint.admission(auth_kind) == extras::Admission::Verbatim;
    if let (true, Some(items)) = (surface_accepts, items) {
        attach_matching_breakpoints(breakpoints, messages, items, &mut placed);
    }
    let unplaced: Vec<&ResponsesCacheBreakpoint> = breakpoints
        .iter()
        .zip(&placed)
        .filter(|(_, placed)| !**placed)
        .map(|(breakpoint, _)| breakpoint)
        .collect();
    if unplaced.is_empty() {
        return;
    }
    cache_withheld.record();
    tracing::debug!(
        provider = id,
        unplaced = unplaced.len(),
        "dropping prompt_cache_breakpoint values the Responses egress could not place"
    );
    if let Some(tap) = tap {
        let site = if surface_accepts {
            EditSite::DialectFieldStrip
        } else {
            EditSite::AuthSurfaceGate
        };
        for breakpoint in unplaced {
            crate::wire_declare::declare(
                tap,
                site,
                format!(
                    "{}/{}",
                    breakpoint.client_pointer,
                    extras::PromptCacheField::Breakpoint.key()
                ),
                EditKind::Remove,
            );
        }
    }
}

/// Set each breakpoint on the emitted `input_text` block at its ordinal in
/// [`super::breakpoint_blocks`], the rule the ingress recorded it against,
/// when that block's text digest matches, marking it in `placed`. When the
/// emitted stream disagrees with the rule nothing is placed: a breakpoint
/// never lands on a block the ingress did not mean.
fn attach_matching_breakpoints(
    breakpoints: &[ResponsesCacheBreakpoint],
    messages: &[Message],
    items: &mut [ResponseInputItem],
    placed: &mut [bool],
) {
    let expected = super::breakpoint_blocks(messages);
    let mut emitted: Vec<(&String, &mut Option<Value>)> = items
        .iter_mut()
        .filter_map(|item| match item {
            ResponseInputItem::Message { content, .. } => Some(content),
            _ => None,
        })
        .flatten()
        .filter_map(|block| match block {
            ResponsesContentItem::InputText {
                text,
                prompt_cache_breakpoint,
                ..
            } => Some((&*text, prompt_cache_breakpoint)),
            _ => None,
        })
        .collect();
    let agrees = emitted.len() == expected.len()
        && emitted
            .iter()
            .zip(&expected)
            .all(|((text, _), block)| text.as_str() == block.text);
    if !agrees {
        return;
    }
    for (index, breakpoint) in breakpoints.iter().enumerate() {
        let Some(ordinal) = breakpoint.ordinal else {
            continue;
        };
        let Some((text, slot)) = emitted.get_mut(ordinal) else {
            continue;
        };
        if slot.is_none() && breakpoint.text_digest == extras::breakpoint_text_digest(text) {
            **slot = Some(breakpoint.value.clone());
            placed[index] = true;
        }
    }
}

/// Declare a Relocate for each spliced passthrough item that left at a
/// different `input[]` index than it arrived at, when the emitted items do
/// not follow the client's order. Its inbound index is its modeled prefix
/// plus the passthroughs before it, withheld ones included; a modeled item
/// that expands to a different egress-item count shifts it.
/// A shift by the withheld items before it alone is no move: each of those
/// is declared a Remove.
fn declare_passthrough_relocations(
    tap: &WireTap,
    merged: &[ResponseInput],
    passthrough: &[ForwardedItem<'_>],
) {
    let egress_positions = merged
        .iter()
        .enumerate()
        .filter(|(_, item)| matches!(item, ResponseInput::Passthrough(_)))
        .map(|(position, _)| position);
    for (rank, (forwarded, egress)) in passthrough.iter().zip(egress_positions).enumerate() {
        let inbound = forwarded.client_index();
        if forwarded.item.modeled_prefix.saturating_add(rank) == egress {
            continue;
        }
        for position in [inbound, egress] {
            crate::wire_declare::declare(
                tap,
                EditSite::ResponsesPassthroughSplice,
                format!("/input/{position}"),
                EditKind::Relocate,
            );
        }
    }
}

/// Declare the `instructions` edits: the field is always sent, so a
/// request without a system prompt gains an empty one, and a withheld
/// fingerprint block rewrites it (to the empty string when nothing else
/// was there).
fn declare_instructions(
    tap: Option<&WireTap>,
    has_system: bool,
    fingerprint: &ClientFingerprintStripTally,
) {
    let Some(tap) = tap else {
        return;
    };
    if !has_system {
        crate::wire_declare::declare(
            tap,
            EditSite::RequiredFieldDefault,
            "/instructions",
            EditKind::Add,
        );
    }
    if fingerprint.stripped() {
        crate::wire_declare::declare(
            tap,
            EditSite::ClientFingerprintStrip,
            "/instructions",
            EditKind::Rewrite,
        );
    }
}

/// The `parallel_tool_calls` value this egress sends, and the edit that
/// value makes to what the request carried (`None` when it sends the
/// request's own value).
struct ParallelToolCalls {
    value: Value,
    edit: Option<(EditSite, EditKind)>,
}

/// Resolve `parallel_tool_calls` for the body and its declaration alike: the
/// operator's value as written, which the router declares, else the client's
/// choice in whichever form it was written, else the `true` this
/// egress always sent. The field goes out with or without tools, as the
/// default does.
fn resolve_parallel_tool_calls(req: &ChatRequest) -> ParallelToolCalls {
    if let Some(operator) = parallel_tools::operator_value(req) {
        return ParallelToolCalls {
            value: operator.clone(),
            edit: None,
        };
    }
    let choice = parallel_tools::parallel_calls_allowed(req);
    let site = if choice.is_some() {
        EditSite::ParallelToolCallsProjection
    } else {
        EditSite::RequiredFieldDefault
    };
    let value = choice.unwrap_or(true);
    ParallelToolCalls {
        value: Value::Bool(value),
        edit: parallel_tools::written_edit(req, value).map(|kind| (site, kind)),
    }
}

/// Declare the fields this egress writes or withholds by lane, whatever the
/// request carried: `store` is always sent with routectl's value (the
/// ingress never forwards the client's), `parallel_tool_calls` differs from
/// the request wherever `resolve_parallel_tool_calls` says it does, the
/// ChatGPT-OAuth lane never sends `max_output_tokens`, and no lane sends the
/// client's `temperature` or `top_p`.
fn declare_lane_gates(tap: &WireTap, auth_kind: AuthKind, req: &ChatRequest) {
    let site = EditSite::RequiredFieldDefault;
    crate::wire_declare::declare(tap, site, "/store", EditKind::Add);
    crate::wire_declare::declare(tap, site, "/store", EditKind::Rewrite);
    if let Some((site, kind)) = resolve_parallel_tool_calls(req).edit {
        crate::wire_declare::declare(tap, site, "/parallel_tool_calls", kind);
    }
    for (path, carried) in sampling_params(req) {
        if carried {
            crate::wire_declare::declare(tap, EditSite::DialectFieldStrip, path, EditKind::Remove);
        }
    }
    if auth_kind.is_codex_lane() && req.max_tokens.is_some() {
        crate::wire_declare::declare(
            tap,
            EditSite::AuthSurfaceGate,
            "/max_output_tokens",
            EditKind::Remove,
        );
    }
    if auth_kind == AuthKind::BedrockMantle && carries_user_file_url(req) {
        crate::wire_declare::declare(
            tap,
            EditSite::AuthSurfaceGate,
            "/input/*/content/*/file_url",
            EditKind::Remove,
        );
    }
}

/// True when the Mantle lane leaves a client `file_url` off the wire: on a
/// user turn's modeled file part, or on any turn's unmodeled `input_file`
/// part rebuilt from the Responses dialect.
fn carries_user_file_url(req: &ChatRequest) -> bool {
    let rebuilds_unknown_files =
        UnknownParts::for_request(req.routectl_internal.provenance, AuthKind::BedrockMantle)
            == UnknownParts::RebuildFilesOnly;
    let withholds = |is_user: bool, part: &ContentPart| match part {
        ContentPart::Known(KnownContentPart::File { file, .. }) => {
            is_user && withholds_user_file_url(AuthKind::BedrockMantle, file)
        }
        ContentPart::Other {
            type_tag, extras, ..
        } => {
            rebuilds_unknown_files
                && withholds_forwarded_file_url(AuthKind::BedrockMantle, type_tag, extras)
        }
        ContentPart::Known(_) => false,
    };
    req.messages.iter().any(|m| {
        let is_user = matches!(m.role, Role::User);
        matches!(&m.content, MessageContent::Parts(parts) if parts.iter().any(|p| withholds(is_user, p)))
    })
}

/// Splice preserved passthrough items back into the modeled egress
/// `input[]` so each sits at its original inbound position instead of
/// being appended after every modeled item. Passthroughs keep their mutual
/// inbound order.
///
/// `placement` knows which client item each modeled item came from, so a
/// passthrough goes ahead of the first one from a later client item, also
/// when an item before it did not ship. Without it (the record of the
/// client's order no longer fits the messages) a passthrough is emitted
/// after as many modeled EGRESS items as modeled INPUT items preceded it
/// (`modeled_prefix`), clamped to the tail: where an item did not ship or
/// left in another place, that is near its original slot rather than at it.
fn merge_passthrough(
    modeled: Vec<ResponseInput>,
    passthrough: &[ForwardedItem<'_>],
    placement: &Placement<'_>,
) -> Vec<ResponseInput> {
    if passthrough.is_empty() {
        return modeled;
    }
    let mut out: Vec<ResponseInput> = Vec::with_capacity(modeled.len() + passthrough.len());
    let mut next = passthrough.iter().peekable();
    for (i, item) in modeled.into_iter().enumerate() {
        let precedes = |p: &ForwardedItem<'_>| {
            placement
                .client_index(i)
                .map_or(p.item.modeled_prefix <= i, |at| p.client_index() < at)
        };
        while let Some(p) = next.next_if(|p| precedes(p)) {
            out.push(ResponseInput::Passthrough(p.item.item.clone()));
        }
        out.push(item);
    }
    // Trailing passthroughs whose prefix exceeds the modeled egress count
    // (or that follow the last modeled item) land at the tail, in order.
    for p in next {
        out.push(ResponseInput::Passthrough(p.item.item.clone()));
    }
    out
}

/// Cache-prefix surfaces (other than `system`) that carry a caller
/// `cache_control` marker the Responses egress will drop. The Responses
/// API has no prompt-caching breakpoint surface, so dropping the markers
/// is correct -- this only names which surfaces carried one.
///
/// `system` is excluded on purpose: `system.rs` already logs that drop at
/// DEBUG, so re-reporting it here would double-log the same surface.
/// Pure function of `req` -- no logging, no mutation -- so the detection
/// can be unit-tested directly.
fn dropped_cache_surfaces(req: &ChatRequest) -> Vec<&'static str> {
    let mut surfaces: Vec<&'static str> = Vec::new();
    for bp in req.cache_breakpoints() {
        let name = match bp.position {
            BreakpointPosition::Tools => "tools",
            BreakpointPosition::Messages => "messages",
            BreakpointPosition::TopLevel => "top-level",
            // Already logged at DEBUG in system.rs; skip to avoid a double-log.
            // This `continue` skips only the REPORTING of a system-surface
            // marker, never the marker's translation: `system.rs` owns both
            // the drop and its record for that surface. Nothing is lost here
            // that is not accounted for there.
            // TRANSLATION-DROP: structural -- de-duplicates the system surface's diagnostic; the system surface owns that drop and its record
            BreakpointPosition::System => continue,
        };
        if !surfaces.contains(&name) {
            surfaces.push(name);
        }
    }
    surfaces
}

/// Count the client thinking choice this wire loses when an Anthropic client
/// sent a `thinking.type` canonical reasoning cannot express: `reasoning` is
/// built from the canonical config alone, which holds the default for it.
/// TRANSLATION-DROP: lane=openai-responses class=thinking_type_unrepresentable test=an_unmodeled_thinking_type_counts_one_openai_responses_drop
fn count_unmodeled_thinking_type(req: &ChatRequest) {
    if crate::translation_drop_metrics::carries_unmodeled_thinking_type(req) {
        record_translation_drop(super::LANE, "thinking_type_unrepresentable");
    }
}

/// Remove this request's plain-text prior-turn reasoning, which a Responses
/// `reasoning` input item replays only with its encrypted content, and count
/// the loss once on the openai-responses lane, Bedrock Mantle included.
/// TRANSLATION-DROP: lane=openai-responses class=reasoning_plaintext_unsupported test=plain_text_history_reasoning_counts_once_and_is_declared_on_the_openai_responses_lane
fn count_plaintext_reasoning(id: &str, auth_kind: super::AuthKind, req: &ChatRequest) {
    if crate::plaintext_reasoning::strip_plaintext_reasoning(req, |msg, typed| {
        super::messages::sent_reasoning_text(msg, typed, auth_kind)
    }) {
        record_translation_drop(super::LANE, "reasoning_plaintext_unsupported");
        tracing::debug!(
            provider = %id,
            "openai-responses egress: plain-text history reasoning dropped; a reasoning item \
             replays only with its encrypted content",
        );
    }
}

/// The client sampling parameters this egress withholds, by wire path, with
/// whether the request carries each.
const fn sampling_params(req: &ChatRequest) -> [(&'static str, bool); 2] {
    [
        ("/temperature", req.temperature.is_some()),
        ("/top_p", req.top_p.is_some()),
    ]
}

/// Withhold what a client of another dialect spelled for that dialect's
/// wire: its top-level extras keys outside the ones every surface applies,
/// and the members it carried on its messages, parts, tools and system
/// blocks. No field, input item or tool here emits them. Each is declared
/// removed and the request counts once, whichever of the two it withheld.
/// A Responses client's members are this wire's own, and the extras merge
/// and input build decide them per surface. Runs ahead of every fallible
/// step, so a request that then fails still counts. Names keys, never
/// values.
/// TRANSLATION-DROP: lane=openai-responses class=foreign_dialect_extra test=a_foreign_client_carried_member_is_absent_declared_and_counted_once_on_every_responses_surface
fn withhold_foreign_extras(id: &str, auth_kind: AuthKind, req: &ChatRequest) {
    let mut withheld = ForeignDialectExtraTally::default();
    let mut top_level = extras::foreign_top_level_keys(req, auth_kind);
    claim_search_option(req, &mut top_level);
    withheld.record(&top_level);
    declare_foreign_keys(crate::wire_declare::tap(req), &top_level);
    withhold_carried_members(req, auth_kind.egress_kind(), &mut withheld);
    if withheld.dropped() {
        record_translation_drop(super::LANE, "foreign_dialect_extra");
        tracing::debug!(
            provider = id,
            keys = %withheld.keys_for_log(),
            "openai-responses egress: client extras from another ingress dialect dropped",
        );
    }
}

/// Count, once per request, the client `temperature` / `top_p` this egress
/// leaves off the wire. `ResponsesRequest` carries neither field on any auth
/// surface: the ChatGPT-OAuth backend refuses fields codex never sends, and
/// nothing records that the API-key or Mantle surfaces accept them.
/// TRANSLATION-DROP: lane=openai-responses class=sampling_param_unsupported test=sampling_params_withheld_count_once_and_declare_each_path
fn count_withheld_sampling_params(req: &ChatRequest) {
    if sampling_params(req).iter().any(|(_, carried)| *carried) {
        record_translation_drop(super::LANE, "sampling_param_unsupported");
    }
}

/// Emit one DEBUG naming every cache-prefix surface carrying a caller
/// `cache_control` marker that the Responses egress drops, and count the
/// drop once for the request. Matches the openai-compat egress convention
/// (`check_dropped_anthropic_fields`), which logs every dropped
/// cache_control carrier at DEBUG: the lane has no breakpoint surface, so
/// the drop is inherent to routing there and the counter carries the rate. Logs only the surface
/// name(s) + a count: no message content, no bodies, no secrets.
///
/// The DEBUG and the COUNTER have deliberately different surface sets. The
/// DEBUG excludes `system` because `system.rs` already logs that surface at
/// DEBUG and a second record would double-report it. The counter includes
/// it, because a request whose ONLY marker sat on a system block did have a
/// marker dropped, and a counter that missed it would understate the lane's
/// drop rate. Both fire at most once per request either way.
///
/// Cross-dialect only. The Responses wire has no prompt-cache breakpoint
/// field, so its ingress mints no `cache_control` anywhere -- every content
/// part and system block it builds sets the marker to `None`. A marker
/// reaching this egress therefore came from an Anthropic-shape or
/// OpenAI-shape client. Seed per foundations sec 14, deletion-blocked
/// pending per-lane wire evidence.
/// TRANSLATION-DROP: lane=openai-responses class=cache_control_unsupported test=cache_control_marker_drops_from_the_wire_and_counts
fn log_dropped_cache_control(req: &ChatRequest) {
    if !req.cache_breakpoints().is_empty() {
        record_translation_drop(super::LANE, "cache_control_unsupported");
    }
    let surfaces = dropped_cache_surfaces(req);
    if surfaces.is_empty() {
        return;
    }
    tracing::debug!(
        dropped_surfaces = ?surfaces,
        dropped_count = surfaces.len(),
        "openai-responses egress: cache_control dropped (Responses API has no \
         prompt-cache breakpoint surface)"
    );
}

#[cfg(test)]
#[path = "request_tests.rs"]
mod tests;

// response_format round-trip: the Responses ingress parses inbound
// text.format into req.response_format; the egress must re-emit it onto
// text.format (same-protocol regression).
#[cfg(test)]
mod response_format_tests {
    use super::translate;
    use crate::openai_responses::{AuthKind, OpenAiResponsesConfig};
    use routectl_core::{ChatRequest, Message, MessageContent, Role};
    use serde_json::json;

    fn cfg() -> OpenAiResponsesConfig {
        let mut c = OpenAiResponsesConfig::new("openai-responses:test", "literal:test");
        c.auth_kind = AuthKind::ChatgptOauth;
        c
    }

    fn req_with(response_format: Option<serde_json::Value>) -> ChatRequest {
        ChatRequest {
            model: "gpt-5".into(),
            messages: vec![Message {
                refusal: None,
                role: Role::User,
                content: MessageContent::Text("hi".into()),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: serde_json::Map::new(),
            }]
            .into(),
            response_format,
            ..Default::default()
        }
    }

    #[test]
    fn json_schema_response_format_round_trips_to_text_format() {
        let req = req_with(Some(json!({
            "type": "json_schema",
            "json_schema": {
                "name": "widget",
                "schema": {"type": "object", "required": ["x"]},
                "strict": true
            }
        })));
        let request = translate(&cfg(), &req).unwrap();
        let body = serde_json::to_value(&request).unwrap();
        let fmt = &body["text"]["format"];
        assert_eq!(fmt["type"], "json_schema", "got: {body}");
        assert_eq!(fmt["name"], "widget", "got: {body}");
        assert_eq!(fmt["schema"]["required"][0], "x", "got: {body}");
        assert_eq!(fmt["strict"], true, "got: {body}");
    }

    #[test]
    fn json_object_response_format_round_trips_to_text_format() {
        let req = req_with(Some(json!({"type": "json_object"})));
        let request = translate(&cfg(), &req).unwrap();
        let body = serde_json::to_value(&request).unwrap();
        assert_eq!(body["text"]["format"]["type"], "json_object", "got: {body}");
    }

    #[test]
    fn response_format_merges_with_verbosity_from_provider_extras() {
        // The ingress lifts the non-format remainder of `text` (e.g.
        // verbosity) into provider_extras["text"]; the egress must keep it
        // and merge the format alongside.
        let mut req = req_with(Some(json!({"type": "json_object"})));
        req.provider_extras = Some(json!({"text": {"verbosity": "low"}}));
        let request = translate(&cfg(), &req).unwrap();
        let body = serde_json::to_value(&request).unwrap();
        assert_eq!(body["text"]["verbosity"], "low", "got: {body}");
        assert_eq!(body["text"]["format"]["type"], "json_object", "got: {body}");
    }

    #[test]
    fn caller_text_format_wins_over_response_format() {
        // An operator-supplied text.format is left untouched.
        let mut req = req_with(Some(json!({"type": "json_object"})));
        req.provider_extras = Some(json!({
            "text": {"format": {"type": "json_schema", "name": "op", "schema": {}}}
        }));
        let request = translate(&cfg(), &req).unwrap();
        let body = serde_json::to_value(&request).unwrap();
        assert_eq!(
            body["text"]["format"]["type"], "json_schema",
            "caller text.format must win: {body}"
        );
    }

    #[test]
    fn no_response_format_leaves_text_absent() {
        let req = req_with(None);
        let request = translate(&cfg(), &req).unwrap();
        let body = serde_json::to_value(&request).unwrap();
        assert!(body.get("text").is_none(), "got: {body}");
    }
}
