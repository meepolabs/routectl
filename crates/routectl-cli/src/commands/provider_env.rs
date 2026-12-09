//! Conventional per-provider-kind credential env-var table.
//!
//! Maps each config-nameable provider kind (one a `[providers.X]` block can
//! declare in this build) to the single conventional environment variable
//! an onboarding flow may OFFER as an `env://VAR` credential ref. This
//! table exists only to SUGGEST a resolvable var to the operator -- it
//! never auto-routes a credential and never reads the environment itself.
//!
//! Two classifications cover every config-nameable provider kind:
//!
//! - IN-TABLE (`ENV_VAR_TABLE`): kinds with a single well-known env var.
//! - EXCLUDED ([`EXCLUDED_KINDS`]): kinds that intentionally have NO single
//!   conventional var (e.g. multi-var cloud credentials, or a credential
//!   that is oauth-only in practice).
//!
//! A config-nameable kind absent from BOTH lists trips the completeness
//! guard in the tests below, forcing a deliberate decision when a new
//! provider kind joins. Lookups gate on
//! [`routectl_router::is_config_provider_kind`], the same vocabulary
//! `[providers.X].format` resolves to -- not baked-catalog membership, which a
//! config-nameable kind can have zero rows in (today `gemini`) while still
//! being fully configurable.

use routectl_core::identity::anthropic::ANTHROPIC_API_HOST;
use routectl_core::identity::is_exact_https_host_in;
use routectl_core::provider_kind::config as kind;
use routectl_router::ProviderEntry;

/// The OpenAI API host, where `OPENAI_API_KEY` is issued for.
const OPENAI_API_HOST: &str = "api.openai.com";

/// The public Gemini REST host, where `GEMINI_API_KEY` is issued for.
const GEMINI_API_HOST: &str = "generativelanguage.googleapis.com";

/// Config-nameable provider kinds paired with their single conventional
/// credential env var and the vendor host(s) that var's key belongs to.
/// Keys are the stable `kind_str()` discriminants (`anthropic-api`,
/// `openai-compat`, ...). Both openai-family kinds share `OPENAI_API_KEY`,
/// the vendor's conventional variable. `gemini`'s `api-key` auth mode uses
/// `GEMINI_API_KEY` (its `cloud-code` auth mode is oauth-only and has no env
/// var to offer, but this table names one convention per kind, not per auth
/// mode). The kind names the wire format, not the vendor, so the var is
/// offered only to an entry on one of its row's hosts.
static ENV_VAR_TABLE: &[(&str, &str, &[&str])] = &[
    (
        kind::ANTHROPIC_API,
        "ANTHROPIC_API_KEY",
        &[ANTHROPIC_API_HOST],
    ),
    (kind::OPENAI_COMPAT, "OPENAI_API_KEY", &[OPENAI_API_HOST]),
    (kind::OPENAI_RESPONSES, "OPENAI_API_KEY", &[OPENAI_API_HOST]),
    (kind::GEMINI, "GEMINI_API_KEY", &[GEMINI_API_HOST]),
];

/// Config-nameable provider kinds deliberately omitted from
/// `ENV_VAR_TABLE`: kinds with no single conventional credential var to
/// offer.
pub static EXCLUDED_KINDS: &[&str] = &[
    // Bedrock authenticates with multi-var AWS credentials
    // (AWS_ACCESS_KEY_ID + AWS_SECRET_ACCESS_KEY, plus an optional
    // AWS_SESSION_TOKEN and region), so there is no single env var to
    // offer as one `env://VAR` credential ref.
    kind::BEDROCK,
];

/// The conventional credential env-var name for a config-nameable provider
/// `kind`, or `None` when the kind is not config-nameable in this build or
/// carries no single conventional var (see [`EXCLUDED_KINDS`]).
///
/// Gated on [`routectl_router::is_config_provider_kind`]: a kind no
/// `[providers.X]` block can declare in this build never resolves, even if
/// a stray table entry named it.
#[must_use]
pub fn env_var_for_kind(kind: &str) -> Option<&'static str> {
    if !routectl_router::is_config_provider_kind(kind) {
        return None;
    }
    table_row(kind).map(|(_, var, _)| *var)
}

/// The conventional env var to offer as `entry`'s credential: its kind's
/// var (see [`env_var_for_kind`]) only when `entry` is on no cloud and its
/// `base_url` is that vendor's own host (https, no userinfo, no port, exact
/// host). `None` for every other entry, so one vendor's key is never offered
/// to another vendor's address.
#[must_use]
pub(crate) fn env_var_offer_for_entry(entry: &ProviderEntry) -> Option<&'static str> {
    if entry.cloud.is_some() {
        return None;
    }
    let base_url = entry.base_url.as_deref()?;
    let kind = entry.kind_str();
    if !routectl_router::is_config_provider_kind(kind) {
        return None;
    }
    table_row(kind)
        .filter(|(_, _, hosts)| is_exact_https_host_in(base_url, hosts))
        .map(|(_, var, _)| *var)
}

fn table_row(kind: &str) -> Option<&'static (&'static str, &'static str, &'static [&'static str])> {
    ENV_VAR_TABLE
        .iter()
        .find(|(table_kind, _, _)| *table_kind == kind)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn env_var_for_kind_returns_conventional_var_for_each_in_table_kind() {
        assert_eq!(env_var_for_kind("anthropic-api"), Some("ANTHROPIC_API_KEY"));
        assert_eq!(env_var_for_kind("openai-compat"), Some("OPENAI_API_KEY"));
        assert_eq!(env_var_for_kind("openai-responses"), Some("OPENAI_API_KEY"));
        assert_eq!(env_var_for_kind("gemini"), Some("GEMINI_API_KEY"));
    }

    #[test]
    fn env_var_for_kind_returns_none_for_excluded_config_kind() {
        // Bedrock is config-nameable but deliberately excluded (multi-var
        // creds).
        assert!(routectl_router::is_config_provider_kind("bedrock"));
        assert_eq!(env_var_for_kind("bedrock"), None);
    }

    #[test]
    fn env_var_for_kind_returns_none_for_kind_no_config_can_name() {
        assert_eq!(env_var_for_kind("not-a-real-kind"), None);
    }

    #[test]
    fn every_table_kind_is_config_nameable() {
        // Drift guard: the table may only name kinds this build's config
        // schema knows.
        for (kind, _, _) in ENV_VAR_TABLE {
            assert!(
                routectl_router::is_config_provider_kind(kind),
                "table kind {kind:?} is not config-nameable",
            );
        }
    }

    #[test]
    fn every_excluded_kind_is_config_nameable_and_has_no_table_entry() {
        for kind in EXCLUDED_KINDS {
            assert!(
                routectl_router::is_config_provider_kind(kind),
                "excluded kind {kind:?} is not config-nameable",
            );
            assert!(
                !ENV_VAR_TABLE
                    .iter()
                    .any(|(table_kind, _, _)| table_kind == kind),
                "excluded kind {kind:?} also appears in the table",
            );
        }
    }

    #[test]
    fn every_config_kind_is_classified_in_table_or_excluded() {
        // Forces a decision when a new provider kind joins the config
        // schema: each config-nameable kind must be either in the table or
        // on the exclusion list, never silently unclassified.
        let config_kinds: BTreeSet<&str> = routectl_router::CONFIG_PROVIDER_KINDS
            .iter()
            .copied()
            .collect();

        for kind in config_kinds {
            let in_table = ENV_VAR_TABLE
                .iter()
                .any(|(table_kind, _, _)| *table_kind == kind);
            let excluded = EXCLUDED_KINDS.contains(&kind);
            assert!(
                in_table ^ excluded,
                "config kind {kind:?} must be classified in exactly one of \
                 the table or the exclusion list (in_table={in_table}, \
                 excluded={excluded})",
            );
        }
    }

    #[test]
    fn each_table_host_is_the_host_its_entry_builder_produces() {
        use routectl_providers::openai_responses::AuthKind as ResponsesAuthKind;

        let rows: &[(&str, ProviderEntry, &str)] = &[
            (
                "anthropic-api builder",
                ProviderEntry::anthropic_api(String::new()),
                ANTHROPIC_API_HOST,
            ),
            (
                "openai-responses api-key builder",
                ProviderEntry::openai_responses(String::new())
                    .with_openai_responses_auth_kind(ResponsesAuthKind::ApiKey),
                OPENAI_API_HOST,
            ),
            (
                "gemini builder",
                ProviderEntry::gemini(String::new()),
                GEMINI_API_HOST,
            ),
        ];
        for (row, entry, host) in rows {
            let base_url = entry.base_url.as_deref().expect("builder sets a base_url");
            assert!(
                is_exact_https_host_in(base_url, &[host]),
                "{row}: base {base_url:?} is not on {host:?}",
            );
            assert!(
                env_var_offer_for_entry(entry).is_some(),
                "{row}: an entry on its builder base must get the offer",
            );
        }
        assert!(
            env_var_offer_for_entry(&ProviderEntry::openai_compat(
                "https://api.openai.com/v1",
                String::new()
            ))
            .is_some(),
            "openai-compat on the OpenAI API host must get the offer",
        );
    }

    #[test]
    fn env_var_offer_for_entry_is_none_for_an_entry_on_a_cloud() {
        use routectl_router::{Auth, Format};

        for format in [
            Format::AnthropicMessages,
            Format::OpenaiChat,
            Format::OpenaiResponses,
        ] {
            let entry = ProviderEntry::cloud_aws(format, "us-east-1", String::new(), Auth::Bearer);
            assert_eq!(
                env_var_offer_for_entry(&entry),
                None,
                "{}: an entry on a cloud gets no offer",
                format.as_str(),
            );
        }
    }
}
