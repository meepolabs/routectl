//! The provider a pool-backed model projects when none of its seats built.
//!
//! A `ResolvedModel` always carries one provider, but a pool whose every
//! member is a placeholder has none to offer. This stands in for it. Dispatch
//! walks the model's seats and refuses each placeholder before reading any
//! provider, so this is never dialed; every method answers the same local
//! `credential_unusable` refusal should a caller reach it anyway.

use std::sync::Arc;

use async_trait::async_trait;
use futures::stream::BoxStream;
use routectl_core::{
    ChatChunk, ChatRequest, ChatResponse, EligibilityReason, Error, ProbeOutcome, Provider, Result,
    TokenCount,
};
use serde_json::Value;

/// The `id()` of the inert provider.
const INERT_PROVIDER_ID: &str = "unusable-pool";

struct InertProvider {
    /// Whether a seat this stands in for is a stored login.
    stored_login: bool,
}

impl InertProvider {
    const fn unusable(&self) -> Error {
        Error::LocallyUnavailable {
            reason: EligibilityReason::CredentialUnusable,
            retry_after: None,
            stored_login: self.stored_login,
        }
    }
}

#[async_trait]
impl Provider for InertProvider {
    fn id(&self) -> &str {
        INERT_PROVIDER_ID
    }

    fn normalize_request(&self, _req: &ChatRequest) -> Result<Value> {
        Err(self.unusable())
    }

    fn normalize_response(&self, _raw: Value) -> Result<ChatResponse> {
        Err(self.unusable())
    }

    async fn complete(&self, _req: ChatRequest) -> Result<ChatResponse> {
        Err(self.unusable())
    }

    async fn stream(&self, _req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        Err(self.unusable())
    }

    async fn count_tokens(&self, _req: ChatRequest) -> Result<TokenCount> {
        Err(self.unusable())
    }

    async fn probe(&self) -> ProbeOutcome {
        ProbeOutcome::Skipped("no seat of the pool has a usable credential".into())
    }
}

/// A provider that refuses every call with a local `credential_unusable`.
/// `stored_login` is whether a seat it stands in for is a stored login.
pub(super) fn inert_provider(stored_login: bool) -> Arc<dyn Provider> {
    Arc::new(InertProvider { stored_login })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn every_dispatch_method_refuses_credential_unusable_without_a_wait() {
        for is_login in [true, false] {
            // Arrange
            let provider = inert_provider(is_login);
            let req = ChatRequest::default;

            // Act
            let refusals = [
                provider.complete(req()).await.unwrap_err(),
                provider.stream(req()).await.err().unwrap(),
                provider.count_tokens(req()).await.unwrap_err(),
                provider.normalize_request(&req()).unwrap_err(),
            ];

            // Assert
            for err in refusals {
                let Error::LocallyUnavailable {
                    reason: EligibilityReason::CredentialUnusable,
                    retry_after: None,
                    stored_login,
                } = err
                else {
                    panic!("{err:?}");
                };
                assert_eq!(stored_login, is_login);
            }
        }
    }
}
