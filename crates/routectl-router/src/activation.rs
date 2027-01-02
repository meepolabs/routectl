//! Auto-activation inventory: which routectl-owned OAuth providers carry
//! a usable local credential, computed purely from local probes plus the
//! operator config. It never imports the dispatch path (`router` /
//! `factory`), so activation state is "never traffic" by construction;
//! alias reachability shares only the bounded walk in `alias_walk` with
//! dispatch, under its own overflow policy. The server layer maps [`diff`]
//! output to tracing events; this module emits none itself and stays
//! testable without a subscriber.
//!
//! Redaction contract (hard rule): no type in this module ever carries a
//! token, a filesystem path, or an env-var value. Every field is a
//! display-safe discriminant -- an OAuth provider id, a stable config
//! kind token, a machine-readable reason code, or a bool.

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::fmt;

use routectl_auth::LocalProbe;

use crate::alias_walk::walk_value;
use crate::config::provider_descriptor::{format_row, vendor_row};
use crate::config::{AliasValue, Config, is_config_provider_kind};

/// Machine-readable reason an OAuth provider is not activated. Closed set
/// of display-safe discriminants (snake_case reason codes chosen to match
/// the config kind vocabulary and the audit-event field contract). No
/// variant ever carries a secret, path, or env value.
///
/// `#[non_exhaustive]`: a future managed-file credential source may add
/// reason codes without breaking callers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum UnresolvedReason {
    /// No OAuth record exists for the provider.
    OauthMissing,
    /// A record exists but the access token is expired and no refresh
    /// token can revive it.
    OauthExpired,
    /// No OAuth store exists to probe (HOME/XDG absent).
    OauthStoreUnavailable,
    /// No `[providers.X]` block in this build can declare the provider's
    /// own-credential config kind -- either the id maps to no kind at all,
    /// or the kind's cargo feature is off in this binary.
    NotCataloged,
    /// A local probe reported an outcome this module does not yet map --
    /// treated conservatively as unresolved rather than assumed usable.
    Unknown,
}

impl UnresolvedReason {
    /// Stable snake_case reason code, safe to surface in logs and audit
    /// events. Discriminant only -- never a secret, path, or env value.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::OauthMissing => "oauth_missing",
            Self::OauthExpired => "oauth_expired",
            Self::OauthStoreUnavailable => "oauth_store_unavailable",
            Self::NotCataloged => "not_cataloged",
            Self::Unknown => "unknown",
        }
    }
}

impl fmt::Display for UnresolvedReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Activation status of a single OAuth provider.
///
/// `#[non_exhaustive]`: additive states may appear as new credential
/// sources land.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ActivationStatus {
    /// A usable local credential is present.
    Activated,
    /// Not usable; the `reason` says why.
    Unresolved {
        /// Why the credential is not usable.
        reason: UnresolvedReason,
    },
}

impl ActivationStatus {
    /// True iff this is [`ActivationStatus::Activated`].
    #[must_use]
    pub const fn is_activated(&self) -> bool {
        matches!(self, Self::Activated)
    }
}

/// One provider's activation record.
///
/// `#[non_exhaustive]`: model-granularity fields are expected to be added
/// additively later.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ActivationEntry {
    /// The provider's own-credential config kind token (`kind_str()`),
    /// e.g. `anthropic-api`. Always the value from the hardcoded id->kind
    /// map; empty only for an unmapped id (a drift-guard failure, never
    /// expected at runtime).
    pub provider_kind: &'static str,
    /// Whether the credential is usable, and if not, why.
    pub status: ActivationStatus,
    /// True iff a configured provider references this OAuth credential
    /// (`oauth://<id>` credential, bare or seat-labeled) AND the alias
    /// table reaches that provider, directly or as a member of a pool.
    pub referenced_by_aliases: bool,
}

/// The full activation inventory, keyed by OAuth provider id. Ordered
/// (`BTreeMap`) so diffs and audit output are deterministic.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActivationState {
    entries: BTreeMap<String, ActivationEntry>,
}

impl ActivationState {
    /// Iterate entries in provider-id order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &ActivationEntry)> {
        self.entries.iter().map(|(id, entry)| (id.as_str(), entry))
    }

    /// Look up one provider's record.
    #[must_use]
    pub fn get(&self, provider_id: &str) -> Option<&ActivationEntry> {
        self.entries.get(provider_id)
    }

    /// Number of recorded providers.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True when no providers are recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// A provider that transitioned into the activated set.
///
/// `#[non_exhaustive]`: fields may be added additively.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ActivatedChange {
    /// OAuth provider id.
    pub provider_id: String,
    /// The provider's own-credential config kind token.
    pub provider_kind: &'static str,
    /// Whether the alias table reaches this provider, directly or as a
    /// member of a pool.
    pub referenced_by_aliases: bool,
}

/// A provider that transitioned out of the activated set, with the reason
/// it is now unresolved.
///
/// `#[non_exhaustive]`: fields may be added additively.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct DeactivatedChange {
    /// OAuth provider id.
    pub provider_id: String,
    /// The provider's own-credential config kind token.
    pub provider_kind: &'static str,
    /// Why the credential is now unresolved.
    pub reason: UnresolvedReason,
    /// Whether the alias table reaches this provider, directly or as a
    /// member of a pool.
    pub referenced_by_aliases: bool,
}

/// The transitions between two activation states. Carries only newly
/// activated and newly deactivated providers; unchanged providers (and
/// reason-only changes among unresolved providers) produce no entry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActivationDelta {
    /// Providers that entered the activated set.
    pub newly_activated: Vec<ActivatedChange>,
    /// Providers that left the activated set.
    pub newly_deactivated: Vec<DeactivatedChange>,
}

impl ActivationDelta {
    /// True when nothing changed.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.newly_activated.is_empty() && self.newly_deactivated.is_empty()
    }
}

/// The own-credential config kind for each routectl-owned OAuth provider
/// id: the family token of the format the provider descriptor's vendor row
/// names. Every id in `routectl_auth::oauth::known_provider_ids()` must
/// have a vendor row (pinned by the drift-guard test). Each kind is the
/// stable `kind_str()` token an operator would configure to consume the
/// matching `oauth://<id>` credential:
///   - `anthropic`    -> `anthropic-api`   (claude.ai subscription)
///   - `codex`        -> `openai-responses`(ChatGPT/Codex backend)
///   - `xai`          -> `openai-compat`   (Grok, api.x.ai/v1)
///   - `antigravity`  -> `gemini`          (Gemini Cloud Code egress)
///
/// `gemini` is configurable (and, through the `antigravity` OAuth id, serves
/// live Gemini/Cloud-Code traffic through the overlay lane) despite carrying
/// no baked catalog rows -- see `config::schema::is_config_provider_kind`.
/// Gating this table on baked-catalog membership would therefore be wrong;
/// gating on the config-kind vocabulary is what makes `antigravity` resolve
/// to `Activated` on a present token.
///
/// Public so surfaces outside the activation path (the CLI's login
/// success output) read the id->kind mapping from the descriptor instead
/// of restating it.
#[must_use]
pub fn provider_kind_for_oauth_id(oauth_id: &str) -> Option<&'static str> {
    vendor_row(oauth_id).map(|vendor| format_row(vendor.format).token)
}

/// Map a local probe to an activation status. The catch-all arm handles
/// future `LocalProbe` variants (the enum is `#[non_exhaustive]`)
/// conservatively: an unrecognized outcome is treated as unresolved, not
/// assumed usable.
const fn status_from_probe(probe: LocalProbe) -> ActivationStatus {
    match probe {
        LocalProbe::Present => ActivationStatus::Activated,
        LocalProbe::Missing => ActivationStatus::Unresolved {
            reason: UnresolvedReason::OauthMissing,
        },
        LocalProbe::Expired => ActivationStatus::Unresolved {
            reason: UnresolvedReason::OauthExpired,
        },
        LocalProbe::StoreUnavailable => ActivationStatus::Unresolved {
            reason: UnresolvedReason::OauthStoreUnavailable,
        },
        _ => ActivationStatus::Unresolved {
            reason: UnresolvedReason::Unknown,
        },
    }
}

/// Compute the activation inventory from local credential probes and the
/// operator config. PURE and INFALLIBLE: a broken or absent store surfaces
/// as `Unresolved` entries with typed reasons, never a panic or an error.
///
/// `probes` is the candidate universe -- the caller pairs each
/// `routectl_auth::oauth::known_provider_ids()` entry with its local
/// probe. Each id maps through the hardcoded id->kind table and is gated
/// by [`is_config_provider_kind`]: only an id whose kind a `[providers.X]`
/// block can name in this build, with a `Present` probe, yields
/// `Activated`. This is the config-kind vocabulary, not baked-catalog
/// membership -- a kind can be configurable with zero baked rows (today
/// `gemini`) and still serve real traffic through the overlay lane.
#[must_use]
pub fn compute_activation(probes: &[(&str, LocalProbe)], config: &Config) -> ActivationState {
    let mut entries = BTreeMap::new();
    for (oauth_id, probe) in probes {
        let kind = provider_kind_for_oauth_id(oauth_id);
        let status = if kind.is_some_and(is_config_provider_kind) {
            status_from_probe(*probe)
        } else {
            ActivationStatus::Unresolved {
                reason: UnresolvedReason::NotCataloged,
            }
        };
        entries.insert(
            (*oauth_id).to_string(),
            ActivationEntry {
                provider_kind: kind.unwrap_or(""),
                status,
                referenced_by_aliases: provider_alias_referenced(config, oauth_id),
            },
        );
    }
    ActivationState { entries }
}

/// Diff two activation states into the set of transitions. Pure. A
/// provider is "newly activated" when it is `Activated` in `next` but was
/// not activated in `prev` (absent or unresolved); "newly deactivated"
/// when it is unresolved in `next` but was activated in `prev`. Nothing
/// is emitted for an unchanged provider or a reason-only change among
/// unresolved providers.
///
/// The candidate universe is stable across a run (the same
/// `known_provider_ids()` set every recompute), so diffing over `next`'s
/// keys is complete: a provider never silently disappears.
#[must_use]
pub fn diff(prev: &ActivationState, next: &ActivationState) -> ActivationDelta {
    let mut newly_activated = Vec::new();
    let mut newly_deactivated = Vec::new();
    for (id, entry) in &next.entries {
        let was_activated = prev
            .entries
            .get(id)
            .is_some_and(|e| e.status.is_activated());
        match entry.status {
            ActivationStatus::Activated if !was_activated => {
                newly_activated.push(ActivatedChange {
                    provider_id: id.clone(),
                    provider_kind: entry.provider_kind,
                    referenced_by_aliases: entry.referenced_by_aliases,
                });
            }
            ActivationStatus::Unresolved { reason } if was_activated => {
                newly_deactivated.push(DeactivatedChange {
                    provider_id: id.clone(),
                    provider_kind: entry.provider_kind,
                    reason,
                    referenced_by_aliases: entry.referenced_by_aliases,
                });
            }
            _ => {}
        }
    }
    ActivationDelta {
        newly_activated,
        newly_deactivated,
    }
}

/// Config provider entries the alias table reaches whose `oauth://`
/// credential is unresolved in `state`, in config-key order. A pool-backed
/// model reaches every member of its pool. An entry with no `oauth://` ref,
/// or whose OAuth id `state` does not record, is never listed. Config-only
/// beyond `state`; no secret resolution, no network.
#[must_use]
pub fn unresolved_alias_referenced_entries<'a>(
    state: &ActivationState,
    config: &'a Config,
) -> Vec<&'a str> {
    let reached_providers = alias_reached_provider_entries(config);
    config
        .providers
        .iter()
        .filter(|(key, _)| reached_providers.contains(key.as_str()))
        .filter(|(_, entry)| {
            entry
                .api_key_ref()
                .and_then(oauth_id_from_api_key_ref)
                .and_then(|oauth_id| state.get(oauth_id))
                .is_some_and(|recorded| !recorded.status.is_activated())
        })
        .map(|(key, _)| key.as_str())
        .collect()
}

/// The `[providers]` entries the alias table reaches (alias -> nickname ->
/// model -> provider entry, or every member of the pool the model names).
fn alias_reached_provider_entries(config: &Config) -> BTreeSet<&str> {
    reachable_model_nicknames(config)
        .iter()
        .filter_map(|nick| config.models.get(nick))
        .flat_map(|model| provider_entries_of(config, model.provider.as_str()))
        .collect()
}

/// The `[providers]` entries a model's `provider` value names: a pool's
/// members when it names a `[pools]` block, else the value itself.
fn provider_entries_of<'a>(config: &'a Config, provider: &'a str) -> Vec<&'a str> {
    config.pools.get(provider).map_or_else(
        || vec![provider],
        |pool| pool.members.iter().map(String::as_str).collect(),
    )
}

/// True iff the alias table reaches, directly or through a pool, some
/// configured provider that references `oauth://<oauth_id>` (bare or
/// seat-labeled). Config-only; no secret resolution, no network.
fn provider_alias_referenced(config: &Config, oauth_id: &str) -> bool {
    alias_reached_provider_entries(config)
        .iter()
        .filter_map(|key| config.providers.get(*key))
        .any(|entry| api_key_ref_names_oauth(entry.api_key_ref(), oauth_id))
}

/// True when `api_key_ref` is `oauth://<oauth_id>` or
/// `oauth://<oauth_id>#<seat-label>`.
fn api_key_ref_names_oauth(api_key_ref: Option<&str>, oauth_id: &str) -> bool {
    api_key_ref.and_then(oauth_id_from_api_key_ref) == Some(oauth_id)
}

/// The OAuth provider id an `api_key_ref` names, or `None` when it is not
/// an `oauth://` ref at all. Handles both the bare form
/// (`oauth://<oauth_id>`) and the pool seat-labeled form
/// (`oauth://<oauth_id>#<seat-label>`) -- shared by [`api_key_ref_names_oauth`]
/// and the router's own discovery-time lookup so the two never drift on
/// what an oauth ref looks like.
#[must_use]
pub fn oauth_id_from_api_key_ref(api_key_ref: &str) -> Option<&str> {
    let rest = api_key_ref.strip_prefix("oauth://")?;
    Some(rest.split_once('#').map_or(rest, |(p, _)| p))
}

/// All model nicknames reachable from the alias table: the union of
/// [`reach_into`] over every alias value, glob keys and `default`
/// included, so a `"claude-*" = "sonnet"` entry makes `sonnet` reachable.
fn reachable_model_nicknames(config: &Config) -> BTreeSet<String> {
    let mut reached = BTreeSet::new();
    for value in config.aliases.values() {
        reach_into(config, value, &mut reached);
    }
    reached
}

/// Adds the `[models]` nicknames `value` reaches to `reached`, following
/// nested alias keys (an alias key wins over a model nickname of the same
/// name, as in dispatch). A branch nested past the shared depth bound is
/// skipped and the walk continues with its next sibling, so a too-deep or
/// cyclic branch never hides the leaves written after it.
fn reach_into(config: &Config, value: &AliasValue, reached: &mut BTreeSet<String>) {
    let Ok(()) = walk_value(
        &config.aliases,
        value,
        0,
        &mut || Ok::<(), Infallible>(()),
        &mut |name: &str| {
            let is_model = config.models.contains_key(name);
            if is_model {
                reached.insert(name.to_string());
            }
            is_model
        },
    );
}

/// The `[models]` nicknames one alias value reaches, by [`reach_into`].
#[cfg(test)]
pub fn reachable_from(config: &Config, value: &AliasValue) -> BTreeSet<String> {
    let mut reached = BTreeSet::new();
    reach_into(config, value, &mut reached);
    reached
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AliasValue, ModelEntry, ProviderEntry};

    fn state_with(entries: Vec<(&str, ActivationEntry)>) -> ActivationState {
        ActivationState {
            entries: entries
                .into_iter()
                .map(|(id, e)| (id.to_string(), e))
                .collect(),
        }
    }

    fn entry(kind: &'static str, status: ActivationStatus) -> ActivationEntry {
        ActivationEntry {
            provider_kind: kind,
            status,
            referenced_by_aliases: false,
        }
    }

    #[test]
    fn probe_matrix_maps_each_outcome_to_its_status() {
        let cfg = Config::default();
        let probes = [
            ("anthropic", LocalProbe::Present),
            ("codex", LocalProbe::Missing),
            ("xai", LocalProbe::Expired),
            ("antigravity", LocalProbe::StoreUnavailable),
        ];
        let state = compute_activation(&probes, &cfg);

        assert_eq!(
            state.get("anthropic").unwrap().status,
            ActivationStatus::Activated
        );
        // codex -> openai-responses is config-named only when the
        // `openai-responses` feature is on; the probe outcome flows
        // through in that case, otherwise the NotCataloged gate wins.
        #[cfg(feature = "openai-responses")]
        assert_eq!(
            state.get("codex").unwrap().status,
            ActivationStatus::Unresolved {
                reason: UnresolvedReason::OauthMissing
            }
        );
        #[cfg(not(feature = "openai-responses"))]
        assert_eq!(
            state.get("codex").unwrap().status,
            ActivationStatus::Unresolved {
                reason: UnresolvedReason::NotCataloged
            }
        );
        assert_eq!(
            state.get("xai").unwrap().status,
            ActivationStatus::Unresolved {
                reason: UnresolvedReason::OauthExpired
            }
        );
        // antigravity -> gemini is config-named only when the `gemini`
        // feature is on; the probe outcome flows through in that case,
        // otherwise the NotCataloged gate wins regardless of probe.
        #[cfg(feature = "gemini")]
        assert_eq!(
            state.get("antigravity").unwrap().status,
            ActivationStatus::Unresolved {
                reason: UnresolvedReason::OauthStoreUnavailable
            }
        );
        #[cfg(not(feature = "gemini"))]
        assert_eq!(
            state.get("antigravity").unwrap().status,
            ActivationStatus::Unresolved {
                reason: UnresolvedReason::NotCataloged
            }
        );
    }

    #[test]
    fn store_unavailable_maps_to_reason_not_panic() {
        let cfg = Config::default();
        let state = compute_activation(&[("anthropic", LocalProbe::StoreUnavailable)], &cfg);
        assert_eq!(
            state.get("anthropic").unwrap().status,
            ActivationStatus::Unresolved {
                reason: UnresolvedReason::OauthStoreUnavailable
            }
        );
    }

    #[test]
    #[cfg(feature = "gemini")]
    fn gemini_kind_seat_activates_on_present_token() {
        // A live antigravity/gemini seat must not report as a false
        // negative: gemini is config-nameable in this build, and the
        // overlay lane serves it, so a present token activates.
        let cfg = Config::default();
        let state = compute_activation(&[("antigravity", LocalProbe::Present)], &cfg);
        let e = state.get("antigravity").unwrap();
        assert_eq!(e.provider_kind, "gemini");
        assert_eq!(e.status, ActivationStatus::Activated);
    }

    #[test]
    #[cfg(not(feature = "gemini"))]
    fn gemini_kind_gates_before_probe_when_feature_off() {
        // With the `gemini` feature off, no config can name the kind, so a
        // present token is still Unresolved.
        let cfg = Config::default();
        let state = compute_activation(&[("antigravity", LocalProbe::Present)], &cfg);
        let e = state.get("antigravity").unwrap();
        assert_eq!(e.provider_kind, "gemini");
        assert_eq!(
            e.status,
            ActivationStatus::Unresolved {
                reason: UnresolvedReason::NotCataloged
            }
        );
    }

    #[test]
    fn referenced_by_aliases_true_when_alias_reaches_oauth_provider() {
        let mut cfg = Config::default();
        cfg.providers.insert(
            "anthropic".to_string(),
            ProviderEntry::anthropic_api("oauth://anthropic"),
        );
        cfg.models.insert(
            "sonnet".to_string(),
            ModelEntry::new("anthropic", "claude-sonnet-4-5"),
        );
        cfg.aliases.insert(
            "default".to_string(),
            AliasValue::Single("sonnet".to_string()),
        );

        let state = compute_activation(&[("anthropic", LocalProbe::Present)], &cfg);
        let e = state.get("anthropic").unwrap();
        assert!(e.referenced_by_aliases);
        assert_eq!(e.status, ActivationStatus::Activated);
    }

    #[test]
    fn referenced_by_aliases_true_with_seat_label_and_chain() {
        let mut cfg = Config::default();
        cfg.providers.insert(
            "anthropic".to_string(),
            ProviderEntry::anthropic_api("oauth://anthropic#seat-b"),
        );
        cfg.models.insert(
            "sonnet".to_string(),
            ModelEntry::new("anthropic", "claude-sonnet-4-5"),
        );
        // Nested alias: "fast" -> "primary" -> "sonnet".
        cfg.aliases.insert(
            "primary".to_string(),
            AliasValue::Single("sonnet".to_string()),
        );
        cfg.aliases.insert(
            "fast".to_string(),
            AliasValue::Chain(vec!["primary".to_string()]),
        );

        let state = compute_activation(&[("anthropic", LocalProbe::Present)], &cfg);
        assert!(state.get("anthropic").unwrap().referenced_by_aliases);
    }

    #[test]
    fn referenced_by_aliases_false_for_bare_login_empty_config() {
        let cfg = Config::default();
        let state = compute_activation(&[("anthropic", LocalProbe::Present)], &cfg);
        let e = state.get("anthropic").unwrap();
        assert!(!e.referenced_by_aliases);
        assert_eq!(e.status, ActivationStatus::Activated);
    }

    #[test]
    fn referenced_by_aliases_false_when_provider_not_alias_reachable() {
        // Provider references the oauth ref, and a model targets it, but
        // no alias reaches that model.
        let mut cfg = Config::default();
        cfg.providers.insert(
            "anthropic".to_string(),
            ProviderEntry::anthropic_api("oauth://anthropic"),
        );
        cfg.models.insert(
            "sonnet".to_string(),
            ModelEntry::new("anthropic", "claude-sonnet-4-5"),
        );
        let state = compute_activation(&[("anthropic", LocalProbe::Present)], &cfg);
        assert!(!state.get("anthropic").unwrap().referenced_by_aliases);
    }

    #[test]
    fn referenced_by_aliases_false_when_ref_names_other_provider() {
        let mut cfg = Config::default();
        cfg.providers.insert(
            "other".to_string(),
            ProviderEntry::anthropic_api("oauth://codex"),
        );
        cfg.models
            .insert("m".to_string(), ModelEntry::new("other", "x"));
        cfg.aliases
            .insert("default".to_string(), AliasValue::Single("m".to_string()));
        let state = compute_activation(&[("anthropic", LocalProbe::Present)], &cfg);
        assert!(!state.get("anthropic").unwrap().referenced_by_aliases);
    }

    #[test]
    fn referenced_by_aliases_true_via_glob_alias_value() {
        // A glob alias key whose VALUE targets the oauth-backed model makes
        // that model reachable, so referenced_by_aliases is true.
        let mut cfg = Config::default();
        cfg.providers.insert(
            "anthropic".to_string(),
            ProviderEntry::anthropic_api("oauth://anthropic"),
        );
        cfg.models.insert(
            "sonnet".to_string(),
            ModelEntry::new("anthropic", "claude-sonnet-4-5"),
        );
        cfg.aliases.insert(
            "claude-*".to_string(),
            AliasValue::Single("sonnet".to_string()),
        );
        let state = compute_activation(&[("anthropic", LocalProbe::Present)], &cfg);
        assert!(state.get("anthropic").unwrap().referenced_by_aliases);
    }

    #[test]
    fn referenced_by_aliases_follows_alias_key_shadowing_a_model_name() {
        // An alias key that shares a model nickname wins (router shadowing
        // rule): the alias value's target is followed, not the shadowed
        // model. Here `opus` is both a model AND an alias -> `sonnet`.
        let mut cfg = Config::default();
        cfg.providers.insert(
            "anthropic".to_string(),
            ProviderEntry::anthropic_api("oauth://anthropic"),
        );
        cfg.providers.insert(
            "other".to_string(),
            ProviderEntry::openai_compat("https://example.com/v1", "literal:k"),
        );
        // The shadowed model routes to a NON-oauth provider; the alias of
        // the same name routes to the oauth-backed model. Reachability must
        // follow the alias.
        cfg.models
            .insert("opus".to_string(), ModelEntry::new("other", "x"));
        cfg.models.insert(
            "sonnet".to_string(),
            ModelEntry::new("anthropic", "claude-sonnet-4-5"),
        );
        cfg.aliases
            .insert("opus".to_string(), AliasValue::Single("sonnet".to_string()));
        let state = compute_activation(&[("anthropic", LocalProbe::Present)], &cfg);
        assert!(state.get("anthropic").unwrap().referenced_by_aliases);
    }

    #[test]
    fn diff_reports_newly_activated() {
        let prev = state_with(vec![(
            "anthropic",
            entry(
                "anthropic-api",
                ActivationStatus::Unresolved {
                    reason: UnresolvedReason::OauthMissing,
                },
            ),
        )]);
        let next = state_with(vec![(
            "anthropic",
            entry("anthropic-api", ActivationStatus::Activated),
        )]);
        let delta = diff(&prev, &next);
        assert_eq!(delta.newly_activated.len(), 1);
        assert_eq!(delta.newly_activated[0].provider_id, "anthropic");
        assert_eq!(delta.newly_activated[0].provider_kind, "anthropic-api");
        assert!(delta.newly_deactivated.is_empty());
    }

    #[test]
    fn diff_reports_newly_activated_from_absent_prev() {
        let prev = ActivationState::default();
        let next = state_with(vec![(
            "anthropic",
            entry("anthropic-api", ActivationStatus::Activated),
        )]);
        let delta = diff(&prev, &next);
        assert_eq!(delta.newly_activated.len(), 1);
    }

    #[test]
    fn diff_reports_newly_deactivated_with_reason() {
        let prev = state_with(vec![(
            "anthropic",
            entry("anthropic-api", ActivationStatus::Activated),
        )]);
        let next = state_with(vec![(
            "anthropic",
            entry(
                "anthropic-api",
                ActivationStatus::Unresolved {
                    reason: UnresolvedReason::OauthExpired,
                },
            ),
        )]);
        let delta = diff(&prev, &next);
        assert!(delta.newly_activated.is_empty());
        assert_eq!(delta.newly_deactivated.len(), 1);
        assert_eq!(
            delta.newly_deactivated[0].reason,
            UnresolvedReason::OauthExpired
        );
    }

    #[test]
    fn diff_empty_when_unchanged() {
        let s = state_with(vec![
            (
                "anthropic",
                entry("anthropic-api", ActivationStatus::Activated),
            ),
            (
                "codex",
                entry(
                    "openai-responses",
                    ActivationStatus::Unresolved {
                        reason: UnresolvedReason::OauthMissing,
                    },
                ),
            ),
        ]);
        assert!(diff(&s, &s).is_empty());
    }

    #[test]
    fn diff_ignores_reason_only_change_among_unresolved() {
        let prev = state_with(vec![(
            "anthropic",
            entry(
                "anthropic-api",
                ActivationStatus::Unresolved {
                    reason: UnresolvedReason::OauthMissing,
                },
            ),
        )]);
        let next = state_with(vec![(
            "anthropic",
            entry(
                "anthropic-api",
                ActivationStatus::Unresolved {
                    reason: UnresolvedReason::OauthExpired,
                },
            ),
        )]);
        assert!(diff(&prev, &next).is_empty());
    }

    #[test]
    fn every_known_oauth_id_has_a_kind_mapping() {
        for id in routectl_auth::oauth::known_provider_ids() {
            assert!(
                provider_kind_for_oauth_id(id).is_some(),
                "no id->kind mapping for oauth provider `{id}`"
            );
        }
    }

    #[test]
    fn mapped_kind_gating_is_pinned() {
        // Pins which oauth providers' own-credential kinds a `[providers.X]`
        // block can name in this build. anthropic (anthropic-api) and xai
        // (openai-compat) are always configurable; codex (openai-responses)
        // depends on the `openai-responses` cargo feature and antigravity
        // (gemini) depends on the `gemini` cargo feature. An id whose kind's
        // feature is off gates through to Unresolved(NotCataloged)
        // regardless of probe outcome. If this set drifts, the reason-code
        // expectations above must be re-reviewed.
        let gated_through: Vec<&str> = routectl_auth::oauth::known_provider_ids()
            .iter()
            .copied()
            .filter(|id| provider_kind_for_oauth_id(id).is_some_and(is_config_provider_kind))
            .collect();
        let mut expected = vec!["anthropic"];
        #[cfg(feature = "openai-responses")]
        expected.push("codex");
        expected.push("xai");
        #[cfg(feature = "gemini")]
        expected.push("antigravity");
        assert_eq!(gated_through, expected);
    }

    #[test]
    fn unresolved_entries_lists_only_alias_reached_oauth_entries_in_key_order() {
        let mut cfg = Config::default();
        for (key, key_ref) in [
            ("b-seat", "oauth://anthropic#b"),
            ("a-seat", "oauth://anthropic#a"),
            ("env-entry", "env://ANTHROPIC_KEY"),
            ("live-seat", "oauth://xai"),
            ("unreached", "oauth://anthropic#c"),
        ] {
            cfg.providers
                .insert(key.to_string(), ProviderEntry::anthropic_api(key_ref));
            cfg.models.insert(
                format!("{key}-m"),
                ModelEntry::new(key, "claude-sonnet-4-5"),
            );
        }
        cfg.aliases.insert(
            "default".to_string(),
            AliasValue::Chain(
                ["b-seat-m", "a-seat-m", "env-entry-m", "live-seat-m"]
                    .map(String::from)
                    .to_vec(),
            ),
        );
        let state = state_with(vec![
            (
                "anthropic",
                entry(
                    "anthropic-api",
                    ActivationStatus::Unresolved {
                        reason: UnresolvedReason::OauthMissing,
                    },
                ),
            ),
            ("xai", entry("openai-compat", ActivationStatus::Activated)),
        ]);

        assert_eq!(
            unresolved_alias_referenced_entries(&state, &cfg),
            vec!["a-seat", "b-seat"]
        );
    }

    #[test]
    fn unresolved_entries_expand_a_pool_backed_model_to_its_members() {
        // Arrange: alias `fast` reaches model `pooled` on pool `the-pool`,
        // whose two members are logged-out anthropic seats.
        let mut cfg = Config::default();
        for key in ["seat-b", "seat-a"] {
            cfg.providers.insert(
                key.to_string(),
                ProviderEntry::anthropic_api(format!("oauth://anthropic#{key}")),
            );
        }
        cfg.pools.insert(
            "the-pool".to_string(),
            crate::config::PoolEntry::new(vec!["seat-a".into(), "seat-b".into()]),
        );
        cfg.models.insert(
            "pooled".to_string(),
            ModelEntry::new("the-pool", "claude-sonnet-4-5"),
        );
        cfg.aliases
            .insert("fast".to_string(), AliasValue::Single("pooled".to_string()));
        let state = state_with(vec![(
            "anthropic",
            entry(
                "anthropic-api",
                ActivationStatus::Unresolved {
                    reason: UnresolvedReason::OauthMissing,
                },
            ),
        )]);

        // Act / Assert
        assert_eq!(
            unresolved_alias_referenced_entries(&state, &cfg),
            vec!["seat-a", "seat-b"]
        );
    }

    #[test]
    fn referenced_by_aliases_follows_a_leaf_written_after_a_too_deep_branch() {
        // Arrange: `r0 = ["before", "r1", "after"]` with `r1 -> ... -> r9 ->
        // "end"`, nine alias edges deep. Only `after` sits on the OAuth
        // provider, and only the root `r0` reaches it.
        let mut cfg = Config::default();
        cfg.providers.insert(
            "anthropic".to_string(),
            ProviderEntry::anthropic_api("oauth://anthropic"),
        );
        cfg.providers.insert(
            "other".to_string(),
            ProviderEntry::openai_compat("https://example.com/v1", "literal:k"),
        );
        cfg.models.insert(
            "after".to_string(),
            ModelEntry::new("anthropic", "claude-sonnet-4-5"),
        );
        for nickname in ["before", "end"] {
            cfg.models
                .insert(nickname.to_string(), ModelEntry::new("other", "x"));
        }
        cfg.aliases.insert(
            "r0".to_string(),
            AliasValue::Chain(["before", "r1", "after"].map(String::from).to_vec()),
        );
        for i in 1..=9 {
            let next = if i == 9 {
                "end".to_string()
            } else {
                format!("r{}", i + 1)
            };
            cfg.aliases
                .insert(format!("r{i}"), AliasValue::Single(next));
        }

        // Act
        let state = compute_activation(&[("anthropic", LocalProbe::Missing)], &cfg);

        // Assert
        assert!(state.get("anthropic").unwrap().referenced_by_aliases);
    }

    /// Two anthropic seats in pool `seats`, an xai entry, an entry without a
    /// login and a codex entry no model names. Only the aliases differ
    /// between cases.
    fn config_with_a_pool_and_aliases(aliases: &[(&str, &str)]) -> Config {
        let mut cfg = Config::default();
        for (key, entry) in [
            (
                "seat-a",
                ProviderEntry::anthropic_api("oauth://anthropic#a"),
            ),
            (
                "seat-b",
                ProviderEntry::anthropic_api("oauth://anthropic#b"),
            ),
            (
                "grok",
                ProviderEntry::openai_compat("https://api.x.ai/v1", "oauth://xai"),
            ),
            (
                "keyed",
                ProviderEntry::openai_compat("https://example.com/v1", "literal:k"),
            ),
            (
                "idle",
                ProviderEntry::openai_compat("https://example.com/v1", "oauth://codex"),
            ),
        ] {
            cfg.providers.insert(key.to_string(), entry);
        }
        cfg.pools.insert(
            "seats".to_string(),
            crate::config::PoolEntry::new(vec!["seat-a".into(), "seat-b".into()]),
        );
        for (nickname, provider) in [
            ("pooled", "seats"),
            ("one-seat", "seat-a"),
            ("grok-m", "grok"),
            ("keyed-m", "keyed"),
        ] {
            cfg.models
                .insert(nickname.to_string(), ModelEntry::new(provider, "upstream"));
        }
        for (name, target) in aliases {
            cfg.aliases.insert(
                (*name).to_string(),
                AliasValue::Single((*target).to_string()),
            );
        }
        cfg
    }

    #[test]
    fn referenced_by_aliases_agrees_with_the_startup_warning_for_every_login() {
        type Case = (
            &'static str,
            &'static [(&'static str, &'static str)],
            &'static [&'static str],
            &'static [&'static str],
        );
        // name, aliases, entries the startup warning lists, logins flagged
        let cases: [Case; 6] = [
            (
                "a pool member reached through an alias",
                &[("fast", "pooled")],
                &["seat-a", "seat-b"],
                &["anthropic"],
            ),
            (
                "a direct provider",
                &[("fast", "grok-m")],
                &["grok"],
                &["xai"],
            ),
            ("an unreferenced provider", &[], &[], &[]),
            ("a pool no alias reaches", &[("fast", "keyed-m")], &[], &[]),
            (
                "a provider that is both direct and a member",
                &[("fast", "one-seat"), ("wide", "pooled")],
                &["seat-a", "seat-b"],
                &["anthropic"],
            ),
            (
                "a pool member behind a nested alias",
                &[("outer", "inner"), ("inner", "pooled")],
                &["seat-a", "seat-b"],
                &["anthropic"],
            ),
        ];
        let probes = ["anthropic", "codex", "xai"].map(|id| (id, LocalProbe::Missing));

        for (name, aliases, listed, flagged) in cases {
            let cfg = config_with_a_pool_and_aliases(aliases);

            let state = compute_activation(&probes, &cfg);
            let warned = unresolved_alias_referenced_entries(&state, &cfg);

            let flagged_ids: Vec<&str> = state
                .iter()
                .filter(|(_, e)| e.referenced_by_aliases)
                .map(|(id, _)| id)
                .collect();
            let warned_ids: BTreeSet<&str> = warned
                .iter()
                .filter_map(|key| cfg.providers[*key].api_key_ref())
                .filter_map(oauth_id_from_api_key_ref)
                .collect();
            assert_eq!(warned, listed, "{name}: startup warning");
            assert_eq!(flagged_ids, flagged, "{name}: flag");
            assert_eq!(
                flagged_ids,
                warned_ids.into_iter().collect::<Vec<_>>(),
                "{name}: the flag and the startup warning disagree"
            );
        }
    }

    #[test]
    fn reason_codes_are_snake_case_discriminants() {
        assert_eq!(UnresolvedReason::OauthMissing.as_str(), "oauth_missing");
        assert_eq!(UnresolvedReason::OauthExpired.as_str(), "oauth_expired");
        assert_eq!(
            UnresolvedReason::OauthStoreUnavailable.as_str(),
            "oauth_store_unavailable"
        );
        assert_eq!(UnresolvedReason::NotCataloged.as_str(), "not_cataloged");
        assert_eq!(UnresolvedReason::Unknown.as_str(), "unknown");
        assert_eq!(UnresolvedReason::OauthMissing.to_string(), "oauth_missing");
    }
}
