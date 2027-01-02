//! OpenAI Responses provider construction, config, and auth wiring.

use std::sync::Arc;

use reqwest::Client;
use routectl_core::identity::codex::{RESIDENCY_HEADER_NAME, login_residency};
use routectl_core::{ChatRequest, Credential, Result, StaticToken, TokenSource};

use super::{AuthKind, auth, cookies};
use crate::conversation_identity::{self, Row};
#[cfg(feature = "bedrock")]
use crate::mantle::MantleAuth;
use crate::upstream_error::CredentialLane;

/// Resolved configuration for one Responses provider entry. The
/// factory builds this from an `openai-responses` provider entry after
/// resolving secret references.
#[derive(Clone)]
pub struct OpenAiResponsesConfig {
    /// Stable id used in errors and on `routectl_provider` response
    /// fields. Format: `openai-responses:<table-key>`.
    pub id: String,
    /// Source of the bearer token (JWT for ChatgptOauth; API key for
    /// ApiKey; long-term Bedrock API key for BedrockMantle). For
    /// env/file/literal secret refs this is a `StaticToken` resolved
    /// once at construction. For `oauth://<provider>` refs the factory
    /// passes a per-request resolver that re-reads the credentials
    /// store, so ChatGPT-OAuth token rotation is picked up live
    /// without restarting routectl. Resolved once per upstream request
    /// via `auth.token().await` in `complete()` / `stream()`.
    pub auth: Arc<dyn TokenSource>,
    /// Resolved ChatGPT account ID. Required for ChatgptOauth;
    /// must be None for the other variants (enforced by the factory).
    /// A request whose token source returns a stored login's identity
    /// sends that identity's account id instead.
    pub account_id: Option<String>,
    /// Endpoint base URL: the entry's `base_url`, or derived from its AWS
    /// region by the factory. Typical values:
    ///   - ChatgptOauth: `https://chatgpt.com/backend-api/codex`
    ///   - ApiKey: `https://api.openai.com/v1`
    ///   - BedrockMantle: `https://bedrock-mantle.<region>.api.aws/openai/v1`
    pub base_url: String,
    /// Auth dispatch.
    pub auth_kind: AuthKind,
    /// Provider-level extra HTTP headers (renamed from
    /// `extra_headers` in v0.6.0). Reserved header names
    /// (`authorization`, `host`, `content-type`, ...) are rejected
    /// at apply-time to keep the auth contract intact.
    pub header_extras: Vec<(String, String)>,
    /// Override the User-Agent. An operator value is always sent. With
    /// `None`, a provider presenting the codex client identity sends
    /// codex CLI's UA shape (`codex_cli_rs/<X.Y.Z> (...) <terminal>`);
    /// any other provider sends no User-Agent of its own.
    pub user_agent: Option<String>,
    /// Stable per-credential codex session id, stamped as the
    /// `session-id` header when `client_identity` is set. Resolved once
    /// at build time via `SecretStore::peek_session_id`; `None` when the
    /// credential carries none, in which case no `session-id` is stamped.
    /// A request whose token source returns a stored login's identity
    /// stamps that identity's session id instead.
    pub session_id: Option<String>,
    /// Persistent per-installation id (UUIDv4), stamped as the
    /// `x-codex-installation-id` header and into the body's
    /// `client_metadata` when `client_identity` is set. `None` when the
    /// factory could not read or create the id file, in which case
    /// neither stamp is made. Value never logged.
    pub installation_id: Option<String>,
    /// Whether this provider presents the codex CLI client identity: the
    /// codex User-Agent default, the `originator` and `version` headers, the
    /// session, installation, thread, request and window ids, and the
    /// residency header when the login's token names a region.
    /// The caller decides it; the provider never infers it from
    /// `auth_kind` or the host, which select only the wire dialect.
    /// Default `false`, and always `false` on the Bedrock mantle lane.
    pub client_identity: bool,
    /// Whether the provider writes its Cloudflare cookie jar back to disk
    /// when it is dropped. The jar is still read at construction either
    /// way. `false` is the posture of a read-only command, which must leave
    /// no cookie file behind. Default `true`.
    pub persist_cookie_jar: bool,
    /// Bedrock mantle authentication. `Some` selects the mantle lane
    /// (SigV4/bearer signing under the `bedrock-mantle` scope, no bearer
    /// `Authorization` from the provider, a no-redirect client, and no
    /// Cloudflare cookie jar). `None` (default) keeps the chatgpt-oauth /
    /// api-key behavior byte-for-byte. Resolved at the factory from a
    /// `cloud = { name = "aws", ... }` carrier.
    #[cfg(feature = "bedrock")]
    pub mantle: Option<MantleAuth>,
}

impl std::fmt::Debug for OpenAiResponsesConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Hand-rolled Debug elides the auth source so a derived
        // `{:?}` on the config (or any struct embedding it) can never
        // print the bearer/JWT. `StaticToken`'s own Debug already
        // redacts; this is the second line of defense mirroring
        // `AnthropicApiConfig`.
        let mut d = f.debug_struct("OpenAiResponsesConfig");
        d.field("id", &self.id)
            .field("auth", &"[REDACTED]")
            // Presence only: the account id names the ChatGPT account;
            // keep its value out of logs.
            .field("account_id", &self.account_id.is_some())
            .field("base_url", &self.base_url)
            .field("auth_kind", &self.auth_kind)
            .field("header_extras_len", &self.header_extras.len())
            .field("user_agent", &self.user_agent)
            // Presence only: the session_id ties requests to one logical
            // session; treat it as sensitive so its value never enters logs.
            .field("session_id", &self.session_id.is_some())
            // Presence only: the installation-id is a stable machine
            // fingerprint; keep its value out of logs.
            .field("installation_id", &self.installation_id.is_some())
            .field("client_identity", &self.client_identity)
            .field("persist_cookie_jar", &self.persist_cookie_jar);
        // Mantle lane presence + its own redacting Debug (region + auth
        // shape only, never credential material).
        #[cfg(feature = "bedrock")]
        d.field("mantle", &self.mantle);
        d.finish()
    }
}

impl OpenAiResponsesConfig {
    /// Construct with a static bearer string. The token is wrapped in
    /// `StaticToken` so the provider's resolution call site is uniform
    /// across static and managed sources. Existing callers that pass a
    /// resolved key keep their signatures unchanged.
    pub fn new(id: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self::new_with_auth(id, Arc::new(StaticToken::new(api_key)))
    }

    /// Construct with a custom `TokenSource`. Used by the factory when
    /// wiring `oauth://<provider>` to a per-request resolver.
    pub fn new_with_auth(id: impl Into<String>, auth: Arc<dyn TokenSource>) -> Self {
        Self {
            id: id.into(),
            auth,
            account_id: None,
            base_url: "https://chatgpt.com/backend-api/codex".into(),
            auth_kind: AuthKind::ChatgptOauth,
            header_extras: Vec::new(),
            user_agent: None,
            session_id: None,
            installation_id: None,
            client_identity: false,
            persist_cookie_jar: true,
            #[cfg(feature = "bedrock")]
            mantle: None,
        }
    }
}

/// OpenAI Responses egress provider.
pub struct OpenAiResponsesProvider {
    pub(super) cfg: OpenAiResponsesConfig,
    pub(super) client: Client,
    /// Per-provider codex window-id (UUIDv4), generated once in `new()`
    /// and reused on every ChatgptOauth request as the
    /// `x-codex-window-id` header. Stable for the life of this provider
    /// instance so a single logical session keeps one window-id; a
    /// router rebuild (hot-reload) mints a fresh one, which is
    /// acceptable for the operator-driven header_extras model.
    window_id: String,
    /// Cloudflare cookie jar shared with the reqwest client. `Arc`d so
    /// the provider can persist the jar to disk on Drop while reqwest
    /// continues to read / write through it on every request. `None`
    /// when the persistence path cannot be resolved (no `HOME` and no
    /// `ROUTECTL_COOKIE_FILE` set, or `HOME` is empty). An empty
    /// `ROUTECTL_COOKIE_FILE` falls through to the HOME-based default
    /// path -- it does NOT disable persistence.
    cookie_jar: Option<Arc<reqwest_cookie_store::CookieStoreMutex>>,
    /// Persistence path for `cookie_jar`. Resolved at construction so
    /// Drop can save without re-reading env vars (Drop runs late and
    /// env mutations during teardown are race-prone).
    cookie_path: Option<std::path::PathBuf>,
    /// Conversation-identity row for this provider's host and egress kind,
    /// resolved once in `new()` after the Mantle override.
    pub(super) identity_row: Option<&'static Row>,
}

impl OpenAiResponsesProvider {
    /// Build a provider from its configuration.
    ///
    /// A config carrying a `mantle` block is a Bedrock Mantle provider
    /// whatever its `auth_kind` says: `auth_kind` is set to `BedrockMantle`
    /// and `client_identity` cleared here, so the request translation's
    /// Mantle withholds and the signing transport can never disagree about
    /// the lane, and no codex identity rides an AWS-signed request.
    pub fn new(cfg: OpenAiResponsesConfig) -> Self {
        Self::build(cfg, cookies::default_cookie_path)
    }

    /// [`Self::new`] with the cookie jar at `cookie_path` instead of the
    /// default path (`ROUTECTL_COOKIE_FILE`, else the config folder), so a
    /// test reads and writes only a scratch jar it owns: the environment is
    /// never consulted. The jar is still written back on drop only when
    /// `persist_cookie_jar` is set, and a Mantle config still carries no jar.
    #[cfg(any(test, feature = "test-utils"))]
    #[must_use]
    pub fn new_with_cookie_path_for_tests(
        cfg: OpenAiResponsesConfig,
        cookie_path: std::path::PathBuf,
    ) -> Self {
        Self::build(cfg, || Some(cookie_path))
    }

    #[cfg_attr(not(feature = "bedrock"), allow(unused_mut))]
    fn build(
        mut cfg: OpenAiResponsesConfig,
        cookie_path: impl FnOnce() -> Option<std::path::PathBuf>,
    ) -> Self {
        #[cfg(feature = "bedrock")]
        if cfg.mantle.is_some() {
            cfg.auth_kind = AuthKind::BedrockMantle;
            cfg.client_identity = false;
        }
        let identity_row =
            conversation_identity::row_for(&cfg.base_url, cfg.auth_kind.egress_kind());
        let ua = cfg
            .user_agent
            .clone()
            .or_else(|| cfg.client_identity.then(auth::default_user_agent));
        let ua = ua.as_deref();

        // Mantle lane: a signed POST must never be auto-followed across a
        // 3xx -- replaying the SigV4 signature against a redirected host
        // always fails, and a redirect on this lane is an upstream fault to
        // surface, not to chase. The Cloudflare cookie jar is a chatgpt.com
        // concern with no meaning here, so this lane carries neither the jar
        // nor a persistence path. The first-party lanes below share the same
        // no-redirect posture (cookie-backed or not) -- see http_client.rs.
        #[cfg(feature = "bedrock")]
        if cfg.mantle.is_some() {
            let client = crate::http_client::build_no_redirect(ua, &cfg.base_url)
                .expect("reqwest no-redirect client build failed (TLS init?); fatal at startup");
            return Self {
                cfg,
                client,
                window_id: uuid::Uuid::new_v4().to_string(),
                cookie_jar: None,
                cookie_path: None,
                identity_row,
            };
        }

        // Cloudflare cookie jar (chatgpt-oauth path). Hydrate from
        // disk on construction; reqwest reads / writes through the
        // shared Arc on every request; Drop persists on shutdown.
        // Falling back to the cookie-less client when no path is
        // resolvable keeps tests / non-OAuth deploys working. Both
        // branches are no-redirect: `Authorization` and
        // `chatgpt-account-id` are not both covered by reqwest's
        // default cross-host strip list, so a followed 3xx could carry
        // the account id to an unintended host.
        let cookie_path = cookie_path();
        let (client, cookie_jar) = match cookie_path.as_deref() {
            Some(path) => {
                let jar = cookies::load_jar(path);
                let client = crate::http_client::build_with_cookie_provider(
                    ua,
                    &cfg.base_url,
                    Arc::clone(&jar),
                );
                (client, Some(jar))
            }
            None => {
                let client = crate::http_client::build_no_redirect(ua, &cfg.base_url).expect(
                    "reqwest no-redirect client build failed (TLS init?); fatal at startup",
                );
                (client, None)
            }
        };
        let cookie_path = cookie_path.filter(|_| cfg.persist_cookie_jar);
        Self {
            cfg,
            client,
            window_id: uuid::Uuid::new_v4().to_string(),
            cookie_jar,
            cookie_path,
            identity_row,
        }
    }

    /// Resolve the configured base URL's host to `addr` and trust the PEM
    /// root `ca_pem`, with no proxy, so a cross-crate test can keep an exact
    /// `https` base URL (which host-keyed egress decisions read) while a
    /// loopback TLS front answers. Only the address dialed and the trusted
    /// roots change.
    ///
    /// # Panics
    ///
    /// When the base URL has no host, `ca_pem` is not a PEM certificate, or
    /// the HTTP client cannot be built.
    #[cfg(feature = "test-utils")]
    #[must_use]
    pub fn with_host_resolved_to_and_root_ca_for_tests(
        mut self,
        addr: std::net::SocketAddr,
        ca_pem: &[u8],
    ) -> Self {
        self.client = crate::http_client::resolved_client_for_tests(
            &self.cfg.base_url,
            self.cfg.user_agent.as_deref(),
            addr,
            ca_pem,
        );
        self
    }

    /// The base URL as configured; `None` on the mantle lane, whose address
    /// routectl derives from the region.
    pub(super) fn configured_base(&self) -> Option<&str> {
        (!self.is_mantle()).then_some(self.cfg.base_url.as_str())
    }

    /// URL for the `/responses` endpoint. ChatgptOauth talks to the
    /// `backend-api/codex` surface; api-key talks to `/v1/responses`
    /// directly. The base_url already encodes the difference -- we
    /// just append `/responses`.
    pub(super) fn responses_url(&self) -> String {
        format!("{}/responses", self.cfg.base_url.trim_end_matches('/'))
    }

    /// SigV4/bearer-sign a built request in place on the mantle lane; a
    /// no-op on the first-party lane. Signing runs AFTER the request is
    /// fully built (method, URL, headers, body bytes) and BEFORE any
    /// header trace or execute, so the trace shows the real auth header
    /// and the signed input matches the transmitted bytes.
    #[cfg(feature = "bedrock")]
    pub(super) async fn sign_mantle(&self, request: &mut reqwest::Request) -> Result<()> {
        if let Some(mantle) = self.cfg.mantle.as_ref() {
            crate::mantle::sign(request, &mantle.creds, &mantle.region).await?;
        }
        Ok(())
    }

    /// True when this provider egresses on the Bedrock mantle lane. Always
    /// `false` in a build without the `bedrock` feature. When true,
    /// `cfg.auth_kind` is `BedrockMantle` (see [`Self::new`]).
    pub(super) const fn is_mantle(&self) -> bool {
        #[cfg(feature = "bedrock")]
        {
            self.cfg.mantle.is_some()
        }
        #[cfg(not(feature = "bedrock"))]
        {
            false
        }
    }

    /// The credential lane a rejection on this provider was answered on:
    /// the ChatGPT-subscription Codex backend, off the Mantle endpoint.
    pub(super) const fn credential_lane(&self) -> Option<CredentialLane> {
        if self.cfg.auth_kind.is_codex_lane() && !self.is_mantle() {
            Some(CredentialLane::ChatgptOAuth)
        } else {
            None
        }
    }

    /// Record the mantle lane context (`lane`, `auth_mode`, `region`) on
    /// the current tracing span so every event within it -- including the
    /// shared upstream-failure WARN -- carries the lane fields. A no-op on
    /// the first-party lane, where the span's `Empty` fields stay unset
    /// and never render.
    #[cfg(feature = "bedrock")]
    pub(super) fn record_mantle_span_fields(&self) {
        if let Some(mantle) = self.cfg.mantle.as_ref() {
            let span = tracing::Span::current();
            span.record("lane", crate::mantle::MANTLE_SERVICE);
            span.record("auth_mode", mantle.auth_mode());
            span.record("region", mantle.region.as_str());
        }
    }

    /// The request headers for one send. Bearer, `ChatGPT-Account-Id`,
    /// `session-id` and the residency header all come from `credential`, one read of the token
    /// source: when it carries a stored login's identity, that identity
    /// replaces the account and session the config was built with, so a
    /// request never pairs a new login's bearer with an earlier login's
    /// identity.
    pub(super) fn build_headers(
        &self,
        rb: reqwest::RequestBuilder,
        req: &ChatRequest,
        credential: &Credential,
    ) -> Result<reqwest::RequestBuilder> {
        let (account_id, session_id) = match &credential.identity {
            Some(identity) => (
                identity.account_id.as_deref(),
                identity.session_id.as_deref(),
            ),
            None => (
                self.cfg.account_id.as_deref(),
                self.cfg.session_id.as_deref(),
            ),
        };
        let mut rb = auth::apply(rb, &self.cfg, &credential.token, account_id)?;

        // Build a per-request HeaderMap so the generated codex identity
        // headers (below) can OVERRIDE any same-named header_extras
        // entry. reqwest's `RequestBuilder::header()` APPENDS on
        // collision; `HeaderMap::insert` replaces. The insertion order
        // encodes the override precedence (later wins):
        //   1. compiled codex identity defaults (client identity only)
        //   2. operator header_extras (overrides matching defaults)
        //   3. per-request / per-provider UUIDs (always win)
        let mut header_map = reqwest::header::HeaderMap::new();

        // Compiled codex identity defaults, sent only when the provider
        // presents the codex client identity. The header_extras loop below
        // OVERRIDES any matching key.
        if self.cfg.client_identity {
            for (k, v) in routectl_core::identity::codex::default_identity_headers() {
                crate::http_client::insert_header(&mut header_map, &self.cfg.id, k, v);
            }
            if let Some(region) = login_residency(&credential.token) {
                header_map.insert(RESIDENCY_HEADER_NAME, region);
            }
            // Stable per-credential id minted at login; ties requests to
            // one logical session. Inserted in the defaults phase (before
            // the header_extras loop) so an operator `header_extras` entry
            // for `session-id` still wins, and omitted when the credential
            // carries none. Value never logged.
            if let Some(sid) = session_id {
                crate::http_client::insert_header(&mut header_map, &self.cfg.id, "session-id", sid);
            }
            // Persistent per-installation id, resolved once by the factory.
            // Inserted in the defaults phase (before the header_extras loop)
            // so an operator `header_extras` entry for
            // `x-codex-installation-id` still wins, and omitted when the
            // factory could not resolve one. Value never logged.
            if let Some(iid) = &self.cfg.installation_id {
                crate::http_client::insert_header(
                    &mut header_map,
                    &self.cfg.id,
                    "x-codex-installation-id",
                    iid,
                );
            }
        }

        // Prefer the router-composed map (provider + model merged at
        // dispatch) if present; fall back to `self.cfg.header_extras`
        // for library consumers that built the provider directly.
        let source = crate::http_client::effective_header_extras(
            &self.cfg.header_extras,
            req.routectl_internal.header_extras.as_ref(),
        );
        crate::http_client::apply_header_extras(&mut header_map, &source, &self.cfg.id, &[]);

        // With the codex client identity, inject the per-request and
        // per-provider codex identity headers. These OVERRIDE any
        // same-named header_extras entry (HeaderMap::insert replaces):
        //   - thread-id / x-client-request-id: one fresh UUIDv4 per
        //     request, shared between the two. Codex pairs them.
        //   - x-codex-window-id: the per-provider UUID from
        //     `self.window_id`, stable across requests on this instance.
        if self.cfg.client_identity {
            let thread_id = uuid::Uuid::new_v4().to_string();
            crate::http_client::insert_header(
                &mut header_map,
                &self.cfg.id,
                "thread-id",
                &thread_id,
            );
            crate::http_client::insert_header(
                &mut header_map,
                &self.cfg.id,
                "x-client-request-id",
                &thread_id,
            );
            crate::http_client::insert_header(
                &mut header_map,
                &self.cfg.id,
                "x-codex-window-id",
                &self.window_id,
            );
        }

        if !header_map.is_empty() {
            rb = rb.headers(header_map);
        }
        Ok(rb)
    }
}

/// Persist the Cloudflare cookie jar on provider teardown so the next
/// process boot does not pay the Cloudflare challenge cost from a
/// cold cache. Soft-fail on I/O error -- a missing or unwritable
/// persistence path must not poison shutdown.
///
/// Implementation note: `cookies::save_jar` is blocking file I/O.
/// Performing it directly in `drop` blocks whichever async executor
/// thread holds the last `Arc` reference -- a problem on hot-reload
/// where the router rebuilds providers in place while the runtime is
/// live. Instead we detect a live Tokio runtime via
/// `Handle::try_current()` and delegate to `spawn_blocking` (a
/// best-effort fire-and-forget task on the blocking thread pool). When
/// no runtime is present (test teardown, synchronous shutdown before
/// the executor starts), we skip the save with a DEBUG rather than
/// block the calling thread.
impl Drop for OpenAiResponsesProvider {
    fn drop(&mut self) {
        // Take ownership so the values can be moved into the closure.
        let jar = match self.cookie_jar.take() {
            Some(j) => j,
            None => return,
        };
        let path = match self.cookie_path.take() {
            Some(p) => p,
            None => return,
        };
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                // Fire-and-forget: the JoinHandle is dropped; the task
                // runs to completion on the blocking thread pool even
                // after the provider is gone.
                handle.spawn_blocking(move || {
                    if let Err(e) = cookies::save_jar(&jar, &path) {
                        tracing::debug!(
                            path = %path.display(),
                            error = %e,
                            "openai-responses: cookie jar persist failed; continuing"
                        );
                    }
                });
            }
            Err(_) => {
                // No runtime available (test teardown, sync shutdown).
                // Skip rather than block the calling thread. The next
                // boot will start with a cold jar, which is acceptable.
                tracing::debug!(
                    "openai-responses: no tokio runtime in Drop; skipping cookie jar persist (best-effort)"
                );
            }
        }
    }
}
