//! Provider trait. Every backend (openai-compat, anthropic-api, bedrock)
//! implements this. Reasoning normalization is mandatory: request ->
//! provider-shape, provider-shape -> response, chunks -> normalized chunks.

use async_trait::async_trait;
use futures::stream::BoxStream;
use serde::Serialize;
use serde_json::Value;

use crate::error::{Error, Result};
use crate::schema::{ChatChunk, ChatRequest, ChatResponse, TokenCount};
use crate::token_source::AuthRecovery;

/// Result of a `routectl doctor` reachability probe against a provider.
/// Every variant is a display-safe discriminant or an operator-facing
/// message; a payload never carries a token, path, or env value.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[non_exhaustive]
pub enum ProbeOutcome {
    /// The provider answered a minimal probe request successfully.
    Reachable,
    /// The upstream rejected the probe's credentials (typically a 401).
    AuthFailed(String),
    /// The upstream could not be reached (DNS, connect, or timeout).
    Unreachable(String),
    /// The endpoint completed a round trip but answered with a status the
    /// probe cannot read as a clean pass or a credential rejection (3xx,
    /// 404, 429, 5xx). The network path and TLS work, yet the endpoint's
    /// health is unproven -- a warning, not a pass and not a hard failure.
    IndeterminateHttp {
        /// The HTTP status the endpoint answered with.
        status: u16,
    },
    /// The provider has no free reachability probe. This is the default
    /// for any provider that does not override `Provider::probe`.
    UnsupportedFreeProbe,
    /// The probe was deliberately not run (e.g. no credentials configured).
    Skipped(String),
}

/// A translating backend: normalizes canonical requests to a provider's
/// wire format, runs the upstream call, and normalizes the response back
/// to canonical shape. Implemented by every backend (openai-compat,
/// anthropic-api, bedrock).
#[async_trait]
pub trait Provider: Send + Sync {
    /// Stable provider id, e.g. "openai-compat:deepseek". Used in errors
    /// and the internal served-provider stamp.
    fn id(&self) -> &str;

    /// Map a routectl-shape request to the provider's wire format.
    /// This is where reasoning config is translated, unsupported params are
    /// stripped, and `provider_extras` are merged.
    fn normalize_request(&self, req: &ChatRequest) -> Result<Value>;

    /// Map a provider response (raw JSON) back to routectl shape.
    /// `reasoning_content` / `<think>` / `thinking` blocks all become
    /// `reasoning_details` entries with provider-tagged `format`.
    fn normalize_response(&self, raw: Value) -> Result<ChatResponse>;

    /// One-shot completion. Implementations call upstream HTTP, then run
    /// `normalize_response` on the raw body.
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse>;

    /// Streaming completion. Each yielded chunk is already normalized.
    async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>>;

    /// Probe call returning the token count for a request without
    /// invoking model inference. claude-code uses this for context-budget
    /// display.
    ///
    /// Default impl returns `Error::NotImplemented` so a provider with no
    /// token-count endpoint needs no override. The router treats that as a
    /// CAPABILITY signal rather than a health failure: it advances past
    /// the seat to the next one in the chain that can count, without
    /// debiting the seat's circuit breaker, and only reports a 501 once no
    /// seat served a count. Overriders today are Anthropic's
    /// `AnthropicApiProvider` (`POST /v1/messages/count_tokens`) and
    /// `BedrockProvider` (`POST /model/{modelId}/count-tokens`).
    ///
    /// Wire reference (Anthropic):
    /// <https://docs.anthropic.com/en/api/messages-count-tokens>
    async fn count_tokens(&self, _req: ChatRequest) -> Result<TokenCount> {
        Err(Error::NotImplemented(
            self.id().to_string(),
            "count_tokens".into(),
        ))
    }

    /// Notify the provider that a token it minted just got rejected by
    /// the upstream (typically a 401). Refreshable-auth providers
    /// (anthropic-api, openai-responses, openai-compat and gemini)
    /// delegate to their `TokenSource::on_auth_failure`, which forces a
    /// refresh for an `oauth://` ref and is a no-op for a static one;
    /// providers with no token source (Bedrock SigV4) keep the default
    /// no-op since they have no rotation path. The router
    /// calls this before it retries the same provider.
    /// [`AuthRecovery::Renewed`] allows that retry with whatever credential
    /// the provider resolves then, which for a static key or no token source
    /// is the same one; [`AuthRecovery::NotRenewable`] asks for none. A
    /// non-`Ok` return surfaces directly to the caller (the OAuth identity is
    /// dead until re-login -- walking the fallback chain would mask that).
    async fn on_auth_failure(&self) -> Result<AuthRecovery> {
        Ok(AuthRecovery::Renewed)
    }

    /// Notify the provider that the upstream named its credential invalid.
    /// Providers with a token source delegate to
    /// [`crate::TokenSource::on_credential_rejected`]. The router retries
    /// on [`AuthRecovery::Renewed`], settles the upstream's own
    /// rejection on [`AuthRecovery::NotRenewable`], and treats an error as
    /// one from [`Self::on_auth_failure`], which the default calls.
    async fn on_credential_rejected(&self) -> Result<AuthRecovery> {
        self.on_auth_failure().await
    }

    /// Cheap reachability check for `routectl doctor`. Returns a display-safe
    /// [`ProbeOutcome`]; the default reports `UnsupportedFreeProbe` so a
    /// provider without a free probe path needs no override. Overriders take
    /// only `&self`: credential presence is the CLI orchestration layer's
    /// concern, not the probe's.
    async fn probe(&self) -> ProbeOutcome {
        ProbeOutcome::UnsupportedFreeProbe
    }

    /// The reasoning-replay validator family this backend's lane accepts on
    /// replay. The router's learned/repair layer keys per `(artifact scheme,
    /// target lane)` on it and strips artifacts the lane's validator would
    /// reject. Defaults to [`ReplayScheme::Gray`] -- an unestablished lane,
    /// for which no proven carry/strip rule and no learned negative can form
    /// -- so a backend with no replay validator opts out by inheriting it.
    ///
    /// [`ReplayScheme::Gray`]: crate::ReplayScheme::Gray
    fn replay_lane(&self) -> crate::ReplayScheme {
        crate::ReplayScheme::Gray
    }
}
