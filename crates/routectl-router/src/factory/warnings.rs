//! Non-fatal config warnings.

use routectl_providers::openai_compat::PARALLEL_TOOL_CALLS_KEY;
use serde_json::Value;

use crate::config::ProviderEntry;
#[cfg(feature = "gemini")]
use crate::config::provider_descriptor::Format;

/// Returns `true` when `entry` is `anthropic-messages` with
/// `context_management = true`. `false` for any other shape. Used by the
/// model-binding warning path to scope the guard to the only format where
/// the `context_management` emulation flag exists.
fn anthropic_api_uses_context_management(entry: &ProviderEntry) -> bool {
    entry.format() == crate::config::Format::AnthropicMessages
        && entry.context_management == Some(true)
}

const CONTEXT_MANAGEMENT_NEEDS_PRESERVE: &str = concat!(
    "context_management = true on this anthropic-api provider but history_reasoning is not \
     'preserve' on the model; thinking echo-back is required for multi-turn continuity. See ",
    routectl_core::doc_link!(
        "PROVIDER-QUIRKS.md",
        "deepseek-anthropic-and-similar-context_management-beta-emulation"
    ),
    " for the recommended config."
);

/// Emit a structured WARN when an anthropic-api provider declares
/// `context_management = true` but the model's `history_reasoning`
/// is missing or set to anything other than `Preserve`. The two
/// settings are complementary: `context_management` controls the
/// outgoing-request shaping for non-Anthropic anthropic-api endpoints
/// (DeepSeek `/anthropic`, vLLM, LM Studio) while `history_reasoning =
/// "preserve"` ensures thinking blocks ride back into the request
/// history so multi-turn continuity is preserved upstream.
///
/// Silent for any other shape: `context_management = false`,
/// `history_reasoning = Preserve`, or non-anthropic-api providers.
/// The literal strings `context_management` and `history_reasoning`
/// appear in the message body so operators can grep the runbook
/// without hunting for the exact wording.
pub(super) fn warn_context_management_needs_preserve(
    provider_name: &str,
    nickname: &str,
    entry: &ProviderEntry,
    history_reasoning: Option<crate::config::HistoryReasoning>,
) {
    if !anthropic_api_uses_context_management(entry) {
        return;
    }
    if matches!(
        history_reasoning,
        Some(crate::config::HistoryReasoning::Preserve)
    ) {
        return;
    }
    tracing::warn!(
        provider = provider_name,
        model = nickname,
        "{CONTEXT_MANAGEMENT_NEEDS_PRESERVE}"
    );
}

/// Advisory (never fatal) load-time check on the Cloud Code host surface:
/// warn when a `gemini-cloud-code` entry pins `base_url` at the PRODUCTION
/// Cloud Code host. The pin is honored verbatim -- routectl never rewrites
/// it and never issues a second request against the other host -- but the
/// lane default is the daily host, and a consumer seat (one not covered by
/// the GCP terms of service) serves on daily, so a production pin is a
/// plausible cause of a permission / quota rejection the operator would
/// otherwise read as an account problem.
///
/// The host test is [`routectl_providers::gemini::is_prod_host`]: an exact
/// match on the PARSED host, so a lookalike authority
/// (`<prod-host>.example.test`, `<prod-host>@evil.example`, the host inside
/// a path) does not fire the warning. Silent for an explicit daily pin and
/// every `gemini` entry -- the Cloud Code hosts are not on the api-key lane
/// at all.
///
/// Not `const`: with `gemini` enabled the body allocates and formats. Only
/// the reduced build collapses to the empty-`Vec` arm, and constness is
/// part of the recorded public API -- so it cannot vary by feature.
#[allow(clippy::missing_const_for_fn)]
pub fn cloudcode_host_warnings(config: &crate::config::Config) -> Vec<String> {
    #[cfg(feature = "gemini")]
    {
        config
            .providers
            .iter()
            .filter(|(_, entry)| {
                entry.format() == Format::GeminiCloudCode
                    && entry
                        .base_url
                        .as_deref()
                        .is_some_and(routectl_providers::gemini::is_prod_host)
            })
            .map(|(provider_name, _)| {
                format!(
                    "[providers.{provider_name}] base_url pins this cloud-code entry to the \
                     production cloud-code host; the lane default is the daily host, and \
                     consumer (non-GCP-ToS) seats serve on the daily host. If this entry is \
                     rejected on permission or quota, the pin is a candidate cause -- set \
                     base_url to https://daily-cloudcode-pa.googleapis.com to serve on the \
                     daily host."
                )
            })
            .collect()
    }
    #[cfg(not(feature = "gemini"))]
    {
        let _ = config;
        Vec::new()
    }
}

/// Advisory (never fatal) load-time check on the Cloud Code model-id
/// surface: warn when a `[models.X]` entry served by a `cloud-code` Gemini
/// provider pins an `upstream` id Google has deprecated server-side. The id
/// still resolves upstream, so the request succeeds -- but it is served by
/// whatever Google now aliases the name to, which is not what the config
/// says. The message names the verified replacement so the fix is a single
/// edit.
///
/// The provider-format gate is load-bearing, not a scoping nicety:
/// `gemini-2.5-flash` is a LIVE, current id on the native api-key REST
/// surface. A `gemini` entry pinning it is correct config and must stay
/// silent; only the `cloud-code` lane has the alias problem.
///
/// The alias list itself lives provider-side in
/// [`routectl_providers::gemini::deprecated_alias_replacement`] -- one home
/// to edit when Google churns the catalog again.
///
/// A `[models.X] provider` value naming a `[pools.X]` block rather than a
/// `[providers.X]` entry is not inspected: the join here is against
/// `config.providers` only.
///
/// Not `const`: with `gemini` enabled the body allocates and formats. Only
/// the reduced build collapses to the empty-`Vec` arm, and constness is
/// part of the recorded public API -- so it cannot vary by feature.
#[allow(clippy::missing_const_for_fn)]
pub fn cloudcode_model_warnings(config: &crate::config::Config) -> Vec<String> {
    #[cfg(feature = "gemini")]
    {
        use routectl_providers::gemini::deprecated_alias_replacement;

        let mut warnings = Vec::new();
        for (nickname, model) in &config.models {
            if config
                .providers
                .get(&model.provider)
                .is_none_or(|entry| entry.format() != Format::GeminiCloudCode)
            {
                continue;
            }
            if let Some(replacement) = deprecated_alias_replacement(&model.upstream) {
                warnings.push(format!(
                    "[models.{nickname}] upstream `{upstream}` is a deprecated Cloud Code \
                     model id: Google still resolves it, but server-side it now aliases to \
                     another model, so this entry does not serve what its id says. Set \
                     upstream = \"{replacement}\" (verified end-to-end on the cloud-code \
                     lane). The id remains current on the `gemini` format -- only \
                     gemini-cloud-code entries need the change.",
                    upstream = model.upstream,
                ));
            }
        }
        warnings
    }
    #[cfg(not(feature = "gemini"))]
    {
        let _ = config;
        Vec::new()
    }
}

/// Advisory (never fatal) load-time check on the codex identity surface:
/// warn when an openai-responses provider on the ChatGPT Codex host overrides the
/// `version` or `user-agent` identity header via `header_extras` with a
/// value that diverges from the derived codex identity. The override still
/// WINS (the merge order is unchanged and settled) -- this only surfaces
/// that the operator is emitting a fingerprint other than the one routectl
/// derives, which the chatgpt.com backend may flag. A matching or absent
/// override is silent.
///
/// The comparison is against the identity routectl WOULD derive from the
/// resolved `codex_version` (config-level, independent of whether the
/// process-global identity has been installed yet), so it fires the same
/// way on the `config check` path as on the serve boot path.
///
/// Not `const`: with `openai-responses` enabled the body allocates and
/// formats. Only the reduced build collapses to the empty-`Vec` arm, and
/// constness is part of the recorded public API -- so it cannot vary by
/// feature.
#[allow(clippy::missing_const_for_fn)]
pub fn codex_identity_warnings(config: &crate::config::Config) -> Vec<String> {
    #[cfg(feature = "openai-responses")]
    {
        use routectl_core::identity::codex::{CodexIdentity, PINNED_CODEX_VERSION};

        let effective_version = super::validate::resolved_codex_version(config)
            .unwrap_or_else(|| PINNED_CODEX_VERSION.to_string());
        let identity = CodexIdentity::new(&effective_version);

        let mut warnings = Vec::new();
        for (provider_name, entry) in &config.providers {
            if !entry.is_chatgpt_oauth_responses() {
                continue;
            }
            for (key, value) in entry.header_extras() {
                match key.to_ascii_lowercase().as_str() {
                    "version" if value != identity.version() => warnings.push(format!(
                        "[providers.{provider_name}.header_extras] version = \"{value}\" overrides \
                         the derived codex identity version \"{}\"; the override wins but emits a \
                         fingerprint routectl did not derive",
                        identity.version(),
                    )),
                    "user-agent" if value != identity.user_agent() => warnings.push(format!(
                        "[providers.{provider_name}.header_extras] user-agent overrides the \
                         derived codex User-Agent; the override wins but emits a fingerprint \
                         routectl did not derive"
                    )),
                    _ => {}
                }
            }
        }
        warnings
    }
    #[cfg(not(feature = "openai-responses"))]
    {
        let _ = config;
        Vec::new()
    }
}

/// Advisory (never fatal) load-time check on `[models.X] header_extras`:
/// one line per auth-reserved key (`authorization`, `x-api-key`,
/// `anthropic-version`, case-insensitive). The dispatch-layer merge drops
/// such a key from every request, so the configured value never reaches
/// the wire; the provider's own resolved auth header is what ships.
pub fn auth_reserved_header_warnings(config: &crate::config::Config) -> Vec<String> {
    config
        .models
        .iter()
        .flat_map(|(nickname, model)| {
            model
                .header_extras
                .keys()
                .filter(|header| crate::router::is_auth_reserved(header))
                .map(move |header| {
                    format!(
                        "[models.{nickname}.header_extras] {header} is auth-reserved and is \
                         dropped from every request: configure credentials on the provider \
                         (credential / auth) instead"
                    )
                })
        })
        .collect()
}

/// Advisory (never fatal) load-time check on `payload_extras`: one line per
/// `[providers.X]` or `[models.X]` entry whose own `parallel_tool_calls` is not
/// a boolean. The value is kept as written, so the line is what tells the
/// operator about it. It names the kind of value, never the value.
pub fn payload_extras_warnings(config: &crate::config::Config) -> Vec<String> {
    let providers = config
        .providers
        .iter()
        .map(|(name, entry)| ("providers", name, entry.payload_extras.as_ref()));
    let models = config
        .models
        .iter()
        .map(|(name, entry)| ("models", name, entry.payload_extras.as_ref()));
    providers
        .chain(models)
        .filter_map(|(table, name, extras)| {
            let value = extras?.get(PARALLEL_TOOL_CALLS_KEY)?;
            let kind = match value {
                Value::Bool(_) => return None,
                Value::Null => "null",
                Value::Number(_) => "a number",
                Value::String(_) => "a string",
                Value::Array(_) => "a list",
                Value::Object(_) => "an object",
            };
            Some(format!(
                "[{table}.{name}] payload_extras.{PARALLEL_TOOL_CALLS_KEY} is {kind}, not true \
                 or false: routectl does not correct it, and a provider that receives it may \
                 refuse the request"
            ))
        })
        .collect()
}

#[cfg(test)]
#[path = "warnings_tests.rs"]
mod warnings_tests;
