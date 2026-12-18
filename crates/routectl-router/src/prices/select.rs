//! Provider selection: which table provider prices a config target.

use std::collections::BTreeSet;

use routectl_core::identity::is_exact_https_host_in;
use routectl_core::provider_kind::config as kind;

use super::format::ApiBase;
use super::{PriceTable, ProviderPrices};
use crate::config::Cloud;
use crate::field_verdict::loopback_target_suppresses_minting;

/// The table provider holding AWS Bedrock's prices, keyed by Bedrock's own
/// model ids (`openai.gpt-5.6-sol`, `us.anthropic.claude-opus-4-7`).
pub(super) const AWS_TABLE_PROVIDER: &str = "amazon-bedrock";

/// The table provider a kind falls back to when no `api_host` matches: the
/// vendor that kind always speaks to.
const FIRST_PARTY: &[(&str, &str)] = &[
    (kind::ANTHROPIC_API, "anthropic"),
    (kind::OPENAI_RESPONSES, "openai"),
    (kind::GEMINI, "google"),
    (kind::BEDROCK, AWS_TABLE_PROVIDER),
];

/// The table provider for a kind with no fixed vendor whose base URL is
/// exactly a vendor's own API host (https, no port): (kind, host, provider).
/// The table lists first-party providers without an `api_host`, so the
/// origin match alone never reaches them.
const FIRST_PARTY_HOSTS: &[(&str, &str, &str)] =
    &[(kind::OPENAI_COMPAT, "api.openai.com", "openai")];

/// The outcome of the origin match.
pub(super) enum HostMatch<'a> {
    One(&'a ProviderPrices),
    Ambiguous,
    None,
}

impl PriceTable {
    /// The table provider for a target of `kind` egressing to `base_url`, or
    /// `None` when selection is unknown.
    pub(super) fn select_provider(
        &self,
        kind: &str,
        base_url: Option<&str>,
    ) -> Option<&ProviderPrices> {
        if let Some(target) = base_url.and_then(remote_base) {
            match self.match_host(&target) {
                HostMatch::One(provider) => return Some(provider),
                HostMatch::Ambiguous => return None,
                HostMatch::None => {}
            }
        }
        first_party(kind, base_url).and_then(|id| self.provider(id))
    }

    /// The table provider for a target reached through `cloud`: that cloud's
    /// own, whatever the format and egress host, since the cloud bills every
    /// format under its own model ids.
    pub(super) fn select_cloud_provider(&self, cloud: &Cloud) -> Option<&ProviderPrices> {
        match cloud {
            Cloud::Aws { .. } => self.provider(AWS_TABLE_PROVIDER),
        }
    }

    /// The same-origin provider that best fits `target`, ranked by the
    /// longest common path prefix, then the count of path segments both
    /// share in any position. Ambiguous when the best candidates tie on
    /// both: which provider lists the upstream never breaks a tie, since
    /// same-host providers can bill one model under different regimes.
    pub(super) fn match_host(&self, target: &ApiBase) -> HostMatch<'_> {
        let mut best: Option<(PathFit, &ProviderPrices)> = None;
        let mut tied = false;
        for provider in &self.providers {
            let Some(api) = provider.api.as_ref().filter(|a| a.origin == target.origin) else {
                continue;
            };
            let fit = PathFit {
                prefix: common_prefix(&api.segments, &target.segments),
                shared: shared_segments(&api.segments, &target.segments),
            };
            match best {
                Some((top, _)) if fit < top => {}
                Some((top, _)) if fit == top => tied = true,
                _ => {
                    best = Some((fit, provider));
                    tied = false;
                }
            }
        }
        match best {
            Some(_) if tied => HostMatch::Ambiguous,
            Some((_, provider)) => HostMatch::One(provider),
            None => HostMatch::None,
        }
    }
}

/// The first-party table provider for `kind` on `base_url`, when the kind
/// always speaks to one vendor or the base URL is that vendor's own host.
fn first_party(kind: &str, base_url: Option<&str>) -> Option<&'static str> {
    let by_kind = FIRST_PARTY
        .iter()
        .find(|(k, _)| *k == kind)
        .map(|row| row.1);
    by_kind.or_else(|| {
        let base_url = base_url?;
        FIRST_PARTY_HOSTS
            .iter()
            .find(|(k, host, _)| *k == kind && is_exact_https_host_in(base_url, &[host]))
            .map(|row| row.2)
    })
}

/// How closely one same-origin provider's API path fits a target's, ordered
/// field by field.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct PathFit {
    prefix: usize,
    shared: usize,
}

/// The comparable form of a target base URL; `None` for a loopback or local
/// target, which never matches a table host.
fn remote_base(base_url: &str) -> Option<ApiBase> {
    // Shared with field-verdict minting on purpose: one notion of "local".
    if loopback_target_suppresses_minting(base_url) {
        return None;
    }
    ApiBase::parse(base_url)
}

fn common_prefix(a: &[String], b: &[String]) -> usize {
    a.iter().zip(b).take_while(|(x, y)| x == y).count()
}

/// How many distinct segments of `target` also appear anywhere in `api`.
fn shared_segments(api: &[String], target: &[String]) -> usize {
    let api: BTreeSet<&str> = api.iter().map(String::as_str).collect();
    let target: BTreeSet<&str> = target.iter().map(String::as_str).collect();
    api.intersection(&target).count()
}
