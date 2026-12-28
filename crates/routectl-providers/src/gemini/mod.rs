//! Native Google Gemini egress provider.
//!
//! Sends requests to `POST {base_url}/models/{model}:generateContent`
//! (non-streaming) or `:streamGenerateContent?alt=sse` (streaming) using
//! the Gemini REST API (v1beta). Authentication is via the
//! `x-goog-api-key` header.
//!
//! Wire reference: <https://ai.google.dev/api/generate-content>

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use eventsource_stream::Eventsource;
use futures::stream::{BoxStream, StreamExt};
use reqwest::Client;
use serde_json::Value;

use routectl_core::identity::antigravity::antigravity_user_agent;
use routectl_core::{
    AuthRecovery, ChatChunk, ChatRequest, ChatResponse, CloudProjectCache, Error, Provider,
    ReplyDefect, ReplyReadFailure, RequestObservation, Result, StaticToken, TokenSource,
    debug_upstream_error_body, sanitize_for_log, trace_outgoing_body, trace_upstream_success_body,
    upstream_message_or_excerpt,
};

use crate::stream_completion::StreamCompletion;
use crate::upstream_error::{CarriedBody, UpstreamErrorRead};

pub(crate) mod auth;
pub(crate) mod cloudcode;
pub(crate) mod request;
pub(crate) mod response;
pub(crate) mod schema;
pub(crate) mod sse;
pub(crate) mod types;

pub use cloudcode::{DAILY_BASE_URL, GeminiAuthMode, PROD_BASE_URL, deprecated_alias_replacement};

/// True when `base_url`'s host is EXACTLY the host of [`PROD_BASE_URL`]
/// (case-insensitive), independent of scheme, port, path, query, fragment,
/// or `user:pass@` credentials -- i.e. the entry egresses to the production
/// Cloud Code host rather than the daily host or an enterprise mirror.
///
/// Exported so router-side surfaces can ask the question without copying a
/// host literal: [`PROD_BASE_URL`] and [`DAILY_BASE_URL`] stay the single
/// source of the host strings, and the expected host is derived from
/// [`PROD_BASE_URL`] here rather than restated.
///
/// A precise host match, NOT a substring / suffix test: a `contains` check
/// would also match a sibling-domain takeover (`<prod-host>.evil.example`),
/// the host embedded in a path (`https://proxy.example/<prod-host>`), or a
/// credentials-suffix smuggle (`https://<prod-host>@evil.example`).
///
/// Parses with the same URL parser the request path uses and compares
/// `host_str()` case-insensitively, which closes the resolver-divergence
/// class BY CONSTRUCTION: a hand-rolled authority split disagrees with the
/// WHATWG URL rules (e.g. under a special scheme a backslash is a path
/// separator), so an authority like `https://evil.example\@<prod-host>/`
/// egresses to `evil.example` while a naive `@`-split would read it as the
/// production host. Invalid URLs and URLs with no host return `false`.
pub fn is_prod_host(base_url: &str) -> bool {
    let expected = reqwest::Url::parse(PROD_BASE_URL)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string));
    match (reqwest::Url::parse(base_url), expected) {
        (Ok(url), Some(expected)) => url
            .host_str()
            .is_some_and(|host| host.eq_ignore_ascii_case(&expected)),
        _ => false,
    }
}

/// Format tag stamped on every reasoning_details entry emitted by the
/// Gemini provider. A downstream ingress echoing reasoning back must see
/// the same tag across the non-streaming + streaming paths so the
/// request translator can recognize Gemini-origin reasoning (which
/// carries a `thought_signature`) and replay it as thought parts.
pub(crate) const GEMINI_FORMAT: &str = "gemini-v1";

pub(crate) const PROVIDER_KIND: &str = routectl_core::provider_kind::trace::GEMINI;
const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";

/// Resolved configuration for one Gemini provider entry.
#[derive(Clone)]
pub struct GeminiConfig {
    /// Stable id used in errors and on `routectl_provider` response fields.
    /// Format: `gemini:<table-key>`.
    pub id: String,
    /// API key source. Resolved per request via `auth.token().await`.
    pub auth: Arc<dyn TokenSource>,
    /// Gemini API base URL. Default: `https://generativelanguage.googleapis.com/v1beta`.
    pub base_url: String,
    /// Provider-level extra HTTP headers.
    pub header_extras: Vec<(String, String)>,
    /// Override the outbound User-Agent.
    pub user_agent: Option<String>,
    /// Selects the wire dialect: public REST (`ApiKey`) or Cloud Code.
    pub mode: GeminiAuthMode,
    /// Project-id cache for the Cloud Code path. `None` in `ApiKey` mode.
    pub project_cache: Option<Arc<dyn CloudProjectCache>>,
    /// Operator-supplied Cloud Code project id (BARE, no `projects/`
    /// prefix). When set, it is preferred over the cache and over
    /// discovery, and written through to the cache on use. `None` leaves
    /// discovery as the only source.
    pub cloud_project_id: Option<String>,
    /// Poll interval between `onboardUser` attempts.
    pub onboard_poll_interval: Duration,
}

impl std::fmt::Debug for GeminiConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeminiConfig")
            .field("id", &self.id)
            .field("auth", &"[REDACTED]")
            .field("base_url", &self.base_url)
            .field("header_extras_len", &self.header_extras.len())
            .field("user_agent", &self.user_agent)
            .field("mode", &self.mode)
            .field("project_cache", &self.project_cache.is_some())
            .field("cloud_project_id", &self.cloud_project_id)
            .field("onboard_poll_interval", &self.onboard_poll_interval)
            .finish()
    }
}

/// Default poll interval between `onboardUser` attempts.
const ONBOARD_POLL_INTERVAL: Duration = Duration::from_secs(2);

impl GeminiConfig {
    /// Construct with a static API key string.
    pub fn new(id: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self::new_with_auth(id, Arc::new(StaticToken::new(api_key)))
    }

    /// Construct with a custom `TokenSource`. Defaults to `ApiKey` mode;
    /// the Cloud Code fields are populated with inert defaults so callers
    /// (and the router factory) need not name them.
    pub fn new_with_auth(id: impl Into<String>, auth: Arc<dyn TokenSource>) -> Self {
        Self {
            id: id.into(),
            auth,
            base_url: DEFAULT_BASE_URL.to_string(),
            header_extras: Vec::new(),
            user_agent: None,
            mode: GeminiAuthMode::ApiKey,
            project_cache: None,
            cloud_project_id: None,
            onboard_poll_interval: ONBOARD_POLL_INTERVAL,
        }
    }

    /// Construct a Cloud Code ("antigravity") egress: bearer-token auth
    /// against the daily Cloud Code host ([`DAILY_BASE_URL`]), project id
    /// resolved lazily through `project_cache`. ONE `base_url` carries every
    /// Cloud Code call -- generate, `loadCodeAssist`, and `onboardUser` --
    /// so pinning it (to [`PROD_BASE_URL`] or an enterprise mirror) moves
    /// the whole lane, never a subset of it.
    pub fn new_cloud_code(
        id: impl Into<String>,
        auth: Arc<dyn TokenSource>,
        project_cache: Arc<dyn CloudProjectCache>,
    ) -> Self {
        Self {
            id: id.into(),
            auth,
            base_url: cloudcode::DAILY_BASE_URL.to_string(),
            header_extras: Vec::new(),
            user_agent: Some(antigravity_user_agent().to_string()),
            mode: GeminiAuthMode::CloudCode,
            project_cache: Some(project_cache),
            cloud_project_id: None,
            onboard_poll_interval: ONBOARD_POLL_INTERVAL,
        }
    }
}

/// Gemini egress provider.
pub struct GeminiProvider {
    cfg: GeminiConfig,
    client: Client,
    /// Serializes cold Cloud Code project resolution so a herd of
    /// concurrent cold-start requests runs onboarding once, not N times.
    /// Runtime-only state: it is NOT on the `Clone` `GeminiConfig`.
    resolve_lock: tokio::sync::Mutex<()>,
    /// One-way latch: set once the host rejects
    /// `cfg.cloud_project_id` as not applying to this seat, after which
    /// the configured id is ignored and every request resolves through
    /// discovery. Runtime-only state, like `resolve_lock` -- a restart
    /// re-trusts the configured id, which is what an operator who fixed
    /// the entry expects.
    configured_rejected: std::sync::atomic::AtomicBool,
}

impl GeminiProvider {
    /// Build a provider from its configuration.
    pub fn new(cfg: GeminiConfig) -> Self {
        // `x-goog-api-key` (direct) and the Cloud Code `Authorization:
        // Bearer` (OAuth) are not both covered by reqwest's default
        // cross-host strip list, so a followed 3xx from the configured
        // host could carry either credential to an unintended host. A
        // redirect on this lane is an upstream fault to surface, not to
        // chase.
        let client =
            crate::http_client::build_no_redirect(cfg.user_agent.as_deref(), &cfg.base_url)
                .expect("reqwest no-redirect client build failed (TLS init?); fatal at startup");
        Self {
            cfg,
            client,
            resolve_lock: tokio::sync::Mutex::new(()),
            configured_rejected: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn generate_url(&self, model: &str) -> String {
        let base = self.cfg.base_url.trim_end_matches('/');
        format!("{base}/models/{model}:generateContent")
    }

    fn stream_url(&self, model: &str) -> String {
        let base = self.cfg.base_url.trim_end_matches('/');
        format!("{base}/models/{model}:streamGenerateContent?alt=sse")
    }

    /// Cloud Code generate URL: a fixed `v1internal` path (the model lives
    /// in the request envelope, not the URL).
    fn cloudcode_generate_url(&self) -> String {
        let base = self.cfg.base_url.trim_end_matches('/');
        format!("{base}{}", cloudcode::GENERATE_PATH)
    }

    fn cloudcode_stream_url(&self) -> String {
        let base = self.cfg.base_url.trim_end_matches('/');
        format!("{base}{}", cloudcode::STREAM_PATH)
    }

    /// Resolve the Cloud Code project id. An operator-configured
    /// `cfg.cloud_project_id` wins outright (until the host rejects it and
    /// latches `configured_rejected`), writing through to the cache so the
    /// value survives as the seat's persisted id. Otherwise the cache
    /// decides: the warm path reads it with NO lock held, and on a miss the
    /// code takes `resolve_lock` and re-checks the cache under the lock (the
    /// double-check is load-bearing: without it a post-invalidation herd
    /// would each re-run onboarding); only if still unresolved does it run
    /// the onboarding HTTP once and seed the cache. The lock never wraps the
    /// warm path and never covers anything but the cold resolve.
    async fn cloud_project_id(&self, token: &str) -> Result<String> {
        let cache = self.cfg.project_cache.as_ref().ok_or_else(|| {
            Error::Internal(format!(
                "gemini provider `{}`: cloud_code mode without project_cache",
                self.cfg.id
            ))
        })?;
        // Deliberately unsynchronized against the latch: a rejection landing
        // between this check and the return costs a bounded tail on the
        // rejected id (a straggler may even re-persist it until the next
        // project-verdict clears it), which the latch then excludes forever.
        // Locking the configured path to close that window would put a mutex
        // on every warm request to save one failure per process.
        if let Some(configured) = self.configured_project_id() {
            // Compare before put: `OAuthStoreProjectCache::put` is a disk
            // write, and the steady state is "already equal".
            if cache.get().await.as_deref() != Some(configured)
                && let Err(e) = cache.put(configured.to_string()).await
            {
                tracing::warn!(
                    provider = %self.cfg.id,
                    error = ?e,
                    "gemini: persisting the configured cloud project id failed; serving the request with it anyway"
                );
            }
            return Ok(configured.to_string());
        }
        if let Some(p) = cache.get().await {
            return Ok(p);
        }
        let _guard = self.resolve_lock.lock().await;
        if let Some(p) = cache.get().await {
            return Ok(p);
        }
        let p = cloudcode::resolve_project_id(
            &self.client,
            token,
            &self.cfg.base_url,
            self.cfg.onboard_poll_interval,
            &self.cfg.id,
        )
        .await?;
        cache.put(p.clone()).await?;
        Ok(p)
    }

    /// The operator-configured project id, unless the host has already
    /// rejected it for this seat.
    fn configured_project_id(&self) -> Option<&str> {
        if self
            .configured_rejected
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return None;
        }
        self.cfg.cloud_project_id.as_deref()
    }

    /// Handle a `>= 400` Cloud Code rejection of `project`: latch the
    /// configured id off when the host rejected exactly that value, and
    /// invalidate the cached id so the next request rediscovers. The
    /// rejected request still returns its own error -- there is no
    /// in-request retry.
    async fn handle_project_rejection(&self, err: &Error, project: &str) {
        if !cloudcode::is_project_mismatch(err) {
            return;
        }
        if self.cfg.cloud_project_id.as_deref() == Some(project)
            && !self
                .configured_rejected
                .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            tracing::warn!(
                provider = %self.cfg.id,
                cloud_project_id = project,
                "gemini: upstream rejected the configured cloud project id; falling back to rediscovery"
            );
        }
        if let Some(cache) = self.cfg.project_cache.as_ref()
            && let Err(e) = cache.clear_if_matches(project).await
        {
            tracing::warn!(provider = %self.cfg.id, error = ?e, "gemini: cloud project cache clear failed");
        }
    }

    fn build_headers(
        &self,
        rb: reqwest::RequestBuilder,
        req: &ChatRequest,
        key: &str,
    ) -> Result<reqwest::RequestBuilder> {
        let mut rb = auth::apply(rb, key)?;

        let source = crate::http_client::effective_header_extras(
            &self.cfg.header_extras,
            req.routectl_internal.header_extras.as_ref(),
        );
        let mut header_map = reqwest::header::HeaderMap::new();
        crate::http_client::apply_header_extras(&mut header_map, &source, &self.cfg.id, &[]);
        if !header_map.is_empty() {
            rb = rb.headers(header_map);
        }
        Ok(rb)
    }
}

#[async_trait]
impl Provider for GeminiProvider {
    fn id(&self) -> &str {
        &self.cfg.id
    }

    fn normalize_request(&self, req: &ChatRequest) -> Result<Value> {
        request::provider_body(&self.cfg.id, req)
    }

    fn normalize_response(&self, raw: Value) -> Result<ChatResponse> {
        let typed: types::GenerateContentResponse = routectl_core::read_reply(&raw)
            .map_err(|defect| Error::normalize_response(&self.cfg.id, defect))?;
        response::translate(&self.cfg.id, typed)
    }

    #[tracing::instrument(skip_all, fields(provider = %self.cfg.id, model = %sanitize_for_log(&req.model)))]
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        match self.cfg.mode {
            GeminiAuthMode::ApiKey => self.complete_api_key(req).await,
            GeminiAuthMode::CloudCode => self.complete_cloud_code(req).await,
        }
    }

    #[tracing::instrument(skip_all, fields(provider = %self.cfg.id, model = %sanitize_for_log(&req.model)))]
    async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        match self.cfg.mode {
            GeminiAuthMode::ApiKey => self.stream_api_key(req).await,
            GeminiAuthMode::CloudCode => self.stream_cloud_code(req).await,
        }
    }

    async fn on_auth_failure(&self) -> Result<()> {
        self.cfg.auth.on_auth_failure().await
    }

    async fn on_credential_rejected(&self) -> Result<AuthRecovery> {
        self.cfg.auth.on_credential_rejected().await
    }
}

impl GeminiProvider {
    /// Read a non-streaming success body under the shared response-body cap
    /// and decode it to JSON. A cap trip on a 2xx is an unreadable success
    /// response -- an invalid upstream protocol result -- so it maps to a
    /// 502-class `Error::upstream` (classifies as a ServerError: debits the
    /// breaker, retries/fallbacks like any other upstream protocol failure).
    /// The caller runs the upstream header trace BEFORE this consumes `resp`.
    async fn read_success_json(
        &self,
        resp: reqwest::Response,
        status: u16,
        slot: Option<&RequestObservation>,
    ) -> Result<Value> {
        let content_length = resp.content_length();
        let (body_bytes, hit_cap) =
            crate::http_client::read_body_capped(resp, crate::http_client::MAX_RESPONSE_BODY_BYTES)
                .await
                .map_err(|e| {
                    crate::reply_read::note(slot, ReplyReadFailure::Interrupted);
                    Error::upstream_cut(&self.cfg.id, e.to_string())
                })?;
        if hit_cap {
            crate::http_client::warn_body_cap(
                &self.cfg.id,
                status,
                content_length,
                "complete_success_body",
            );
            return Err(Error::upstream(
                &self.cfg.id,
                502,
                crate::http_client::body_cap_exceeded_message(),
            ));
        }
        serde_json::from_slice(&body_bytes).map_err(|e| {
            crate::reply_read::note(slot, ReplyReadFailure::Unreadable);
            let defect = ReplyDefect::in_json::<Value>(&body_bytes, &e);
            Error::upstream_rejected(&self.cfg.id, e.to_string(), defect)
        })
    }

    /// Read a `>= 400` error body through the shared upstream-error read and
    /// map it to the client-facing error, preserving the original upstream
    /// status and reset hint. The caller runs the upstream header trace
    /// BEFORE this consumes `resp` where that path traces on the error
    /// branch.
    async fn map_error_response(&self, req: &ChatRequest, resp: reqwest::Response) -> Error {
        let read = UpstreamErrorRead::read(&self.cfg.id, resp)
            .await
            .caller_logs_rate_limit(req.routectl_internal.caller_logs_rate_limit);
        map_gemini_upstream_error(&self.cfg.id, read)
    }

    async fn complete_api_key(&self, req: ChatRequest) -> Result<ChatResponse> {
        let body = self.normalize_request(&req)?;
        trace_outgoing_body(PROVIDER_KIND, &self.cfg.id, &body);
        routectl_core::trace_structural_summary("outgoing", PROVIDER_KIND, &self.cfg.id, &body);

        let key = self.cfg.auth.token().await?;
        let url = self.generate_url(&req.model);
        let rb = self.build_headers(self.client.post(&url), &req, &key)?;
        let body_bytes = crate::wire_declare::serialize_and_deposit(&req, &body)
            .map_err(|e| crate::http_client::local_build_error(&self.cfg.id, e))?;
        let request = rb
            .header("content-type", "application/json")
            .body(body_bytes)
            .build()
            .map_err(|e| crate::http_client::local_build_error(&self.cfg.id, e))?;

        crate::header_trace::outgoing(PROVIDER_KIND, &self.cfg.id, request.headers());
        let resp = self.client.execute(request).await.map_err(|e| {
            crate::http_client::send_error(&self.cfg.id, Some(&self.cfg.base_url), &e)
        })?;

        let status = resp.status().as_u16();
        crate::header_trace::upstream(PROVIDER_KIND, &self.cfg.id, resp.headers());

        if (300..400).contains(&status) {
            return Err(crate::http_client::redirect_not_followed_error(
                &self.cfg.id,
            ));
        }
        if status >= 400 {
            return Err(self.map_error_response(&req, resp).await);
        }

        let slot = req.routectl_internal.observation.as_ref();
        let raw_body: Value = self.read_success_json(resp, status, slot).await?;

        trace_upstream_success_body(PROVIDER_KIND, &self.cfg.id, &raw_body);

        let mut chat_resp = self.normalize_response(raw_body)?;
        chat_resp.routectl_provider = Some(self.cfg.id.clone());
        Ok(chat_resp)
    }

    async fn complete_cloud_code(&self, req: ChatRequest) -> Result<ChatResponse> {
        let inner = self.normalize_request(&req)?;
        // Resolve credential + project id BEFORE tracing the wrapped body
        // so the trace reflects exactly what hits the wire (envelope with
        // the resolved project, never the raw inner body).
        let token = self.cfg.auth.token().await?;
        let project = self.cloud_project_id(&token).await?;
        let body = cloudcode::wrap_envelope(inner, &project, &req.model);
        trace_outgoing_body(PROVIDER_KIND, &self.cfg.id, &body);
        routectl_core::trace_structural_summary("outgoing", PROVIDER_KIND, &self.cfg.id, &body);

        let url = self.cloudcode_generate_url();
        // Cloud Code whitelists Content-Type / User-Agent / Authorization
        // only -- header_extras must NOT flow on this path. The short UA is
        // applied to the shared client at build time.
        let rb = auth::apply_bearer(self.client.post(&url), &token)?;
        let body_bytes = crate::wire_declare::serialize_and_deposit(&req, &body)
            .map_err(|e| crate::http_client::local_build_error(&self.cfg.id, e))?;
        let request = rb
            .header("content-type", "application/json")
            .body(body_bytes)
            .build()
            .map_err(|e| crate::http_client::local_build_error(&self.cfg.id, e))?;

        crate::header_trace::outgoing(PROVIDER_KIND, &self.cfg.id, request.headers());
        let resp = self.client.execute(request).await.map_err(|e| {
            crate::http_client::send_error(&self.cfg.id, Some(&self.cfg.base_url), &e)
        })?;

        let status = resp.status().as_u16();
        crate::header_trace::upstream(PROVIDER_KIND, &self.cfg.id, resp.headers());

        if (300..400).contains(&status) {
            return Err(crate::http_client::redirect_not_followed_error(
                &self.cfg.id,
            ));
        }
        if status >= 400 {
            let err = cloudcode::annotate_host_rejection(
                self.map_error_response(&req, resp).await,
                &cloudcode::host_label(&self.cfg.base_url),
            );
            self.handle_project_rejection(&err, &project).await;
            return Err(err);
        }

        let slot = req.routectl_internal.observation.as_ref();
        let raw_body: Value = self.read_success_json(resp, status, slot).await?;

        trace_upstream_success_body(PROVIDER_KIND, &self.cfg.id, &raw_body);

        // Cloud Code nests the real response under `response`; peel it off
        // so the shared translator sees the public-surface shape.
        let mut chat_resp = self.normalize_response(cloudcode::unwrap_response(raw_body))?;
        chat_resp.routectl_provider = Some(self.cfg.id.clone());
        Ok(chat_resp)
    }

    async fn stream_api_key(
        &self,
        req: ChatRequest,
    ) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        let body = self.normalize_request(&req)?;
        trace_outgoing_body(PROVIDER_KIND, &self.cfg.id, &body);
        routectl_core::trace_structural_summary("outgoing", PROVIDER_KIND, &self.cfg.id, &body);

        let key = self.cfg.auth.token().await?;
        let url = self.stream_url(&req.model);
        let rb = self.build_headers(self.client.post(&url), &req, &key)?;
        let body_bytes = crate::wire_declare::serialize_and_deposit(&req, &body)
            .map_err(|e| crate::http_client::local_build_error(&self.cfg.id, e))?;
        let request = rb
            .header("content-type", "application/json")
            .header("accept", "text/event-stream")
            .body(body_bytes)
            .build()
            .map_err(|e| crate::http_client::local_build_error(&self.cfg.id, e))?;

        crate::header_trace::outgoing(PROVIDER_KIND, &self.cfg.id, request.headers());
        let resp = self.client.execute(request).await.map_err(|e| {
            crate::http_client::send_error(&self.cfg.id, Some(&self.cfg.base_url), &e)
        })?;

        let status = resp.status().as_u16();
        if (300..400).contains(&status) {
            return Err(crate::http_client::redirect_not_followed_error(
                &self.cfg.id,
            ));
        }
        if status >= 400 {
            return Err(self.map_error_response(&req, resp).await);
        }

        crate::header_trace::upstream(PROVIDER_KIND, &self.cfg.id, resp.headers());
        Ok(self.drain_stream(&req, resp, false))
    }

    async fn stream_cloud_code(
        &self,
        req: ChatRequest,
    ) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        let inner = self.normalize_request(&req)?;
        let token = self.cfg.auth.token().await?;
        let project = self.cloud_project_id(&token).await?;
        let body = cloudcode::wrap_envelope(inner, &project, &req.model);
        trace_outgoing_body(PROVIDER_KIND, &self.cfg.id, &body);
        routectl_core::trace_structural_summary("outgoing", PROVIDER_KIND, &self.cfg.id, &body);

        let url = self.cloudcode_stream_url();
        let rb = auth::apply_bearer(self.client.post(&url), &token)?;
        let body_bytes = crate::wire_declare::serialize_and_deposit(&req, &body)
            .map_err(|e| crate::http_client::local_build_error(&self.cfg.id, e))?;
        let request = rb
            .header("content-type", "application/json")
            .header("accept", "text/event-stream")
            .body(body_bytes)
            .build()
            .map_err(|e| crate::http_client::local_build_error(&self.cfg.id, e))?;

        crate::header_trace::outgoing(PROVIDER_KIND, &self.cfg.id, request.headers());
        let resp = self.client.execute(request).await.map_err(|e| {
            crate::http_client::send_error(&self.cfg.id, Some(&self.cfg.base_url), &e)
        })?;

        let status = resp.status().as_u16();
        if (300..400).contains(&status) {
            return Err(crate::http_client::redirect_not_followed_error(
                &self.cfg.id,
            ));
        }
        if status >= 400 {
            let err = cloudcode::annotate_host_rejection(
                self.map_error_response(&req, resp).await,
                &cloudcode::host_label(&self.cfg.base_url),
            );
            self.handle_project_rejection(&err, &project).await;
            return Err(err);
        }

        crate::header_trace::upstream(PROVIDER_KIND, &self.cfg.id, resp.headers());
        Ok(self.drain_stream(&req, resp, true))
    }

    /// Drain an SSE response into canonical chunks via the shared Gemini
    /// state machine. When `unwrap_cloud_code` is set, each event's data is
    /// peeled out of its `{"response": ...}` envelope before parsing.
    fn drain_stream(
        &self,
        req: &ChatRequest,
        resp: reqwest::Response,
        unwrap_cloud_code: bool,
    ) -> BoxStream<'static, Result<ChatChunk>> {
        let provider_id = self.cfg.id.clone();
        let observation = req.routectl_internal.observation.clone();
        let byte_stream = resp.bytes_stream();
        let event_stream = byte_stream.eventsource();

        let stream = async_stream::stream! {
            let mut state = sse::GeminiStreamState::default();
            let mut completion = StreamCompletion::new(PROVIDER_KIND, sse::is_terminal_event)
                .with_observation(observation.clone());
            futures::pin_mut!(event_stream);
            while let Some(result) = event_stream.next().await {
                match result {
                    Err(e) => {
                        crate::reply_read::note_event_error(observation.as_ref(), &e);
                        yield Err(crate::reply_read::event_stream_error(e.to_string(), &e));
                        return;
                    }
                    Ok(event) => {
                        // TRANSLATION-DROP: structural -- an empty SSE keepalive frame carries no payload; this is response-side stream draining, not request translation
                        if event.data.is_empty() {
                            continue;
                        }
                        let data = if unwrap_cloud_code {
                            cloudcode::unwrap_sse_data(&event.data)
                        } else {
                            event.data.clone()
                        };
                        let parsed = match sse::parse_data_line(&provider_id, &data) {
                            Ok(p) => p,
                            Err(e) => {
                                // An `Upstream` error here is one the provider sent.
                                if !matches!(e, Error::Upstream { .. }) {
                                    crate::reply_read::note(
                                        observation.as_ref(),
                                        ReplyReadFailure::Unreadable,
                                    );
                                }
                                yield Err(e);
                                return;
                            }
                        };
                        completion.observe(&parsed);
                        match state.parse_event(&provider_id, parsed) {
                            Err(e) => {
                                yield Err(e);
                                return;
                            }
                            Ok(chunks) => {
                                for c in chunks {
                                    yield Ok(c);
                                }
                            }
                        }
                    }
                }
            }
            if let Err(e) = completion.end_of_stream(&provider_id) {
                state.on_eos(&provider_id);
                yield Err(e);
            }
        };

        routectl_core::wrap_stream_with_summary(
            stream,
            "upstream",
            PROVIDER_KIND,
            self.cfg.id.clone(),
        )
    }
}

/// Map a Gemini `>= 400` upstream response to the client-facing error.
///
/// When the body was truncated at the shared response-body cap it is
/// untrustworthy: the client-facing message AND the upstream-failure WARN
/// excerpt both collapse to the fixed cap-exceeded text (never echoing
/// truncated bytes), while the classifier enum tokens (`error.status` /
/// `error.code`) still lift when the prefix happens to parse.
fn map_gemini_upstream_error(provider_id: &str, read: UpstreamErrorRead) -> Error {
    let status = read.status();
    debug_upstream_error_body(PROVIDER_KIND, provider_id, status, read.text());
    let tokens = read.parsed().map_or((None, None), |p| {
        crate::upstream_error::lift_nested_status_tokens(p.value())
    });
    let msg = upstream_message_or_excerpt(read.text(), read.parsed());
    let cap_message = read
        .hit_cap()
        .then(crate::http_client::body_cap_exceeded_message);
    let log_text = cap_message.unwrap_or_else(|| read.upstream_log_text());
    crate::upstream_log::warn_upstream_failure(
        provider_id,
        status,
        None,
        &log_text,
        "gemini",
        read.is_rate_limit_logged_by_caller(),
    );
    let carried = if read.hit_cap() {
        CarriedBody::Replacement(crate::http_client::body_cap_exceeded_message())
    } else if read.is_native_envelope() || msg == read.text() {
        CarriedBody::Original
    } else {
        CarriedBody::Replacement(msg)
    };
    let retry_after = read.retry_after();
    read.into_error_with_tokens(provider_id, carried, retry_after, tokens)
}

#[cfg(test)]
mod host_tests {
    use super::*;

    #[test]
    fn is_prod_host_matches_only_the_exact_production_host() {
        // Exact host, with and without a path / port, and any case, matches.
        assert!(is_prod_host(PROD_BASE_URL));
        assert!(is_prod_host(
            "https://cloudcode-pa.googleapis.com/v1internal:generateContent"
        ));
        assert!(is_prod_host("https://cloudcode-pa.googleapis.com:443/v1"));
        assert!(is_prod_host("https://CloudCode-PA.GoogleAPIs.Com"));
        // A credentials prefix on the authority is stripped by the parser
        // before the host check, so it cannot smuggle a different real host.
        assert!(is_prod_host(
            "https://user:pass@cloudcode-pa.googleapis.com"
        ));

        // The daily default is NOT the production host -- the whole point of
        // the predicate is telling these two apart.
        assert!(!is_prod_host(DAILY_BASE_URL));
        // Sibling-domain takeover, host-in-path, and a credentials-suffix
        // smuggle must NOT match.
        assert!(!is_prod_host(
            "https://cloudcode-pa.googleapis.com.evil.example"
        ));
        assert!(!is_prod_host(
            "https://proxy.example/cloudcode-pa.googleapis.com"
        ));
        assert!(!is_prod_host(
            "https://cloudcode-pa.googleapis.com@evil.example"
        ));
        assert!(!is_prod_host("https://googleapis.com"));
        assert!(!is_prod_host("not a url"));
    }

    #[test]
    fn is_prod_host_backslash_authority_matches_the_parsers_egress_host() {
        // NEGATIVE CONTROL against a hand-rolled authority split. Under a
        // special scheme the WHATWG URL parser treats a backslash as a path
        // separator, so this authority egresses to `evil.example`; a naive
        // split on the last `@` would read it as the production host and
        // grant it production treatment.
        assert_eq!(
            reqwest::Url::parse("https://evil.example\\@cloudcode-pa.googleapis.com/")
                .unwrap()
                .host_str(),
            Some("evil.example"),
            "parser egress host is evil.example, not the production host"
        );
        assert!(!is_prod_host(
            "https://evil.example\\@cloudcode-pa.googleapis.com/"
        ));
    }

    #[test]
    fn cloud_code_constructor_defaults_to_the_daily_host() {
        let auth: Arc<dyn TokenSource> = Arc::new(StaticToken::new("ya29.test"));
        let cache: Arc<dyn CloudProjectCache> =
            Arc::new(routectl_core::InMemoryProjectCache::new());
        let cfg = GeminiConfig::new_cloud_code("gemini:test", auth, cache);
        assert_eq!(cfg.base_url, DAILY_BASE_URL);
        assert!(!is_prod_host(&cfg.base_url));
    }

    #[test]
    fn api_key_constructor_keeps_the_public_rest_default() {
        let cfg = GeminiConfig::new("gemini:test", "k");
        assert_eq!(cfg.base_url, DEFAULT_BASE_URL);
        assert!(matches!(cfg.mode, GeminiAuthMode::ApiKey));
    }
}

// ---------------------------------------------------------------------------
// End-to-end tests (wiremock-driven complete path)
// ---------------------------------------------------------------------------

#[cfg(test)]
#[path = "parse_once_tests.rs"]
mod parse_once_tests;

#[cfg(test)]
#[path = "error_read_tests.rs"]
mod error_read_tests;

#[cfg(test)]
#[path = "redirect_tests.rs"]
mod redirect_tests;

#[cfg(test)]
#[path = "wire_tap_tests.rs"]
mod wire_tap_tests;

#[cfg(test)]
mod e2e_tests {
    use super::*;
    use routectl_core::{ChatRequest, MessageContent, TokenSource};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn make_provider(base_url: &str) -> GeminiProvider {
        let mut cfg = GeminiConfig::new("gemini:test", "test-api-key");
        cfg.base_url = base_url.to_string();
        GeminiProvider::new(cfg)
    }

    const CLOUD_CODE_TOKEN: &str = "ya29.test-bearer";

    fn make_cloud_code_provider(
        base_url: &str,
        cache: Arc<dyn routectl_core::CloudProjectCache>,
    ) -> GeminiProvider {
        let auth: Arc<dyn TokenSource> = Arc::new(StaticToken::new(CLOUD_CODE_TOKEN));
        let mut cfg = GeminiConfig::new_cloud_code("gemini:test", auth, cache);
        cfg.base_url = base_url.to_string();
        cfg.onboard_poll_interval = std::time::Duration::from_millis(1);
        GeminiProvider::new(cfg)
    }

    fn base_req() -> ChatRequest {
        ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![routectl_core::Message {
                refusal: None,
                role: routectl_core::Role::User,
                content: MessageContent::Text("ping".into()),
                reasoning: None,
                reasoning_details: Vec::new(),
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: serde_json::Map::new(),
            }]
            .into(),
            max_tokens: Some(64),
            ..Default::default()
        }
    }

    fn gemini_ok_response() -> serde_json::Value {
        serde_json::json!({
            "candidates": [{
                "content": {
                    "parts": [{"text": "pong"}],
                    "role": "model"
                },
                "finishReason": "STOP",
                "index": 0
            }],
            "usageMetadata": {
                "promptTokenCount": 5,
                "candidatesTokenCount": 1,
                "totalTokenCount": 6
            },
            "modelVersion": "gemini-2.5-pro-001",
            "responseId": "resp-abc"
        })
    }

    #[tokio::test]
    async fn complete_returns_chat_response_on_200() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/models/gemini-2.5-pro:generateContent"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .set_body_json(gemini_ok_response()),
            )
            .mount(&server)
            .await;
        let provider = make_provider(&server.uri());

        let resp = provider.complete(base_req()).await.expect("complete ok");

        assert_eq!(resp.id, "resp-abc");
        assert_eq!(resp.model, "gemini-2.5-pro-001");
        match &resp.choices[0].message.content {
            MessageContent::Text(t) => assert_eq!(t, "pong"),
            other => panic!("expected Text, got {other:?}"),
        }
        assert_eq!(resp.choices[0].finish_reason.as_deref(), Some("stop"));
        assert_eq!(resp.routectl_provider.as_deref(), Some("gemini:test"));
    }

    #[tokio::test]
    async fn complete_non_2xx_returns_upstream_error_with_body_excerpt() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/models/gemini-2.5-pro:generateContent"))
            .respond_with(ResponseTemplate::new(400).set_body_string(
                r#"{"error":{"message":"API key not valid.","status":"INVALID_ARGUMENT"}}"#,
            ))
            .mount(&server)
            .await;
        let provider = make_provider(&server.uri());

        let err = provider
            .complete(base_req())
            .await
            .expect_err("expected err");
        match err {
            Error::Upstream { status, body, .. } => {
                assert_eq!(status, 400);
                assert!(body.contains("API key not valid"), "body: {body}");
            }
            other => panic!("expected Upstream, got {other:?}"),
        }
    }

    #[test]
    fn map_error_lifts_no_classifier_from_a_non_json_body() {
        let err = map_gemini_upstream_error(
            "gemini:test",
            UpstreamErrorRead::from_parts(
                503,
                &reqwest::header::HeaderMap::new(),
                "503 Service Unavailable (plain text from a proxy)",
                false,
            ),
        );

        match err {
            Error::Upstream {
                status,
                upstream_type,
                upstream_code,
                ..
            } => {
                assert_eq!(status, 503);
                assert!(upstream_type.is_none());
                assert!(upstream_code.is_none());
            }
            other => panic!("expected Upstream, got {other:?}"),
        }
    }

    #[test]
    fn map_error_lifts_classifier_and_preserves_retry_after() {
        // A 429 carrying its own classifier AND a Retry-After header: the
        // mapper must lift `status`/`code` onto upstream_type/upstream_code
        // (previously dropped by the `upstream_with_retry_after` path) while
        // still parking the provider via the reset hint.
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("retry-after", "30".parse().unwrap());
        let body =
            r#"{"error":{"code":429,"message":"Quota exceeded","status":"RESOURCE_EXHAUSTED"}}"#;

        let err = map_gemini_upstream_error(
            "gemini:test",
            UpstreamErrorRead::from_parts(429, &headers, body, false),
        );

        match err {
            Error::Upstream {
                status,
                upstream_type,
                upstream_code,
                retry_after,
                body,
                ..
            } => {
                assert_eq!(status, 429);
                assert_eq!(upstream_type.as_deref(), Some("RESOURCE_EXHAUSTED"));
                assert_eq!(upstream_code.as_deref(), Some("429"));
                assert_eq!(retry_after, Some(std::time::Duration::from_secs(30)));
                // Structured envelope is carried raw so the ingress can
                // re-extract the upstream `error.message`.
                assert!(body.contains("Quota exceeded"), "body: {body}");
            }
            other => panic!("expected Upstream, got {other:?}"),
        }
    }

    /// A non-envelope JSON error echoing a credential, longer than the
    /// excerpt cap, never surfaces it at WARN or in the error's Debug.
    #[test]
    fn map_error_non_envelope_json_credential_is_redacted() {
        let body = format!(
            r#"{{"detail":{{"input":{{"authorization_token":"SENTINEL-GEMINI-TOKEN"}}}},"msg":"{}"}}"#,
            "m".repeat(700)
        );
        let headers = reqwest::header::HeaderMap::new();
        let mut err = None;
        let events = routectl_testkit::capture_events(|| {
            err = Some(map_gemini_upstream_error(
                "gemini:test",
                UpstreamErrorRead::from_parts(422, &headers, &body, false),
            ));
        });
        let warn = events
            .iter()
            .find(|e| e.level == tracing::Level::WARN && e.field("context") == Some("gemini"))
            .expect("upstream-failure WARN must fire");
        let excerpt = warn.field("body_excerpt").expect("body_excerpt field");
        let debug = format!("{:?}", err.expect("error built"));

        assert!(!excerpt.contains("SENTINEL-GEMINI-TOKEN"), "{excerpt}");
        assert!(!debug.contains("SENTINEL-GEMINI-TOKEN"), "{debug}");
    }

    /// On a cap trip the mapper lifts the classifier from the (parseable)
    /// prefix but the client body AND the upstream-failure WARN excerpt both
    /// collapse to the fixed cap message -- the truncated prefix never appears
    /// at WARN level (prefix content is confined to the DEBUG-gated path).
    #[test]
    fn map_error_over_cap_hides_prefix_and_lifts_classifier() {
        let prefix = r#"{"error":{"code":429,"message":"secret upstream detail","status":"RESOURCE_EXHAUSTED"}}"#;

        let events = routectl_testkit::capture_events(|| {
            let err = map_gemini_upstream_error(
                "gemini:test",
                UpstreamErrorRead::from_parts(
                    429,
                    &reqwest::header::HeaderMap::new(),
                    prefix,
                    true,
                ),
            );
            match err {
                Error::Upstream {
                    status,
                    upstream_type,
                    body,
                    ..
                } => {
                    assert_eq!(status, 429, "original status preserved on cap trip");
                    assert_eq!(
                        upstream_type.as_deref(),
                        Some("RESOURCE_EXHAUSTED"),
                        "classifier must lift from a parseable prefix"
                    );
                    assert_eq!(
                        body,
                        crate::http_client::body_cap_exceeded_message(),
                        "client body must be the fixed cap message, never the prefix"
                    );
                }
                other => panic!("expected Upstream, got {other:?}"),
            }
        });

        let warn = events
            .iter()
            .find(|e| e.level == tracing::Level::WARN && e.field("context") == Some("gemini"))
            .expect("upstream-failure WARN must fire on a cap trip");
        assert_eq!(
            warn.field("body_excerpt"),
            Some(crate::http_client::body_cap_exceeded_message().as_str()),
            "WARN excerpt must be the fixed cap message on a cap trip"
        );
        assert!(
            events
                .iter()
                .filter(|e| e.level == tracing::Level::WARN)
                .all(|e| e
                    .fields
                    .iter()
                    .all(|(_, v)| !v.contains("secret upstream detail"))),
            "no WARN-level event may echo the truncated prefix"
        );
    }

    fn gemini_stream_sse_body() -> &'static str {
        // Two SSE events mirroring what :streamGenerateContent?alt=sse
        // emits: a first partial carrying id/model + text, then a terminal
        // partial carrying more text + finishReason + usageMetadata.
        concat!(
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"pong\"}],\"role\":\"model\"},\"index\":0}],\"responseId\":\"resp-stream\",\"modelVersion\":\"gemini-2.5-pro-001\"}\n\n",
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\" more\"}],\"role\":\"model\"},\"finishReason\":\"STOP\",\"index\":0}],\"usageMetadata\":{\"promptTokenCount\":5,\"candidatesTokenCount\":2,\"totalTokenCount\":7}}\n\n",
        )
    }

    #[tokio::test]
    async fn stream_returns_canonical_chunks_on_200() {
        use futures::StreamExt;

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/models/gemini-2.5-pro:streamGenerateContent"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(gemini_stream_sse_body()),
            )
            .mount(&server)
            .await;
        let provider = make_provider(&server.uri());

        let mut req = base_req();
        req.stream = Some(true);
        let mut stream = provider.stream(req).await.expect("stream open");
        let mut chunks = Vec::new();
        while let Some(item) = stream.next().await {
            chunks.push(item.expect("chunk decoded without error"));
        }

        // Text deltas reassemble in arrival order across both events.
        let text: String = chunks
            .iter()
            .flat_map(|c| c.choices.iter())
            .filter_map(|ch| ch.delta.content.clone())
            .collect();
        assert_eq!(text, "pong more");

        // id / model threaded from the first event onto every chunk.
        assert!(chunks.iter().all(|c| c.id == "resp-stream"));
        assert!(chunks.iter().all(|c| c.model == "gemini-2.5-pro-001"));

        // Terminal chunk carries finish_reason + usage.
        let terminal = chunks.last().expect("at least one chunk");
        assert_eq!(terminal.choices[0].finish_reason.as_deref(), Some("stop"));
        let usage = terminal.usage.as_ref().expect("terminal usage");
        assert_eq!(usage.total_tokens, Some(7));
    }

    #[tokio::test]
    async fn stream_surfaces_in_band_error_after_content_as_upstream_error() {
        use futures::StreamExt;

        let server = MockServer::start().await;
        let body = concat!(
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"pong\"}],\"role\":\"model\"},\"index\":0}],\"responseId\":\"resp-stream\"}\n\n",
            "data: {\"error\":{\"code\":429,\"message\":\"Resource has been exhausted\",\"status\":\"RESOURCE_EXHAUSTED\"}}\n\n",
        );
        Mock::given(method("POST"))
            .and(path("/models/gemini-2.5-pro:streamGenerateContent"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(body),
            )
            .mount(&server)
            .await;
        let provider = make_provider(&server.uri());
        let mut req = base_req();
        req.stream = Some(true);

        let items: Vec<_> = provider
            .stream(req)
            .await
            .expect("stream open")
            .collect()
            .await;

        let (last, earlier) = items.split_last().expect("at least one item");
        let text: String = earlier
            .iter()
            .map(|item| item.as_ref().expect("content before the error stays Ok"))
            .flat_map(|c| c.choices.iter())
            .filter_map(|ch| ch.delta.content.clone())
            .collect();
        assert_eq!(text, "pong");
        match last {
            Err(Error::Upstream {
                status,
                upstream_type,
                ..
            }) => {
                assert_eq!(*status, 429);
                assert_eq!(upstream_type.as_deref(), Some("RESOURCE_EXHAUSTED"));
            }
            other => panic!("expected a terminal Error::Upstream, got: {other:?}"),
        }
    }

    #[tokio::test]
    async fn stream_with_null_error_field_on_every_event_completes_normally() {
        use futures::StreamExt;

        let server = MockServer::start().await;
        let body = concat!(
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"pong\"}],\"role\":\"model\"},\"index\":0}],\"error\":null}\n\n",
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\" more\"}],\"role\":\"model\"},\"finishReason\":\"STOP\",\"index\":0}],\"error\":{}}\n\n",
        );
        Mock::given(method("POST"))
            .and(path("/models/gemini-2.5-pro:streamGenerateContent"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(body),
            )
            .mount(&server)
            .await;
        let provider = make_provider(&server.uri());
        let mut req = base_req();
        req.stream = Some(true);

        let items: Vec<_> = provider
            .stream(req)
            .await
            .expect("stream open")
            .collect()
            .await;

        let chunks: Vec<_> = items
            .into_iter()
            .map(|item| item.expect("benign error fields must not abort the stream"))
            .collect();
        let text: String = chunks
            .iter()
            .flat_map(|c| c.choices.iter())
            .filter_map(|ch| ch.delta.content.clone())
            .collect();
        assert_eq!(text, "pong more");
        assert_eq!(
            chunks
                .last()
                .and_then(|c| c.choices[0].finish_reason.as_deref()),
            Some("stop")
        );
    }

    async fn drain_api_key_stream(sse_body: &'static str) -> Vec<Result<ChatChunk>> {
        use futures::StreamExt;

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/models/gemini-2.5-pro:streamGenerateContent"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(sse_body),
            )
            .mount(&server)
            .await;
        let provider = make_provider(&server.uri());
        let mut req = base_req();
        req.stream = Some(true);

        provider
            .stream(req)
            .await
            .expect("stream open")
            .collect()
            .await
    }

    const CONTENT_EVENT: &str = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"partial\"}],\"role\":\"model\"},\"index\":0}],\"responseId\":\"resp-cut\"}\n\n";

    #[tokio::test]
    async fn stream_ending_without_a_finish_reason_ends_with_an_error() {
        let rows: [(&str, &'static str); 2] = [
            ("content without usage", CONTENT_EVENT),
            (
                "content then a usage-only event",
                concat!(
                    "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"partial\"}],\"role\":\"model\"},\"index\":0}],\"responseId\":\"resp-cut\"}\n\n",
                    "data: {\"usageMetadata\":{\"promptTokenCount\":5,\"candidatesTokenCount\":1,\"totalTokenCount\":6}}\n\n",
                ),
            ),
        ];
        for (name, body) in rows {
            // Act
            let items = drain_api_key_stream(body).await;

            // Assert: the content is delivered, then the stream fails.
            let (last, earlier) = items.split_last().expect("at least one item");
            match last {
                Err(Error::Upstream { status, body, .. }) => {
                    assert_eq!(*status, 0, "{name}");
                    assert_eq!(
                        body, "gemini: stream ended without a terminal event",
                        "{name}"
                    );
                }
                other => panic!("{name}: expected the missing-terminal error, got {other:?}"),
            }
            let text: String = earlier
                .iter()
                .map(|item| item.as_ref().expect("content before the end stays Ok"))
                .flat_map(|c| c.choices.iter())
                .filter_map(|ch| ch.delta.content.clone())
                .collect();
            assert_eq!(text, "partial", "{name}");
        }
    }

    #[tokio::test]
    async fn stream_ending_on_a_finish_reason_or_prompt_block_ends_cleanly() {
        let rows: [(&str, &'static str, &str); 2] = [
            (
                "finishReason",
                concat!(
                    "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"partial\"}],\"role\":\"model\"},\"index\":0}],\"responseId\":\"resp-cut\"}\n\n",
                    "data: {\"candidates\":[{\"content\":{\"parts\":[],\"role\":\"model\"},\"finishReason\":\"STOP\",\"index\":0}]}\n\n",
                ),
                "stop",
            ),
            (
                "prompt block",
                "data: {\"promptFeedback\":{\"blockReason\":\"SAFETY\"},\"responseId\":\"resp-cut\"}\n\n",
                "content_filter",
            ),
        ];
        for (name, body, finish) in rows {
            // Act
            let items = drain_api_key_stream(body).await;

            // Assert
            let chunks: Vec<&ChatChunk> = items
                .iter()
                .map(|item| item.as_ref().expect("a terminated stream is error-free"))
                .collect();
            assert_eq!(
                chunks
                    .last()
                    .and_then(|c| c.choices[0].finish_reason.as_deref()),
                Some(finish),
                "{name}"
            );
        }
    }

    #[test]
    fn config_debug_redacts_api_key() {
        let cfg = GeminiConfig::new("gemini:test", "super-secret-api-key");
        let dbg = format!("{cfg:?}");
        assert!(
            !dbg.contains("super-secret-api-key"),
            "Debug must not leak the API key; got: {dbg}"
        );
        assert!(
            dbg.contains("[REDACTED]"),
            "Debug must mark the auth field redacted; got: {dbg}"
        );
    }

    #[tokio::test]
    async fn on_auth_failure_delegates_to_token_source() {
        use async_trait::async_trait;
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[derive(Default)]
        struct CountingToken {
            calls: AtomicUsize,
        }
        impl std::fmt::Debug for CountingToken {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.debug_struct("CountingToken").finish()
            }
        }
        #[async_trait]
        impl TokenSource for CountingToken {
            async fn token(&self) -> Result<String> {
                Ok("key".into())
            }
            async fn on_auth_failure(&self) -> Result<()> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
            async fn on_credential_rejected(&self) -> Result<AuthRecovery> {
                Ok(AuthRecovery::NotRenewable)
            }
        }

        let src = Arc::new(CountingToken::default());
        let mut cfg = GeminiConfig::new("gemini:test", "unused");
        cfg.auth = src.clone() as Arc<dyn TokenSource>;
        let provider = GeminiProvider::new(cfg);

        provider.on_auth_failure().await.expect("ok");
        provider.on_auth_failure().await.expect("ok");
        assert_eq!(src.calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            provider.on_credential_rejected().await.expect("ok"),
            AuthRecovery::NotRenewable
        );
    }

    // -----------------------------------------------------------------
    // Cloud Code ("antigravity") egress
    // -----------------------------------------------------------------

    use routectl_core::{CloudProjectCache, InMemoryProjectCache};
    use serde_json::{Value, json};
    use wiremock::matchers::{body_partial_json, header, header_exists};

    const GENERATE_PATH: &str = "/v1internal:generateContent";
    const STREAM_PATH: &str = "/v1internal:streamGenerateContent";
    const LOAD_PATH: &str = "/v1internal:loadCodeAssist";
    const ONBOARD_PATH: &str = "/v1internal:onboardUser";

    #[tokio::test]
    async fn envelope_wrap_and_response_unwrap() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(GENERATE_PATH))
            .and(header(
                "authorization",
                format!("Bearer {CLOUD_CODE_TOKEN}").as_str(),
            ))
            .and(body_partial_json(json!({
                "project": "proj-1",
                "model": "gemini-2.5-pro",
            })))
            .respond_with(move |req: &wiremock::Request| {
                let body: Value = serde_json::from_slice(&req.body).expect("json body");
                assert!(
                    body["request"]["contents"].is_array(),
                    "envelope must carry request.contents; got {body}"
                );
                assert!(
                    req.headers.get("x-goog-api-key").is_none(),
                    "Cloud Code path must not send x-goog-api-key"
                );
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .set_body_json(json!({"response": gemini_ok_response()}))
            })
            .mount(&server)
            .await;

        let cache: Arc<dyn CloudProjectCache> = Arc::new(InMemoryProjectCache::with("proj-1"));
        let provider = make_cloud_code_provider(&server.uri(), cache);

        let resp = provider.complete(base_req()).await.expect("complete ok");

        assert_eq!(resp.id, "resp-abc");
        assert_eq!(resp.model, "gemini-2.5-pro-001");
        match &resp.choices[0].message.content {
            MessageContent::Text(t) => assert_eq!(t, "pong"),
            other => panic!("expected Text, got {other:?}"),
        }
        assert_eq!(resp.routectl_provider.as_deref(), Some("gemini:test"));
    }

    #[tokio::test]
    async fn onboards_via_loadcodeassist() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(LOAD_PATH))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .set_body_json(json!({"cloudaicompanionProject": "proj-xyz"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(GENERATE_PATH))
            .and(body_partial_json(json!({"project": "proj-xyz"})))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .set_body_json(json!({"response": gemini_ok_response()})),
            )
            .mount(&server)
            .await;

        let cache: Arc<dyn CloudProjectCache> = Arc::new(InMemoryProjectCache::new());
        let provider = make_cloud_code_provider(&server.uri(), cache);

        provider.complete(base_req()).await.expect("first ok");
        provider.complete(base_req()).await.expect("second ok");
        // Mock `.expect(1)` on loadCodeAssist verifies on server drop that
        // onboarding ran exactly once -- the cache short-circuits the second.
    }

    #[tokio::test]
    async fn onboards_via_onboarduser() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(LOAD_PATH))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .set_body_json(json!({
                        "allowedTiers": [{"id": "free-tier", "isDefault": true}]
                    })),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(ONBOARD_PATH))
            .and(header_exists("x-goog-api-client"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .set_body_json(json!({
                        "done": true,
                        "response": {"cloudaicompanionProject": "proj-onboard"}
                    })),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(GENERATE_PATH))
            .and(body_partial_json(json!({"project": "proj-onboard"})))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .set_body_json(json!({"response": gemini_ok_response()})),
            )
            .mount(&server)
            .await;

        let cache: Arc<dyn CloudProjectCache> = Arc::new(InMemoryProjectCache::new());
        let provider = make_cloud_code_provider(&server.uri(), cache);

        let resp = provider.complete(base_req()).await.expect("complete ok");
        assert_eq!(resp.id, "resp-abc");
    }

    /// One configured `base_url` carries the WHOLE cloud-code lane. The
    /// provider is built by pinning `base_url` alone -- the single seam an
    /// operator has -- and all three call classes must land on that one
    /// server, each exactly once. A second host knob would let onboarding
    /// silently egress somewhere the pin never named.
    #[tokio::test]
    async fn one_configured_base_receives_generate_load_and_onboard() {
        // Arrange: one server, one pin.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(LOAD_PATH))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .set_body_json(json!({
                        "allowedTiers": [{"id": "free-tier", "isDefault": true}]
                    })),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(ONBOARD_PATH))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .set_body_json(json!({
                        "done": true,
                        "response": {"cloudaicompanionProject": "proj-one-base"}
                    })),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(GENERATE_PATH))
            .and(body_partial_json(json!({"project": "proj-one-base"})))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .set_body_json(json!({"response": gemini_ok_response()})),
            )
            .expect(1)
            .mount(&server)
            .await;

        let auth: Arc<dyn TokenSource> = Arc::new(StaticToken::new(CLOUD_CODE_TOKEN));
        let cache: Arc<dyn CloudProjectCache> = Arc::new(InMemoryProjectCache::new());
        let mut cfg = GeminiConfig::new_cloud_code("gemini:test", auth, cache);
        cfg.base_url = server.uri();
        cfg.onboard_poll_interval = std::time::Duration::from_millis(1);
        let provider = GeminiProvider::new(cfg);

        // Act
        provider.complete(base_req()).await.expect("complete ok");

        // Assert: each `.expect(1)` verifies on server drop.
        drop(provider);
        server.verify().await;
    }

    /// The composed Antigravity User-Agent reaches the wire on ALL THREE
    /// cloud-code call classes -- generate (client-level, seeded by the
    /// constructor), loadCodeAssist and onboardUser (per-request headers).
    /// Any one of them falling back to a different UA re-splits the lane's
    /// fingerprint, which is exactly what the abandoned two-literal shape
    /// did.
    #[tokio::test]
    async fn composed_user_agent_ships_on_generate_load_and_onboard() {
        // Arrange
        let ua = antigravity_user_agent();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(LOAD_PATH))
            .and(header("user-agent", ua))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .set_body_json(json!({
                        "allowedTiers": [{"id": "free-tier", "isDefault": true}]
                    })),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(ONBOARD_PATH))
            .and(header("user-agent", ua))
            .and(header("x-goog-api-client", "gl-node/22.21.1"))
            .and(body_partial_json(json!({
                "metadata": {"ide_version": "2.5.5", "ide_name": "antigravity"}
            })))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .set_body_json(json!({
                        "done": true,
                        "response": {"cloudaicompanionProject": "proj-ua"}
                    })),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(GENERATE_PATH))
            .and(header("user-agent", ua))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .set_body_json(json!({"response": gemini_ok_response()})),
            )
            .expect(1)
            .mount(&server)
            .await;

        let cache: Arc<dyn CloudProjectCache> = Arc::new(InMemoryProjectCache::new());
        let provider = make_cloud_code_provider(&server.uri(), cache);

        // Act
        provider.complete(base_req()).await.expect("complete ok");

        // Assert: each `.expect(1)` only matches when the UA header did.
        drop(provider);
        server.verify().await;
    }

    #[tokio::test]
    async fn stream_unwraps_response_envelope() {
        let sse_body = concat!(
            "data: {\"response\": {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"po\"}],\"role\":\"model\"},\"index\":0}],\"responseId\":\"r1\",\"modelVersion\":\"gemini-2.5-pro-001\"}}\n\n",
            "data: {\"response\": {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"ng\"}],\"role\":\"model\"},\"finishReason\":\"STOP\",\"index\":0}],\"usageMetadata\":{\"promptTokenCount\":5,\"candidatesTokenCount\":2,\"totalTokenCount\":7}}}\n\n",
        );
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(STREAM_PATH))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(sse_body),
            )
            .mount(&server)
            .await;

        let cache: Arc<dyn CloudProjectCache> = Arc::new(InMemoryProjectCache::with("proj-1"));
        let provider = make_cloud_code_provider(&server.uri(), cache);

        let stream = provider.stream(base_req()).await.expect("stream ok");
        let chunks: Vec<ChatChunk> = stream
            .map(|r| r.expect("chunk ok"))
            .collect::<Vec<_>>()
            .await;

        let role_seen = chunks.iter().any(|c| {
            matches!(
                c.choices[0].delta.role,
                Some(routectl_core::Role::Assistant)
            )
        });
        assert!(role_seen, "expected an opening role chunk");

        let text: String = chunks
            .iter()
            .filter_map(|c| c.choices[0].delta.content.clone())
            .collect();
        assert_eq!(text, "pong");

        let terminal = chunks
            .iter()
            .find(|c| c.choices[0].finish_reason.is_some())
            .expect("terminal chunk");
        assert_eq!(terminal.choices[0].finish_reason.as_deref(), Some("stop"));
        let usage = terminal.usage.as_ref().expect("usage on terminal");
        assert_eq!(usage.prompt_tokens, Some(5));
        assert_eq!(usage.total_tokens, Some(7));
    }

    #[tokio::test]
    async fn preserves_reasoning_and_structured_output() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(GENERATE_PATH))
            .and(body_partial_json(json!({
                "request": {
                    "generationConfig": {
                        "responseMimeType": "application/json",
                        // Cleaned into the Gemini OpenAPI subset (uppercase
                        // TYPE enum) exactly like tool parameters.
                        "responseSchema": {"type": "OBJECT", "properties": {"answer": {"type": "STRING"}}}
                    }
                }
            })))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .set_body_json(json!({
                        "response": {
                            "candidates": [{
                                "content": {
                                    "parts": [
                                        {"thought": true, "text": "reasoning...", "thoughtSignature": "sig"},
                                        {"text": "answer"}
                                    ],
                                    "role": "model"
                                },
                                "finishReason": "STOP",
                                "index": 0
                            }],
                            "modelVersion": "gemini-2.5-pro-001",
                            "responseId": "resp-rs"
                        }
                    })),
            )
            .mount(&server)
            .await;

        let cache: Arc<dyn CloudProjectCache> = Arc::new(InMemoryProjectCache::with("proj-1"));
        let provider = make_cloud_code_provider(&server.uri(), cache);

        let req = ChatRequest {
            response_format: Some(json!({
                "type": "json_schema",
                "json_schema": {"schema": {"type": "object", "properties": {"answer": {"type": "string"}}}}
            })),
            ..base_req()
        };

        let resp = provider.complete(req).await.expect("complete ok");

        match &resp.choices[0].message.content {
            MessageContent::Text(t) => assert_eq!(t, "answer"),
            other => panic!("expected Text answer, got {other:?}"),
        }
        let details = &resp.choices[0].message.reasoning_details;
        assert_eq!(details.len(), 1, "one reasoning detail expected");
        assert_eq!(details[0].format.as_deref(), Some(GEMINI_FORMAT));
        assert_eq!(details[0].payload["text"], "reasoning...");
        assert_eq!(details[0].payload["thought_signature"], "sig");
    }

    // -----------------------------------------------------------------
    // Response-body cap adoption (the 16 MiB DoS response-body cap)
    // -----------------------------------------------------------------

    #[tokio::test]
    async fn complete_success_over_cap_maps_to_502_and_warns() {
        // An honest Content-Length over the 16MiB cap trips the fast-reject
        // before a body byte is read; a 2xx that cannot be buffered is an
        // invalid upstream response and must classify as 502.
        let over_cap = crate::http_client::MAX_RESPONSE_BODY_BYTES + 1;
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/models/gemini-2.5-pro:generateContent"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .set_body_bytes(vec![b'a'; over_cap]),
            )
            .mount(&server)
            .await;
        let provider = make_provider(&server.uri());

        let (result, events) = routectl_testkit::with_capture(provider.complete(base_req())).await;

        match result.expect_err("an over-cap 200 must be an error") {
            Error::Upstream { status, body, .. } => {
                assert_eq!(status, 502, "unreadable 2xx must classify as 502");
                assert!(
                    body.contains("exceeded"),
                    "message must be the fixed cap message; got {body}"
                );
                assert!(
                    !body.contains("aaaa"),
                    "cap message must not echo the raw body"
                );
            }
            other => panic!("expected Upstream, got {other:?}"),
        }

        let cap_warns: Vec<_> = events
            .iter()
            .filter(|e| e.level == tracing::Level::WARN && e.field("path").is_some())
            .collect();
        assert_eq!(cap_warns.len(), 1, "exactly one cap-trip WARN");
        let w = cap_warns[0];
        assert_eq!(w.field("provider"), Some("gemini:test"));
        assert_eq!(w.field("status"), Some("200"));
        assert_eq!(
            w.field("body_cap_bytes"),
            Some(
                crate::http_client::MAX_RESPONSE_BODY_BYTES
                    .to_string()
                    .as_str()
            )
        );
        assert_eq!(w.field("body_truncated"), Some("true"));
        assert_eq!(w.field("path"), Some("complete_success_body"));
        assert_eq!(
            w.field("content_length"),
            Some(format!("Some({over_cap})").as_str())
        );
    }

    #[tokio::test]
    async fn complete_error_over_cap_preserves_status_no_echo() {
        let over_cap = crate::http_client::MAX_RESPONSE_BODY_BYTES + 1;
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/models/gemini-2.5-pro:generateContent"))
            .respond_with(
                ResponseTemplate::new(400)
                    .insert_header("content-type", "application/json")
                    .set_body_bytes(vec![b'a'; over_cap]),
            )
            .mount(&server)
            .await;
        let provider = make_provider(&server.uri());

        let err = provider
            .complete(base_req())
            .await
            .expect_err("an over-cap 400 must be an error");
        match err {
            Error::Upstream { status, body, .. } => {
                assert_eq!(status, 400, "original upstream status must be preserved");
                assert!(body.contains("exceeded"), "fixed cap message; got {body}");
                assert!(!body.contains("aaaa"), "must not echo truncated body");
            }
            other => panic!("expected Upstream, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn cloud_code_onboarding_error_over_cap_preserves_status() {
        // An empty cache forces the loadCodeAssist onboarding call before any
        // generate; an over-cap onboarding error must preserve its status and
        // never echo the truncated body.
        let over_cap = crate::http_client::MAX_RESPONSE_BODY_BYTES + 1;
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(LOAD_PATH))
            .respond_with(
                ResponseTemplate::new(429)
                    .insert_header("content-type", "application/json")
                    .set_body_bytes(vec![b'a'; over_cap]),
            )
            .mount(&server)
            .await;
        let cache: Arc<dyn CloudProjectCache> = Arc::new(InMemoryProjectCache::new());
        let provider = make_cloud_code_provider(&server.uri(), cache);

        let err = provider
            .complete(base_req())
            .await
            .expect_err("an over-cap onboarding error must surface");
        match err {
            Error::Upstream { status, body, .. } => {
                assert_eq!(status, 429, "onboarding upstream status must be preserved");
                assert!(body.contains("exceeded"), "fixed cap message; got {body}");
                assert!(!body.contains("aaaa"), "must not echo truncated body");
            }
            other => panic!("expected Upstream, got {other:?}"),
        }
    }

    /// The Cloud Code lane's onboarding calls run on the same no-redirect
    /// client as the generate calls, so reqwest hands a 3xx back as a normal
    /// response. Without an explicit arm it would clear the `>= 400` gate and
    /// die in the JSON decode as an `Internal` error -- unclassifiable, no
    /// failover. It must map to a retryable upstream 502 instead.
    #[tokio::test]
    async fn cloud_code_load_code_assist_3xx_maps_to_upstream_502() {
        // Arrange
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(LOAD_PATH))
            .respond_with(ResponseTemplate::new(302).insert_header("location", "/elsewhere"))
            .mount(&server)
            .await;
        let cache: Arc<dyn CloudProjectCache> = Arc::new(InMemoryProjectCache::new());
        let provider = make_cloud_code_provider(&server.uri(), cache);

        // Act
        let err = provider
            .complete(base_req())
            .await
            .expect_err("an unfollowed onboarding redirect must surface as an error");

        // Assert
        assert_redirect_not_followed(&err);
    }

    /// Same contract for the second onboarding call: `loadCodeAssist`
    /// succeeds without a provisioned project, so `onboardUser` runs and
    /// answers a 3xx.
    #[tokio::test]
    async fn cloud_code_onboard_user_3xx_maps_to_upstream_502() {
        // Arrange
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(LOAD_PATH))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .set_body_json(json!({
                        "allowedTiers": [{"id": "free-tier", "isDefault": true}]
                    })),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(ONBOARD_PATH))
            .respond_with(ResponseTemplate::new(307).insert_header("location", "/elsewhere"))
            .mount(&server)
            .await;
        let cache: Arc<dyn CloudProjectCache> = Arc::new(InMemoryProjectCache::new());
        let provider = make_cloud_code_provider(&server.uri(), cache);

        // Act
        let err = provider
            .complete(base_req())
            .await
            .expect_err("an unfollowed onboarding redirect must surface as an error");

        // Assert
        assert_redirect_not_followed(&err);
    }

    fn assert_redirect_not_followed(err: &Error) {
        match err {
            Error::Upstream { status, body, .. } => {
                assert_eq!(
                    *status, 502,
                    "a 3xx must surface as a mapped upstream server fault, not the bare status"
                );
                assert_eq!(
                    body,
                    crate::http_client::REDIRECT_NOT_FOLLOWED_MESSAGE,
                    "the shared redirect message must be used verbatim"
                );
            }
            other => panic!("expected Error::Upstream from an unfollowed redirect, got {other:?}"),
        }
        assert_eq!(
            routectl_core::failure_class::classify(err, Some("gemini")).class,
            routectl_core::failure_class::FailureClass::ServerError,
            "a redirect the client refuses to follow must classify like a server fault"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_cold_start_onboards_exactly_once() {
        // #44: N concurrent cold-start completes must run onboarding once.
        // Single-flight collapses the herd; loadCodeAssist `.expect(1)`
        // verifies on server drop. A barrier -- not a sleep -- releases all
        // callers at once so the race is real and deterministic.
        const N: usize = 8;
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(LOAD_PATH))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .set_body_json(json!({"cloudaicompanionProject": "proj-race"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(GENERATE_PATH))
            .and(body_partial_json(json!({"project": "proj-race"})))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .set_body_json(json!({"response": gemini_ok_response()})),
            )
            .mount(&server)
            .await;

        let cache: Arc<dyn CloudProjectCache> = Arc::new(InMemoryProjectCache::new());
        let provider = Arc::new(make_cloud_code_provider(&server.uri(), cache));
        let barrier = Arc::new(tokio::sync::Barrier::new(N));

        let mut handles = Vec::with_capacity(N);
        for _ in 0..N {
            let provider = provider.clone();
            let barrier = barrier.clone();
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                provider.complete(base_req()).await
            }));
        }
        for handle in handles {
            handle.await.expect("task joined").expect("complete ok");
        }
    }

    #[tokio::test]
    async fn project_mismatch_403_clears_cache_and_re_onboards() {
        // #25: a 403 PERMISSION_DENIED on generate must invalidate the
        // seeded (stale) project and surface the original error; the next
        // request re-onboards and succeeds.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(GENERATE_PATH))
            .and(body_partial_json(json!({"project": "projects/stale"})))
            .respond_with(ResponseTemplate::new(403).set_body_string(
                r#"{"error":{"code":403,"status":"PERMISSION_DENIED","message":"caller lacks access"}}"#,
            ))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(LOAD_PATH))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .set_body_json(json!({"cloudaicompanionProject": "proj-fresh"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(GENERATE_PATH))
            .and(body_partial_json(json!({"project": "proj-fresh"})))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .set_body_json(json!({"response": gemini_ok_response()})),
            )
            .mount(&server)
            .await;

        let cache: Arc<dyn CloudProjectCache> =
            Arc::new(InMemoryProjectCache::with("projects/stale"));
        let provider = make_cloud_code_provider(&server.uri(), cache.clone());

        let err = provider
            .complete(base_req())
            .await
            .expect_err("mismatch must surface");
        match err {
            Error::Upstream {
                status,
                upstream_type,
                ..
            } => {
                assert_eq!(status, 403, "original status preserved");
                assert_eq!(upstream_type.as_deref(), Some("PERMISSION_DENIED"));
            }
            other => panic!("expected Upstream, got {other:?}"),
        }
        assert!(
            cache.get().await.is_none(),
            "mismatch must clear the stale project"
        );

        let resp = provider.complete(base_req()).await.expect("re-onboard ok");
        assert_eq!(resp.id, "resp-abc");
        assert_eq!(cache.get().await.as_deref(), Some("proj-fresh"));
    }

    #[tokio::test]
    async fn quota_429_retains_cached_project() {
        // #25 negative: a 429 RESOURCE_EXHAUSTED is not a project mismatch,
        // so the seeded project must survive the failure.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(GENERATE_PATH))
            .and(body_partial_json(json!({"project": "projects/stale"})))
            .respond_with(ResponseTemplate::new(429).set_body_string(
                r#"{"error":{"code":429,"status":"RESOURCE_EXHAUSTED","message":"quota exceeded"}}"#,
            ))
            .mount(&server)
            .await;

        let cache: Arc<dyn CloudProjectCache> =
            Arc::new(InMemoryProjectCache::with("projects/stale"));
        let provider = make_cloud_code_provider(&server.uri(), cache.clone());

        let err = provider
            .complete(base_req())
            .await
            .expect_err("quota error must surface");
        match err {
            Error::Upstream {
                status,
                upstream_type,
                ..
            } => {
                assert_eq!(status, 429);
                assert_eq!(upstream_type.as_deref(), Some("RESOURCE_EXHAUSTED"));
            }
            other => panic!("expected Upstream, got {other:?}"),
        }
        assert_eq!(
            cache.get().await.as_deref(),
            Some("projects/stale"),
            "a non-mismatch failure must leave the cache intact"
        );
    }

    #[tokio::test]
    async fn stream_project_mismatch_403_clears_cache() {
        // #25: the stream path carries the same invalidation hook as
        // generate -- a 403 PERMISSION_DENIED must clear the seeded (stale)
        // project and surface the original upstream error.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(STREAM_PATH))
            .and(body_partial_json(json!({"project": "projects/stale"})))
            .respond_with(ResponseTemplate::new(403).set_body_string(
                r#"{"error":{"code":403,"status":"PERMISSION_DENIED","message":"project gone"}}"#,
            ))
            .mount(&server)
            .await;

        let cache: Arc<dyn CloudProjectCache> =
            Arc::new(InMemoryProjectCache::with("projects/stale"));
        let provider = make_cloud_code_provider(&server.uri(), cache.clone());

        match provider.stream(base_req()).await {
            Err(Error::Upstream {
                status,
                upstream_type,
                ..
            }) => {
                assert_eq!(status, 403, "original status preserved");
                assert_eq!(upstream_type.as_deref(), Some("PERMISSION_DENIED"));
            }
            Err(other) => panic!("expected Upstream, got {other:?}"),
            Ok(_) => panic!("mismatch must surface as an error, not open a stream"),
        }
        assert!(
            cache.get().await.is_none(),
            "mismatch must clear the stale project"
        );
    }

    /// A quota rejection reaching the caller must carry the host diagnostic
    /// with its structured surface intact: the router's class policy and
    /// breaker read `status` / `upstream_type` / `retry_after`, so the
    /// annotation cannot cost them.
    fn assert_quota_annotated(err: &Error, host: &str) {
        match err {
            Error::Upstream {
                status,
                upstream_type,
                retry_after,
                body,
                ..
            } => {
                assert_eq!(*status, 429, "original upstream status must be preserved");
                assert_eq!(
                    upstream_type.as_deref(),
                    Some("RESOURCE_EXHAUSTED"),
                    "the classifier must survive the annotation"
                );
                assert_eq!(
                    *retry_after,
                    Some(std::time::Duration::from_secs(7)),
                    "the reset hint must survive the annotation"
                );
                assert!(
                    body.contains(host),
                    "the suffix must name the host that served: {body}"
                );
                assert!(
                    body.contains("base_url"),
                    "the suffix must name the recovery knob: {body}"
                );
            }
            other => panic!("expected Error::Upstream, got {other:?}"),
        }
    }

    fn quota_response() -> ResponseTemplate {
        ResponseTemplate::new(429)
            .insert_header("content-type", "application/json")
            .insert_header("retry-after", "7")
            .set_body_string(
                r#"{"error":{"code":429,"status":"RESOURCE_EXHAUSTED","message":"quota exceeded"}}"#,
            )
    }

    #[tokio::test]
    async fn complete_quota_rejection_carries_the_host_diagnostic() {
        // Arrange
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(GENERATE_PATH))
            .respond_with(quota_response())
            .mount(&server)
            .await;
        let cache: Arc<dyn CloudProjectCache> = Arc::new(InMemoryProjectCache::with("proj-1"));
        let provider = make_cloud_code_provider(&server.uri(), cache.clone());
        let host = cloudcode::host_label(&server.uri());

        // Act
        let err = provider
            .complete(base_req())
            .await
            .expect_err("a 429 must surface as an error");

        // Assert
        assert_quota_annotated(&err, &host);
        assert_eq!(
            cache.get().await.as_deref(),
            Some("proj-1"),
            "a quota verdict is not a project verdict: the cache must stay intact"
        );
    }

    #[tokio::test]
    async fn stream_quota_rejection_carries_the_host_diagnostic() {
        // Arrange
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(STREAM_PATH))
            .respond_with(quota_response())
            .mount(&server)
            .await;
        let cache: Arc<dyn CloudProjectCache> = Arc::new(InMemoryProjectCache::with("proj-1"));
        let provider = make_cloud_code_provider(&server.uri(), cache);
        let host = cloudcode::host_label(&server.uri());

        // Act
        let err = provider
            .stream(base_req())
            .await
            .err()
            .expect("a 429 must surface as an error, not open a stream");

        // Assert
        assert_quota_annotated(&err, &host);
    }

    include!("cloud_project_id_tests.rs");
}
