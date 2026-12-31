//! Anthropic provider construction, auth-kind resolution, and header plumbing.

use std::sync::Arc;

use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use routectl_core::identity::anthropic as beta_flags;
use routectl_core::identity::anthropic::{is_anthropic_api_host, is_anthropic_api_https_base};
use routectl_core::{ChatRequest, Result, StaticToken, TokenSource, sanitize_for_log};

use super::cloak::{self, CloakConfig};
use super::{context_management, ratelimit_unified};
#[cfg(feature = "bedrock")]
use crate::mantle::MantleAuth;

/// How the provider authenticates to the Anthropic Messages API.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum AuthKind {
    /// Standard `x-api-key: <key>` header. Default for `sk-ant-api03-...` keys.
    #[default]
    ApiKey,
    /// OAuth bearer for subscription tokens (e.g. Claude Code's
    /// `sk-ant-oat01-...` access token). Sends `Authorization: Bearer <key>`.
    /// The required `anthropic-beta: oauth-2025-04-20` gate is auto-injected
    /// via the pinned beta floor in `build_headers` for the
    /// api.anthropic.com surface -- no manual `extra_headers` needed.
    OauthBearer,
}

/// Configuration for an anthropic-api egress provider.
#[derive(Clone)]
pub struct AnthropicApiConfig {
    /// Provider identifier used in tracing and log fields.
    pub id: String,
    /// Source of the bearer/API-key token. For env/file/literal
    /// secret refs, this is a `StaticToken` resolved once at
    /// construction. For `oauth://<provider>` refs, the factory
    /// passes a `ManagedToken` impl that re-resolves through
    /// `SecretStore::get` per request -- so token rotation in
    /// `~/.config/routectl/credentials.json` is picked up live
    /// without restarting routectl.
    pub auth: Arc<dyn TokenSource>,
    /// Base URL of the upstream Messages API.
    pub base_url: String,
    /// Value sent in the `anthropic-version` header.
    pub anthropic_version: String,
    /// Selects the authentication scheme used to present the token.
    pub auth_kind: AuthKind,
    /// Provider-level extra HTTP headers (renamed from `extra_headers`
    /// in v0.6.0). The router's dispatch layer merges this with the
    /// per-model `header_extras` before reaching the egress (see
    /// `Router::merge_header_extras`). Use this to declare
    /// vendor-required headers; `anthropic-beta` flags are
    /// composed dynamically (see `build_headers`).
    pub header_extras: Vec<(String, String)>,
    /// Override the User-Agent on outbound requests. Useful for IAM
    /// policies that gate access on `aws:UserAgent` (e.g. Claude Code's
    /// Bedrock role). `None` keeps reqwest's default UA.
    pub user_agent: Option<String>,
    /// Strict allowlist of inbound `x-claude-code-*` header names the
    /// egress is permitted to forward upstream. The Anthropic ingress
    /// greedy-captures the whole namespace into
    /// `req.routectl_internal.claude_code_headers`; this list is the
    /// operator's filter to pick which captured names actually go to
    /// api.anthropic.com. Empty (default) drops every captured header --
    /// secure-by-default for new providers. Names match
    /// case-insensitively. Values not on the list are dropped at the
    /// egress for defense-in-depth (the ingress capture remains
    /// namespace-bounded so debug surface stays useful even when the
    /// allowlist is empty).
    pub forward_client_headers: Vec<String>,
    /// When true, routectl emulates Anthropic's context-management-2025-06-27
    /// beta server-side for this provider. Set this for non-Anthropic
    /// anthropic-api providers (e.g. DeepSeek's /anthropic surface) that do
    /// not honor the beta natively. Default false: routectl forwards the body
    /// verbatim and the real Anthropic server handles the beta itself.
    pub context_management: bool,
    /// Stable per-credential Claude Code session id, stamped as the
    /// `x-claude-code-session-id` header on the OauthBearer
    /// api.anthropic.com surface. `Some` only when the provider's
    /// `oauth://anthropic` credential carries a session_id minted at
    /// login; resolved once at build time via
    /// `SecretStore::peek_session_id`. `None` for ApiKey providers, a
    /// non-Anthropic base, or a credential that has none -- in every
    /// such case `build_headers` stamps no session-id header.
    pub session_id: Option<String>,
    /// Opt-in OAuth-cloak configuration. `CloakConfig::default()` (mode
    /// `auto`, no strict mode) leaves the egress behavior identical to the
    /// always-on `mcp_` normalization -- zero config change for existing
    /// operators. Threaded into `cloak_body` to gate the mode.
    pub cloak: CloakConfig,
    /// True only for a provider entry configured
    /// `credential = "forwarded"` (set by the factory from the entry's
    /// credential). Gates the WIRE
    /// choke point: a captured `forwarded_bearer` is consumed ONLY when
    /// this is true (in addition to the existing bearer-present +
    /// anthropic-host legs). Default `false` -- an own-creds provider
    /// never consumes a floating forwarded bearer, even one captured for
    /// a sibling forwarded provider on the same router.
    pub use_forwarded_bearer: bool,
    /// Whether this provider presents the Claude Code client identity: the
    /// Stainless header pack, the Claude Code User-Agent, the session and
    /// client request ids, the cloak body transforms, the billing re-sign
    /// and the Claude Code beta floor. The caller decides it; the provider
    /// never infers it from the auth kind or the host. Default `false`. It
    /// never applies on the forwarded leg, where the client's own identity
    /// ships verbatim. How the credential is sent (the OAuth gate beta, the
    /// OAuth scope lane) follows `auth_kind` and the host, not this flag.
    pub client_identity: bool,
    /// Bedrock mantle authentication. `Some` selects the mantle lane
    /// (SigV4/bearer signing under the `bedrock-mantle` scope, no
    /// first-party `x-api-key`/Claude-Code plumbing, a no-redirect
    /// client). `None` (default) keeps the first-party api.anthropic.com
    /// behavior byte-for-byte. Resolved at the factory from a
    /// `cloud = { name = "aws", ... }` carrier.
    #[cfg(feature = "bedrock")]
    pub mantle: Option<MantleAuth>,
}

impl std::fmt::Debug for AnthropicApiConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Hand-rolled Debug elides the auth source (its own Debug
        // already redacts, but this saves one round-trip if a
        // future TokenSource impl ever leaks).
        let mut d = f.debug_struct("AnthropicApiConfig");
        d.field("id", &self.id)
            .field("auth", &"[REDACTED]")
            .field("base_url", &self.base_url)
            .field("anthropic_version", &self.anthropic_version)
            .field("auth_kind", &self.auth_kind)
            .field("header_extras_len", &self.header_extras.len())
            .field("user_agent", &self.user_agent)
            .field(
                "forward_client_headers",
                &format!("[{} entries]", self.forward_client_headers.len()),
            )
            .field("context_management", &self.context_management)
            // Presence only: the session_id ties requests to one logical
            // session; treat as sensitive so its value never enters logs.
            .field("session_id", &self.session_id.is_some())
            .field("cloak_mode", &self.cloak.mode)
            .field("cloak_strict_mode", &self.cloak.strict_mode)
            .field("use_forwarded_bearer", &self.use_forwarded_bearer)
            .field("client_identity", &self.client_identity);
        // Mantle lane presence + its own redacting Debug (region + auth
        // shape only, never credential material).
        #[cfg(feature = "bedrock")]
        d.field("mantle", &self.mantle);
        d.finish()
    }
}

impl AnthropicApiConfig {
    /// Construct with a static API-key string. The token is wrapped
    /// in `StaticToken` so the provider's resolution call site is
    /// uniform across static and managed sources. Existing callers
    /// (tests, in-tree builders) that pass `"sk-ant-..."` keep their
    /// signatures unchanged.
    pub fn new(id: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self::new_with_auth(id, Arc::new(StaticToken::new(api_key)))
    }

    /// Construct with a custom `TokenSource`. Used by the factory
    /// when wiring `oauth://<provider>` to a per-request resolver.
    pub fn new_with_auth(id: impl Into<String>, auth: Arc<dyn TokenSource>) -> Self {
        Self {
            id: id.into(),
            auth,
            base_url: "https://api.anthropic.com".into(),
            anthropic_version: "2023-06-01".into(),
            auth_kind: AuthKind::ApiKey,
            header_extras: Vec::new(),
            user_agent: None,
            forward_client_headers: Vec::new(),
            context_management: false,
            session_id: None,
            cloak: CloakConfig::default(),
            use_forwarded_bearer: false,
            client_identity: false,
            #[cfg(feature = "bedrock")]
            mantle: None,
        }
    }
}

/// Beta-decision context computed by `build_headers` on the OauthBearer +
/// api.anthropic.com own-token lane. Carries just enough of the beta-gating
/// decision to diagnose a beta-caused 4xx (e.g. a model-gated beta the
/// upstream rejects) without enabling full header tracing. Every field is a
/// BOUNDED boolean or enum derived from the FINAL composed beta set and the
/// FINAL wire body -- never a raw beta string and never body content, so an
/// untrusted caller value can not reach the log through here.
///
/// The four pass-through booleans (`has_context_1m_beta`,
/// `has_mid_conversation_system_beta`, `has_advisor_tool_beta`,
/// `has_thinking_token_count_beta`) name flags the 9-entry floor
/// deliberately excludes, so a `true` pinpoints a caller- or
/// operator-supplied beta rather than floor contamination.
///
/// `has_oauth_beta` reports PRESENCE of `oauth-2025-04-20` on egress, not
/// whether routectl inserted it -- a client that sent the beta itself reads
/// `true` just like a router-minted one, since a triage reader needs to know
/// what reached the wire, not which party put it there.
#[derive(Debug, Clone, Copy)]
pub(super) struct BetaDecision {
    pub(super) is_non_cc: bool,
    pub(super) forwarded_leg: bool,
    pub(super) cloak_mode: cloak::CloakMode,
    pub(super) has_oauth_beta: bool,
    pub(super) has_context_1m_beta: bool,
    pub(super) has_context_management_beta: bool,
    pub(super) has_mid_conversation_system_beta: bool,
    pub(super) has_advisor_tool_beta: bool,
    pub(super) has_thinking_token_count_beta: bool,
    pub(super) has_effort_beta: bool,
    pub(super) body_has_effort: bool,
}

/// The single three-way WIRE gate shared by both consumers of the forwarded
/// bearer (`resolve_effective_token` and the `build_headers` forwarded leg):
/// the forwarded credential is used EXACTLY when the provider entry was
/// explicitly configured `credential = "forwarded"`, a captured
/// bearer is present on this request, AND the base URL is
/// `https://api.anthropic.com` (exact host, no userinfo, no port). Any one leg false means "not the forwarded path" --
/// in particular an own-mode provider (`use_forwarded_bearer` false) never
/// consumes a floating bearer captured for a sibling forwarded provider on
/// the same router. Pure and host-check-free of any live network state so
/// its full matrix is unit-testable without a live host (host-pinned egress
/// itself cannot be driven through wiremock).
pub(super) fn should_use_forwarded_bearer(
    use_forwarded_bearer: bool,
    has_bearer: bool,
    base_url: &str,
) -> bool {
    use_forwarded_bearer && has_bearer && is_anthropic_api_https_base(base_url)
}

/// Union the single OAuth gate flag into an under-composition beta set,
/// deduplicated through `seen`. Appended rather than inserted in place so the
/// composed order stays exactly the order the wire carries.
fn union_oauth_gate_beta(seen: &mut std::collections::BTreeSet<String>, betas: &mut Vec<String>) {
    let oauth_beta = routectl_core::identity::anthropic::OAUTH_ANTHROPIC_BETA;
    if seen.insert(oauth_beta.to_string()) {
        betas.push(oauth_beta.to_string());
    }
}

/// Union the pinned Claude Code beta floor into an under-composition beta set,
/// deduplicated through `seen`, in the floor's own declaration order.
fn union_claude_code_beta_floor(
    seen: &mut std::collections::BTreeSet<String>,
    betas: &mut Vec<String>,
) {
    for flag in routectl_core::identity::anthropic::default_claude_code_anthropic_betas() {
        if seen.insert((*flag).to_string()) {
            betas.push((*flag).to_string());
        }
    }
}

/// anthropic-api Messages egress provider.
pub struct AnthropicApiProvider {
    pub(super) cfg: AnthropicApiConfig,
    pub(super) client: Client,
    pub(super) thinking_cache: std::sync::Arc<std::sync::RwLock<context_management::ThinkingCache>>,
    /// Stable Claude Code identity minted once per provider instance.
    /// `Some` only when `cfg.client_identity` is set; `None` otherwise. The
    /// minted `session_id` (which prefers `cfg.session_id`) drives the
    /// `x-claude-code-session-id` header, and the device/account fields
    /// feed the minted metadata `user_id` on the non-CC cloak path.
    identity: Option<cloak::ClaudeCodeIdentity>,
    /// Last-seen `anthropic-ratelimit-unified-representative-claim` for
    /// this provider instance. Drives the once-per-flip overage log:
    /// steady state is silent, a flip into "overage" warns, a flip back
    /// out informs. Concurrent requests share one instance, so the state
    /// is mutex-guarded. `None` means no unified-family response has been
    /// observed yet.
    last_representative_claim: std::sync::Mutex<Option<String>>,
}

/// FORWARDING TRANSPARENCY CONTRACT
///
/// On the forwarded (pure-proxy) leg -- `forwarded_leg(req) == true`, the
/// three-way pin of `use_forwarded_bearer` + a captured bearer + the
/// api.anthropic.com host -- the egress is a BYTE-TRANSPARENT forwarder of the
/// client's request. The following body/header mutations MUST NOT run on that
/// leg, so the client's real bytes and fingerprint reach Anthropic verbatim:
///
///   1. `cloak_body` (billing strip, identity stamp, tool-name normalization),
///   2. `resign_cch_in_place` (the billing-checksum re-sign),
///   3. the minted OAuth/Claude-Code beta-floor injection, the
///      capability-driven beta unions, and the withheld-beta filter over the
///      client's own flags (the anthropic-beta HEADER).
///
/// The predicate is always derived via the single `forwarded_leg` helper --
/// self-gating inside `cloak_body`, and a local computed at the top of each
/// dispatch method -- and every new body-mutation site added here MUST carry
/// the `!forwarded_leg` gate. Own mode (`forwarded_leg(req) == false`) behavior
/// is byte-for-byte unchanged by this contract.
impl AnthropicApiProvider {
    /// Build a provider from its configuration.
    ///
    /// `client_identity` is cleared on a Bedrock Mantle config and on a
    /// forwarded-bearer config, whatever the caller set: neither the
    /// AWS-signed lane nor the client's own forwarded credential is the
    /// Claude Code client routectl presents.
    pub fn new(mut cfg: AnthropicApiConfig) -> Self {
        if cfg.use_forwarded_bearer || mantle_configured(&cfg) {
            cfg.client_identity = false;
        }
        let ua = resolve_user_agent(cfg.user_agent.as_deref(), cfg.client_identity);
        // Both the mantle and first-party lanes use a no-redirect client.
        // Mantle: a signed POST must never be auto-followed across a 3xx,
        // since replaying the SigV4 signature against a different host
        // always fails. First-party: `x-api-key` and the Claude-Code
        // identity headers are not in reqwest's default cross-host strip
        // list, so a followed 3xx from the configured host could carry
        // them to an unintended host. Either way a redirect on this lane
        // is an upstream fault to surface, not to chase.
        let client = crate::http_client::build_no_redirect(ua.as_deref(), &cfg.base_url)
            .expect("reqwest no-redirect client build failed (TLS init?); fatal at startup");
        let cap = std::num::NonZeroUsize::new(context_management::THINKING_CACHE_CAP)
            .expect("THINKING_CACHE_CAP is non-zero");
        let thinking_cache = std::sync::Arc::new(std::sync::RwLock::new(lru::LruCache::new(cap)));
        // Mint the Claude Code identity once, only when the provider
        // presents it. The minted session_id prefers cfg.session_id (the
        // login-minted value) and falls back to a fresh uuid so a
        // credential without one still presents a stable session.
        let identity = if cfg.client_identity {
            Some(cloak::ClaudeCodeIdentity::mint(cfg.session_id.as_deref()))
        } else {
            None
        };
        Self {
            cfg,
            client,
            thinking_cache,
            identity,
            last_representative_claim: std::sync::Mutex::new(None),
        }
    }

    /// Seed a thinking observation directly into the cache for integration
    /// tests that need a pre-populated cache without driving a full SSE
    /// response. Gated behind the `test-utils` Cargo feature so it is
    /// absent from production builds. Integration tests that call this
    /// must enable `--features test-utils` (or `bedrock,test-utils`).
    #[cfg(feature = "test-utils")]
    pub fn seed_thinking_for_test(
        &self,
        provider_id: &str,
        tool_use_id: &str,
        thinking: Vec<routectl_core::ReasoningDetail>,
    ) {
        context_management::snapshot_to_cache(
            &self.thinking_cache,
            provider_id,
            tool_use_id,
            thinking,
            context_management::DEFAULT_MAX_THINKING_ENTRY_BYTES,
            context_management::THINKING_CACHE_TTL,
            "test-seed",
        );
    }

    /// Resolve the configured base URL's host to `addr` instead of DNS, with
    /// no proxy, so a cross-crate test can keep a host-gated base URL (the
    /// exact Anthropic host, carrying the mock's port) while a mock answers.
    /// Only the address changes; every host-keyed decision still reads the
    /// configured base URL. The port in `addr` is ignored: the URL's applies.
    ///
    /// # Panics
    ///
    /// When the base URL has no host or the HTTP client cannot be built.
    #[cfg(feature = "test-utils")]
    pub fn with_host_resolved_to_for_tests(mut self, addr: std::net::SocketAddr) -> Self {
        self.client = self.resolved_client_for_tests(addr, None);
        self
    }

    /// [`Self::with_host_resolved_to_for_tests`], additionally trusting the
    /// PEM root certificate `ca_pem`, so a test stub can serve an `https://`
    /// base URL with a leaf that root signed. The built-in roots stay
    /// trusted alongside it.
    ///
    /// # Panics
    ///
    /// When the base URL has no host, `ca_pem` is not a PEM certificate, or
    /// the HTTP client cannot be built.
    #[cfg(feature = "test-utils")]
    pub fn with_host_resolved_to_and_root_ca_for_tests(
        mut self,
        addr: std::net::SocketAddr,
        ca_pem: &[u8],
    ) -> Self {
        let root = reqwest::Certificate::from_pem(ca_pem).expect("a PEM root certificate");
        self.client = self.resolved_client_for_tests(addr, Some(root));
        self
    }

    #[cfg(feature = "test-utils")]
    fn resolved_client_for_tests(
        &self,
        addr: std::net::SocketAddr,
        root: Option<reqwest::Certificate>,
    ) -> Client {
        let host = reqwest::Url::parse(&self.cfg.base_url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_string))
            .expect("the base URL must carry a host");
        let ua = resolve_user_agent(self.cfg.user_agent.as_deref(), self.cfg.client_identity);
        let mut builder = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .resolve(&host, addr);
        if let Some(ua) = ua {
            builder = builder.user_agent(ua);
        }
        if let Some(root) = root {
            builder = builder.add_root_certificate(root);
        }
        builder
            .build()
            .expect("reqwest client build failed for the test resolution")
    }

    /// The base URL as configured; `None` on the mantle lane, whose address
    /// routectl derives from the region.
    pub(super) fn configured_base(&self) -> Option<&str> {
        (!self.is_mantle()).then_some(self.cfg.base_url.as_str())
    }

    pub(super) fn messages_url(&self) -> String {
        format!("{}/v1/messages", self.cfg.base_url.trim_end_matches('/'))
    }

    pub(super) fn count_tokens_url(&self) -> String {
        format!(
            "{}/v1/messages/count_tokens",
            self.cfg.base_url.trim_end_matches('/')
        )
    }

    /// True when this provider egresses on the Bedrock mantle lane. On
    /// this lane the signer owns auth (no `x-api-key`), the body is
    /// serialized to signable bytes, and a no-redirect client is used.
    /// Always `false` in a build without the `bedrock` feature.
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

    /// Resolve the token to stamp as the outbound Anthropic credential,
    /// gated on the per-provider WIRE choke point.
    ///
    /// In forwarded (pure-proxy) mode the ingress captures the client's
    /// first-party claude.ai bearer onto
    /// `req.routectl_internal.forwarded_bearer`. That token is a
    /// full-scope credential and MUST reach ONLY a provider explicitly
    /// configured `credential = "forwarded"`, and even then ONLY
    /// `api.anthropic.com`. So the forwarded token becomes the effective
    /// credential EXACTLY when `should_use_forwarded_bearer` holds:
    /// `cfg.use_forwarded_bearer` is true, `forwarded_bearer` is `Some`
    /// (ingress ran in forwarded mode for this request), AND `base_url` is
    /// https on exactly `api.anthropic.com` (`is_anthropic_api_https_base`). On
    /// that path `self.cfg.auth.token()` is NOT called: the synthetic
    /// pure-proxy provider carries no live routectl credential, so
    /// resolving it would error.
    ///
    /// On every other path -- an own-mode provider (even with a floating
    /// bearer captured for a sibling forwarded provider), no captured
    /// bearer, OR a non-anthropic base -- the forwarded token is IGNORED
    /// (never even read) and the provider resolves its own token exactly
    /// as before. The raw token is never logged.
    pub(super) async fn resolve_effective_token(&self, req: &ChatRequest) -> Result<String> {
        let forwarded = req.routectl_internal.forwarded_bearer.as_ref();
        if should_use_forwarded_bearer(
            self.cfg.use_forwarded_bearer,
            forwarded.is_some(),
            &self.cfg.base_url,
        ) {
            return Ok(forwarded
                .expect("forwarded is_some checked above")
                .expose()
                .to_string());
        }
        self.cfg.auth.token().await
    }

    /// The forwarded (pure-proxy) leg predicate: the single gate consulted by
    /// every body/header mutation site (see the FORWARDING TRANSPARENCY
    /// CONTRACT on the impl). Delegates to `should_use_forwarded_bearer` so
    /// build_headers and the dispatch methods can never disagree.
    pub(super) fn forwarded_leg(&self, req: &ChatRequest) -> bool {
        should_use_forwarded_bearer(
            self.cfg.use_forwarded_bearer,
            req.routectl_internal.forwarded_bearer.is_some(),
            &self.cfg.base_url,
        )
    }

    /// The cloak LANE predicate: this request presents the Claude Code
    /// client identity, so routectl -- not the client -- owns the outbound
    /// fingerprint. True exactly when the provider was configured with
    /// `client_identity` and the request is NOT on the forwarded
    /// (pure-proxy) leg, where the client's own identity must reach
    /// Anthropic verbatim per the FORWARDING TRANSPARENCY CONTRACT. The auth
    /// kind and the host never decide it.
    ///
    /// Deliberately INDEPENDENT of `is_non_cc` and of `CloakMode`: this is
    /// the lane, not the cloak state. Sites that additionally depend on the
    /// cloak state keep their own inner gate (e.g. the pinned beta floor is
    /// `is_cloak_lane && is_non_cc`).
    pub(super) fn is_cloak_lane(&self, req: &ChatRequest) -> bool {
        self.cfg.client_identity && !self.forwarded_leg(req)
    }

    /// Whether the serialized body's billing checksum is re-signed before
    /// it is sent: only when the provider presents the Claude Code identity
    /// and the request is not on the forwarded leg, whose client checksum
    /// must reach Anthropic verbatim. The auth kind and the host never
    /// decide it.
    pub(super) const fn resigns_cch(&self, forwarded_leg: bool) -> bool {
        self.cfg.client_identity && !forwarded_leg
    }

    /// The own-OAuth credential lane: this request sends routectl's own
    /// OAuth bearer to `api.anthropic.com` (`OauthBearer` auth kind, exact
    /// host, not the forwarded leg). It decides what the credential itself
    /// requires (the OAuth gate beta and the seat's sampling rule), whether
    /// or not the provider presents the Claude Code identity.
    pub(super) fn is_own_oauth_lane(&self, req: &ChatRequest) -> bool {
        self.cfg.auth_kind == AuthKind::OauthBearer
            && is_anthropic_api_host(&self.cfg.base_url)
            && !self.forwarded_leg(req)
    }

    /// Compose the outbound headers, including the three-source
    /// `anthropic-beta` union.
    ///
    /// `wire_body` is the ASSEMBLED body this request will ship, when the
    /// caller has one. It is read ONLY to detect capability-driven beta
    /// requirements that depend on what actually lands on the wire (today:
    /// `output_config.format` -> `STRUCTURED_OUTPUTS_BETA`). The canonical
    /// `req` cannot answer that question -- the `provider_extras` merge and
    /// `reconcile_output_config_effort` reshape `output_config` after
    /// translation, so `req.response_format` is not the shipped shape. `None`
    /// means "no body-derived betas", used by callers that compose headers
    /// without an assembled body.
    pub(super) fn build_headers(
        &self,
        rb: reqwest::RequestBuilder,
        req: &ChatRequest,
        token: &str,
        wire_body: Option<&Value>,
    ) -> (reqwest::RequestBuilder, BetaDecision) {
        let mut rb = rb.header("anthropic-version", &self.cfg.anthropic_version);
        rb = match self.cfg.auth_kind {
            // Mantle lane: the SigV4/bearer signer owns auth and attaches
            // it post-build, so no `x-api-key` here (the token is empty by
            // config validation anyway). anthropic-version still stamps
            // above, and the OauthBearer-gated Claude-Code identity headers
            // / UA never fire on this ApiKey lane.
            AuthKind::ApiKey if self.is_mantle() => rb,
            AuthKind::ApiKey => rb.header("x-api-key", token),
            AuthKind::OauthBearer => rb.header("authorization", format!("Bearer {token}")),
        };

        // Forwarded (pure-proxy) leg: this request arrived carrying the
        // client's first-party bearer bound for api.anthropic.com, AND this
        // provider was explicitly configured `credential =
        // "forwarded"`. On this leg the egress is a TRANSPARENT forwarder --
        // Claude Code's REAL inbound identity (`x-stainless-*`,
        // `x-claude-code-*`, and its own `anthropic-beta` set) must reach
        // Anthropic and OVERRIDE routectl's minted cloak fingerprint. Gated
        // EXACTLY on the same three-way pin as `resolve_effective_token`
        // (`should_use_forwarded_bearer`) so the two never disagree.
        // `forwarded_bearer` is read only as a gate here -- never as a
        // header value. An own-mode provider (`use_forwarded_bearer` false)
        // never enters this branch even with a floating captured bearer, so
        // its minted fingerprint is byte-for-byte unchanged.
        let forwarded_leg = self.forwarded_leg(req);

        // Computed once here (rather than re-derived at each 4xx log site)
        // so `BetaDecision` and the floor-gating decision below always
        // agree on the same classification for this request.
        let is_non_cc = self.is_non_cc(req);

        // anthropic-beta composition. The router's dispatch-layer
        // (`Router::merge_header_extras`) is the canonical source: it
        // unions ingress `req.anthropic_beta` + provider
        // header_extras["anthropic-beta"] + model
        // header_extras["anthropic-beta"] and lands the result on
        // `req.anthropic_beta`. For direct library consumers that
        // bypass the router, the config-side
        // `header_extras["anthropic-beta"]` is the only source -- we
        // union it in here too (deduplicated) so a `cfg.header_extras
        // = [("anthropic-beta", "ctx-1m")]` works without a router.
        //
        // Client-supplied betas pass through minus the flags the router
        // withheld for this lane, so a flag routectl has never seen reaches
        // the upstream verbatim. The forwarded leg ships the client's set
        // untouched.
        let client_betas = if forwarded_leg {
            req.anthropic_beta.clone()
        } else {
            self.withhold_client_betas(req, is_non_cc)
        };
        // After the client flags and the provider-level `config_betas` floor
        // come the operator-configured model-level betas, composed by the
        // router from `[models.X] header_extras["anthropic-beta"]`. Like the
        // provider-level floor, these always ship. Empty for library
        // consumers that bypass the router.
        let mut merged_betas = crate::beta_withhold::merge_unique(
            client_betas
                .iter()
                .map(String::as_str)
                .chain(self.config_betas().split(','))
                .chain(
                    req.routectl_internal
                        .operator_betas
                        .iter()
                        .map(String::as_str),
                )
                .map(str::trim)
                .filter(|flag| !flag.is_empty())
                .map(str::to_string),
            |flag| Some(flag.as_str()),
        );
        let mut beta_seen: std::collections::BTreeSet<String> =
            merged_betas.iter().cloned().collect();

        // OAuth gate for the own OauthBearer + api.anthropic.com credential.
        // `oauth-2025-04-20` is REQUIRED for OAuth to function on
        // api.anthropic.com, so a zero-config oauth-bearer provider works
        // without the operator hand-declaring it, with or without the Claude
        // Code identity. Unioned independent of `is_non_cc` -- unlike the
        // floor below, this single flag is not a fingerprint-widening pin.
        // Composed BEFORE the context_management strip below so the
        // emulation path can still remove `context-management-2025-06-27`.
        //
        // SUPPRESSED on the forwarded leg: there the client supplies its
        // own real beta set (on `req.anthropic_beta`), which must reach
        // Anthropic verbatim rather than being widened by routectl.
        if self.is_own_oauth_lane(req) {
            union_oauth_gate_beta(&mut beta_seen, &mut merged_betas);
        }

        // Pinned Claude Code beta floor, part of the presented identity.
        // These are operator-equivalent pins (not client-requested). GATED
        // on `is_non_cc`: a genuine Claude Code client already sent its own
        // real beta set above, and force-widening it with capability betas
        // CC never asked for (e.g. `context-1m` on a haiku request) makes
        // Anthropic 400 the request. Only a non-CC client -- one routectl is
        // cloaking as Claude Code -- gets the full floor.
        if self.is_cloak_lane(req) && is_non_cc {
            union_claude_code_beta_floor(&mut beta_seen, &mut merged_betas);
        }

        // When context_management emulation is active, strip the
        // `context-management-2025-06-27` beta from the outgoing header.
        // We handle the semantics ourselves (thinking injection, body key
        // strip), so forwarding it to a non-Anthropic upstream that
        // doesn't honour the beta would cause a 400.
        if self.cfg.context_management {
            merged_betas.retain(|b| b != context_management::CONTEXT_MANAGEMENT_BETA);
        }

        // Body-implied union, LAST: flags the shipped body itself requires
        // (structured outputs on every non-forwarded lane, effort on the
        // cloak lane), with the standing of a server requirement rather than
        // a client-opted beta, so it follows the client, operator and floor
        // unions and re-adds a flag the withhold dropped. Fires on the
        // genuine-CC path too, unlike the speculative floor: it fires only
        // when the body demonstrably carries the gated field.
        //
        // SUPPRESSED on the forwarded leg (its lane implies nothing): the
        // client's own beta set must reach Anthropic verbatim per the
        // FORWARDING TRANSPARENCY CONTRACT, and the client owns the forwarded
        // body too, so widening its fingerprint is never routectl's call.
        let implied_lane = if forwarded_leg {
            crate::beta_withhold::BetaLane::AnthropicApiForwarded
        } else if self.is_cloak_lane(req) {
            crate::beta_withhold::BetaLane::AnthropicApiCloak
        } else {
            crate::beta_withhold::BetaLane::AnthropicApi
        };
        let body_implied: Vec<String> = wire_body
            .and_then(serde_json::Value::as_object)
            .map(|body| {
                crate::beta_withhold::union_body_implied_betas(
                    body,
                    implied_lane,
                    &mut merged_betas,
                )
            })
            .unwrap_or_default()
            .into_iter()
            .map(str::to_string)
            .collect();

        // Display-vs-redaction conflict, after every union so the flag is
        // removed whichever source contributed it. Suppressed on the
        // forwarded leg: the client's beta set reaches Anthropic verbatim
        // per the FORWARDING TRANSPARENCY CONTRACT.
        if !forwarded_leg && let Some(body) = wire_body {
            super::extras::drop_redact_beta_for_display(&self.cfg.id, body, &mut merged_betas);
        }

        crate::beta_withhold::deposit_beta_assembly(
            req,
            self.beta_floor(req, is_non_cc),
            body_implied,
            |flag| merged_betas.iter().any(|b| b == flag),
        );

        // Snapshot the FINAL composed beta set (post context_management
        // strip, post capability unions) so the decision context reflects
        // what actually egresses, not an intermediate union. Bounded
        // booleans only -- the raw beta strings are caller-influenced and
        // never enter the diagnostics.
        let has_beta = |flag: &str| merged_betas.iter().any(|b| b == flag);
        let has_oauth_beta = has_beta(routectl_core::identity::anthropic::OAUTH_ANTHROPIC_BETA);
        let has_context_1m_beta = has_beta(beta_flags::CONTEXT_1M_BETA);
        let has_context_management_beta = has_beta(context_management::CONTEXT_MANAGEMENT_BETA);
        let has_mid_conversation_system_beta = has_beta(beta_flags::MID_CONVERSATION_SYSTEM_BETA);
        let has_advisor_tool_beta = has_beta(beta_flags::ADVISOR_TOOL_BETA);
        let has_thinking_token_count_beta = has_beta(beta_flags::THINKING_TOKEN_COUNT_BETA);
        let has_effort_beta = has_beta(beta_flags::EFFORT_BETA);
        let body_has_effort = wire_body.is_some_and(super::extras::body_has_output_config_effort);

        if !merged_betas.is_empty() {
            rb = rb.header("anthropic-beta", merged_betas.join(","));
        }

        // Build a per-request HeaderMap for `header_extras` and
        // forwarded client headers. We want one collision policy:
        // FORWARDED CLIENT HEADERS WIN OVER `header_extras` on the
        // same lowercase name. Rationale: the operator opted into
        // client passthrough for that specific name via
        // `forward_client_headers`; the client value is more specific
        // than the operator's static `header_extras` default.
        //
        // reqwest's `RequestBuilder::header()` APPENDS rather than
        // overrides on collision (see `header_sensitive` ->
        // `headers_mut().append(...)` in reqwest 0.12). To express
        // "client wins", we build a HeaderMap explicitly: insert
        // header_extras first, then INSERT (overriding) the client
        // headers on top, then call `rb.headers(map)` ONCE, which
        // uses `replace_headers` semantics (entries in `src` replace
        // entries in `dst` keyed by the same name).
        let mut header_map = reqwest::header::HeaderMap::new();

        // Minted Claude Code identity: the compiled Stainless SDK header
        // pack plus the session id and client request id. Emitted only on
        // the cloak lane, so a provider not configured with
        // `client_identity` never receives the fingerprint whatever its
        // auth kind or host. Inserted FIRST so the header_extras loop below
        // OVERRIDES any matching key (HeaderMap::insert replaces). Note
        // `anthropic-beta` is NOT among these -- it is composed above.
        if self.is_cloak_lane(req) {
            for (k, v) in routectl_core::identity::anthropic::default_claude_code_identity_headers()
            {
                crate::http_client::insert_header(&mut header_map, &self.cfg.id, k, v);
            }
            self.stamp_claude_code_session_identity(&mut header_map);
        }

        // Prefer the router-composed map for non-beta headers; fall
        // back to `self.cfg.header_extras` for library consumers.
        let source = crate::http_client::effective_header_extras(
            &self.cfg.header_extras,
            req.routectl_internal.header_extras.as_ref(),
        );
        // `anthropic-beta` is list-valued and composed above from the
        // ingress + provider + model union, so it is skipped here.
        crate::http_client::apply_header_extras(
            &mut header_map,
            &source,
            &self.cfg.id,
            &["anthropic-beta"],
        );

        // Forward inbound X-Claude-Code-* headers per the operator's
        // allowlist. The ingress greedy-captures the whole namespace;
        // this step filters down to operator-blessed names. Empty list
        // = drop all, which is the secure-by-default posture for new
        // providers. Client values OVERRIDE any header_extras entry
        // with the same name (see comment above).
        if !self.cfg.forward_client_headers.is_empty() {
            for (name, val) in &req.routectl_internal.claude_code_headers {
                let lc = name.to_ascii_lowercase();
                if self
                    .cfg
                    .forward_client_headers
                    .iter()
                    .any(|n| n.eq_ignore_ascii_case(&lc))
                {
                    crate::http_client::insert_header(
                        &mut header_map,
                        &self.cfg.id,
                        name.as_str(),
                        val.as_str(),
                    );
                }
            }
        }

        // Forwarded (pure-proxy) leg: present the CLIENT's real identity so
        // Anthropic sees the genuine Claude Code fingerprint. Inserted LAST
        // so it OVERRIDES the minted defaults, the minted session id, and
        // any `header_extras` stamped above (HeaderMap::insert replaces).
        //
        //   - `x-stainless-*`: the client's captured Stainless fingerprint
        //     (dedicated `stainless_headers` carrier) replaces the minted
        //     `default_claude_code_identity_headers` values.
        //   - `x-claude-code-*`: forwarded TRANSPARENTLY (the whole captured
        //     set, allowlist-free) -- the client IS Claude Code on this leg,
        //     so its real session id replaces the minted one.
        //
        // Own mode never reaches here (`forwarded_leg` is false), so its
        // minted fingerprint + `forward_client_headers` allowlist behavior
        // is byte-for-byte unchanged.
        if forwarded_leg {
            for (name, val) in &req.routectl_internal.stainless_headers {
                crate::http_client::insert_header(&mut header_map, &self.cfg.id, name, val);
            }
            for (name, val) in &req.routectl_internal.claude_code_headers {
                crate::http_client::insert_header(&mut header_map, &self.cfg.id, name, val);
            }
        }

        if !header_map.is_empty() {
            rb = rb.headers(header_map);
        }
        let decision = BetaDecision {
            is_non_cc,
            forwarded_leg,
            cloak_mode: self.cfg.cloak.mode,
            has_oauth_beta,
            has_context_1m_beta,
            has_context_management_beta,
            has_mid_conversation_system_beta,
            has_advisor_tool_beta,
            has_thinking_token_count_beta,
            has_effort_beta,
            body_has_effort,
        };
        (rb, decision)
    }

    /// The provider-level `header_extras["anthropic-beta"]` value, or `""`.
    fn config_betas(&self) -> &str {
        self.cfg
            .header_extras
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("anthropic-beta"))
            .map_or("", |(_, v)| v.as_str())
    }

    /// The flags this egress itself adds to the header for `req`: the
    /// provider and operator pins, the OAuth gate on the own-OAuth lane, and
    /// on the cloak lane (for a non-CC request) the pinned Claude Code floor.
    /// A client flag in this set is never withheld, so it keeps its client
    /// position.
    fn beta_floor(&self, req: &ChatRequest, is_non_cc: bool) -> Vec<String> {
        let mut floor: Vec<String> = self
            .config_betas()
            .split(',')
            .chain(
                req.routectl_internal
                    .operator_betas
                    .iter()
                    .map(String::as_str),
            )
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .collect();
        if self.is_own_oauth_lane(req) {
            floor.push(routectl_core::identity::anthropic::OAUTH_ANTHROPIC_BETA.to_string());
        }
        if self.is_cloak_lane(req) && is_non_cc {
            floor.extend(
                routectl_core::identity::anthropic::default_claude_code_anthropic_betas()
                    .iter()
                    .map(|f| (*f).to_string()),
            );
        }
        floor
    }

    /// The cache-marker members whose gating beta [`Self::withhold_client_betas`]
    /// withholds from `req`, by the same withheld set and floor. None on the
    /// forwarded leg, which ships the client's betas untouched.
    pub(super) fn withheld_marker_members(&self, req: &ChatRequest) -> Vec<&'static str> {
        let withheld = &req.routectl_internal.withheld_betas;
        if withheld.is_empty() || self.forwarded_leg(req) {
            return Vec::new();
        }
        crate::beta_withhold::withheld_marker_members(
            withheld,
            &self.beta_floor(req, self.is_non_cc(req)),
        )
    }

    /// The client betas minus `routectl_internal.withheld_betas`, keeping
    /// every flag in [`Self::beta_floor`]. Each withheld flag logs at debug.
    fn withhold_client_betas(&self, req: &ChatRequest, is_non_cc: bool) -> Vec<String> {
        let withheld = &req.routectl_internal.withheld_betas;
        if withheld.is_empty() {
            return req.anthropic_beta.clone();
        }
        let split = crate::beta_withhold::split_withheld(
            &req.anthropic_beta,
            |entry| Some(entry.trim()),
            withheld,
            &self.beta_floor(req, is_non_cc),
        );
        for flag in &split.dropped {
            tracing::debug!(
                provider = %self.cfg.id,
                flag = %sanitize_for_log(flag.trim()),
                "dropping beta flag withheld for this lane"
            );
        }
        split.kept
    }

    /// Stamp the two Claude Code session-identity headers into an
    /// under-construction header map.
    ///
    ///   - `x-client-request-id`: one fresh uuid per request (the upstream
    ///     pairs it with the turn).
    ///   - `x-claude-code-session-id`: the provider's effective session id (the
    ///     minted identity's `session_id`, which prefers `cfg.session_id` and
    ///     falls back to a stable minted uuid).
    ///
    /// Called ONLY on the cloak lane, where `self.identity` is always
    /// `Some` -- so a provider not configured with `client_identity` never
    /// receives the Claude-Code session id. Both values are minted, not the
    /// client's.
    fn stamp_claude_code_session_identity(&self, header_map: &mut reqwest::header::HeaderMap) {
        let request_id = uuid::Uuid::new_v4().to_string();
        crate::http_client::insert_header(
            header_map,
            &self.cfg.id,
            "x-client-request-id",
            &request_id,
        );
        if let Some(sid) = self.identity.as_ref().map(|i| &i.session_id) {
            crate::http_client::insert_header(
                header_map,
                &self.cfg.id,
                "x-claude-code-session-id",
                sid,
            );
        }
    }

    /// Single source of truth for the beta-decision log gate,
    /// shared by `complete()`, `stream()`, and `count_tokens()` so the
    /// three call sites can never drift into logging on different lanes.
    /// True only on an own-token (never forwarded) OauthBearer request to
    /// api.anthropic.com that failed with a 400, the one status a rejected
    /// beta flag draws.
    pub(super) fn should_log_beta_400(&self, status: u16, forwarded_leg: bool) -> bool {
        status == 400
            && self.cfg.auth_kind == AuthKind::OauthBearer
            && is_anthropic_api_host(&self.cfg.base_url)
            && !forwarded_leg
    }

    /// Anthropic-only structured WARN emitted on a 400 from the own-token
    /// OauthBearer + api.anthropic.com lane, adjacent to (never replacing)
    /// the shared `upstream_log::warn_upstream_failure` call. Carries just
    /// the beta-decision context plus what the shared log rule shows of the
    /// upstream error: its message, or with prompt redaction on its labels
    /// and lengths. `upstream_text_for_log` renders it here: scrubbed of the
    /// credential shapes it knows, then filtered and capped. A beta-caused
    /// 400 recurrence is diagnosable without enabling header
    /// tracing. Every beta field is a BOUNDED boolean: the composed beta
    /// strings themselves are caller-influenced and are never logged.
    /// Callers gate this to the own-token OAuth-anthropic lane
    /// before calling; the message literal is stable so subscribers can
    /// filter on it independent of `context`.
    pub(super) fn log_beta_decision_on_400(&self, status: u16, dec: &BetaDecision, excerpt: &str) {
        tracing::warn!(
            provider = %self.cfg.id,
            status,
            is_non_cc = dec.is_non_cc,
            forwarded_leg = dec.forwarded_leg,
            cloak_mode = ?dec.cloak_mode,
            has_oauth_beta = dec.has_oauth_beta,
            has_context_1m_beta = dec.has_context_1m_beta,
            has_context_management_beta = dec.has_context_management_beta,
            has_mid_conversation_system_beta = dec.has_mid_conversation_system_beta,
            has_advisor_tool_beta = dec.has_advisor_tool_beta,
            has_thinking_token_count_beta = dec.has_thinking_token_count_beta,
            has_effort_beta = dec.has_effort_beta,
            body_has_effort = dec.body_has_effort,
            body_excerpt = %routectl_core::upstream_text_for_log(excerpt),
            "anthropic-api oauth 4xx beta decision context",
        );
    }

    /// How many `role: "system"` turns the OUTGOING body carries in
    /// `messages[]`. A mid-conversation system turn is position-gated and
    /// model-gated upstream, so it is a candidate cause of a 4xx that no
    /// other log field names.
    pub(crate) fn count_system_role_turns(body: &Value) -> usize {
        body.get("messages")
            .and_then(Value::as_array)
            .map_or(0, |msgs| {
                msgs.iter()
                    .filter(|m| m.get("role").and_then(Value::as_str) == Some("system"))
                    .count()
            })
    }

    /// Structured WARN emitted on a 4xx other than 429 whose outgoing body
    /// carried mid-conversation `role: "system"` turns. A 429 says nothing
    /// about the body. Gated on the status and the
    /// count ONLY -- never on the auth kind or the host -- because the shape
    /// is model-gated and position-gated upstream on every lane, api-key
    /// included, and `log_beta_decision_on_400` covers the OAuth lane alone.
    /// Deliberately separate from the shared `warn_upstream_failure`, which
    /// spans every egress and must not grow an Anthropic-shape field.
    /// Carries only the provider id, the status, a bounded count, and the
    /// resolved mid-conversation-system beta boolean -- the one field that
    /// distinguishes "the shape shipped ungated" from "the beta was on and
    /// the upstream still refused" -- and no message content.
    pub(super) fn log_system_role_turns_on_4xx(
        &self,
        status: u16,
        system_role_turn_count: usize,
        has_mid_conversation_system_beta: bool,
    ) {
        if !(400..500).contains(&status) || status == 429 || system_role_turn_count == 0 {
            return;
        }
        tracing::warn!(
            provider = %self.cfg.id,
            status,
            system_role_turn_count,
            has_mid_conversation_system_beta,
            "anthropic-api 4xx on a body carrying mid-conversation system turns: \
             the wire role is position-gated (a system turn must precede an \
             assistant turn or end the array) and model-gated upstream",
        );
    }

    /// Classify a request as non-CC (true) or genuine-CC (false) under the
    /// configured `CloakMode`: `Always` forces non-CC, `Never` forces
    /// genuine-CC, and `Auto` applies the heuristic (non-CC iff no captured
    /// `x-claude-code-session-id` header -- a genuine Claude Code client
    /// always sends one). Single source of truth for `cloak_body` and,
    /// later, `build_headers` and 4xx logging.
    pub(super) fn is_non_cc(&self, req: &ChatRequest) -> bool {
        match self.cfg.cloak.mode {
            cloak::CloakMode::Always => true,
            cloak::CloakMode::Never => false,
            // `originating_claude_code_session` wins when STATED. A request
            // rebuilt from an admitted one -- a background probe -- carries the
            // originating classification as a bit rather than re-carrying the
            // session-id capture, so it lands on the same side of this branch
            // as the request it is probing for. Unset (every ingress and
            // library consumer) falls back to the capture scan.
            cloak::CloakMode::Auto => match req.routectl_internal.originating_claude_code_session {
                Some(had_session) => !had_session,
                None => !routectl_core::identity::anthropic::has_claude_code_session(
                    &req.routectl_internal.claude_code_headers,
                ),
            },
        }
    }

    /// The identity [`Self::cloak_body`] cloaks `req` with, or `None` when no
    /// cloak transform runs for it.
    fn cloak_identity(&self, req: &ChatRequest) -> Option<&cloak::ClaudeCodeIdentity> {
        if !self.is_cloak_lane(req) {
            return None;
        }
        // `Never` must short-circuit BEFORE `is_non_cc` is consulted: it
        // skips ALL cloak transforms, so the classification is irrelevant
        // here (it exists only for `is_non_cc`'s other callers, which do
        // not early-return on `Never`).
        if self.cfg.cloak.mode == cloak::CloakMode::Never {
            return None;
        }
        self.identity.as_ref()
    }

    /// Whether [`Self::cloak_body`] relocates the client system for `req`,
    /// removing every `role: "system"` message from the assembled body.
    pub(super) fn cloak_relocates_system(&self, req: &ChatRequest) -> bool {
        self.cloak_identity(req).is_some() && self.is_non_cc(req)
    }

    /// Apply the Claude Code identity cloak to the outgoing body on the
    /// cloak lane (`client_identity`, not the forwarded leg) -- the same
    /// surface where `self.identity` is `Some`; a no-op on every other path. `is_non_cc` is true when the
    /// inbound request did NOT carry an `x-claude-code-session-id` capture
    /// (a genuine Claude Code client always does), so a non-CC client
    /// gets the identity block + minted metadata while a genuine CC client
    /// has its billing block stripped and gets the identity line only when
    /// its first `system` block is not exactly one.
    ///
    /// `origins` is as on [`cloak::cloak_oauth_egress`]: the assembly's map
    /// from each message of `body` to the client message it started from.
    ///
    /// Returns `Some(CloakResult)` on the cloak path (carrying the
    /// per-request tool-name reverse map) and `None` on every non-cloak
    /// path (no client identity / forwarded leg / identity absent). Errors
    /// when the client system has nowhere legal to land; complete, stream,
    /// and count_tokens all propagate it before any network I/O (see
    /// `RelocationRefusal::into_error` for how it routes).
    ///
    /// Cache-safety invariant: the tool-name normalization here runs
    /// AFTER `normalize_request` and BEFORE serialization and
    /// `resign_cch_in_place`, and auto-cache breakpoints are planned
    /// upstream in the router. The rename touches only tool-NAME strings
    /// -- never `cache_control` keys -- so cached bytes stay byte-stable.
    pub(super) fn cloak_body(
        &self,
        body: &mut Value,
        req: &ChatRequest,
        origins: Option<&super::request::WireOrigins>,
    ) -> Result<Option<cloak::CloakResult>> {
        // Off the cloak lane no transform runs: a provider without the
        // client identity ships its own body, and on the forwarded leg the
        // egress is a byte-transparent forwarder (see the FORWARDING
        // TRANSPARENCY CONTRACT), so the client's body reaches Anthropic
        // verbatim.
        let Some(identity) = self.cloak_identity(req) else {
            return Ok(None);
        };
        // Trust boundary: the session-id header is client-supplied, so this
        // non-CC signal is advisory, not authoritative. It picks one of two
        // arms, which both send an identity line, and grants no credential
        // or lane. An entry into overage is logged (`log_overage_flip`).
        let is_non_cc = self.is_non_cc(req);
        // The classification SPLIT, counted on both arms so the ratio between
        // them is derivable from the emitted metrics.
        //
        // This is the measurement that matters most on this surface, and it is
        // the one nothing else reports. Under `CloakMode::Auto` the whole
        // classification keys on a single client-supplied header, so a Claude
        // Code auto-update that stops sending it flips every request on this
        // provider from the genuine-CC arm to the non-CC one -- changing the
        // wire body of every request, permanently, with no other counter
        // moving. Both arms are policy actions under the same axis as the
        // strips: the upstream would accept the client's real system and
        // metadata, and routectl decides per request what to send instead.
        //
        // Counted here rather than inside `cloak_oauth_egress`: this is the
        // one point that runs exactly once per cloaked request, AFTER every
        // gate that makes the cloak a no-op (forwarded leg, no client
        // identity, `mode = never`, absent identity) has already
        // returned. A record placed past the transforms would miss nothing
        // today but would silently start counting whichever gate moved above
        // it.
        //
        // NO TRANSLATION-DROP MARKER on these, deliberately, and the reason is
        // mechanical rather than a judgement call: the census sweeps a fixed
        // list of surfaces that does not include this one, and its file walk
        // REFUSES a nested directory rather than skipping it -- so this lane's
        // transforms, which live one level down, cannot be brought into that
        // sweep without widening the traversal itself. Until then a marker
        // here is never parsed: it survives being replaced by an unparseable
        // verdict with every weld green, which reads as enforcement while
        // providing none. The covering tests are named below.
        // Covered by: a_non_cc_request_counts_the_non_cc_arm
        //             a_genuine_cc_request_counts_the_genuine_cc_arm
        //
        // Two call sites rather than one passing the class as an `if`
        // expression: the census harvest resolves a class to the literal an
        // operator reads in telemetry, and it refuses an expression rather
        // than skipping the call -- correctly, since a skipped call is a
        // counted action that silently leaves the census.
        //
        // A BACKGROUND PROBE is excluded from the census and only from it: the
        // cloak still applies below, so the probe reproduces the admitted
        // request's wire shape exactly. What it must not do is move a ratio
        // that exists to report what CLIENTS send -- a probe counted here
        // would shift the genuine-CC / non-CC split by an amount proportional
        // to probe scheduling, which is precisely the signal this census is
        // read to rule out.
        if super::is_client_traffic(req) {
            if is_non_cc {
                crate::translation_drop_metrics::record_translation_policy_action(
                    super::LANE,
                    "cloak_classified_non_cc",
                );
            } else {
                crate::translation_drop_metrics::record_translation_policy_action(
                    super::LANE,
                    "cloak_classified_genuine_cc",
                );
            }
        }
        let result =
            cloak::cloak_oauth_egress(body, req, identity, is_non_cc, &self.cfg.cloak, origins)
                .map_err(|refusal| refusal.into_error(&self.cfg.id))?;
        // Decision log: provider + non-CC gate + how many tool names were
        // normalized. NEVER logs tool names or message content.
        tracing::debug!(
            provider = %self.cfg.id,
            is_non_cc = is_non_cc,
            rename_count = result.tool_reverse.len(),
            "anthropic-api cloak applied to outgoing body",
        );
        Ok(Some(result))
    }

    /// Parse the `anthropic-ratelimit-unified-*` quota family from an
    /// upstream response's headers, run the once-per-flip overage
    /// detection, and return the parsed quota wrapped in `UpstreamMeta`
    /// for attachment to the canonical response. `None` when the family
    /// is absent (api-key path, or any non-subscription response).
    /// Shared by the complete() and stream() paths so the flip log and
    /// the carrier attach identically on both.
    ///
    /// The PARSE and the carrier are unconditional; only the CLAIM-STATE
    /// mutation is gated on `is_client_traffic`. A background
    /// probe's response still carries its quota upward -- the carrier is
    /// per-response data, so withholding it would change wire-visible
    /// behavior -- but it must not write `last_representative_claim` or emit a
    /// flip log. That state is a per-instance record of what CLIENT traffic
    /// last saw, and the flip log is once-per-transition: a probe landing
    /// between two client requests would either forge a transition the client
    /// stream never underwent or swallow the real one, and an operator reading
    /// the billing-attribution line would see a flip caused by routectl's own
    /// scheduling.
    pub(super) fn observe_unified_quota(
        &self,
        req: &routectl_core::ChatRequest,
        headers: &reqwest::header::HeaderMap,
    ) -> Option<routectl_core::UpstreamMeta> {
        let quota = ratelimit_unified::parse_unified_quota(headers)?;
        if super::is_client_traffic(req) {
            self.log_overage_flip(&quota);
        }
        Some(routectl_core::UpstreamMeta::from_anthropic_unified(quota))
    }

    /// Update the per-instance last-seen `representative-claim` and emit
    /// one structured log on a billing-attribution flip. Entry into
    /// overage warns; recovery out of overage informs; steady state is
    /// silent (no per-request flood). Only non-secret quota strings are
    /// logged -- never tokens or credentials.
    fn log_overage_flip(&self, quota: &routectl_core::AnthropicUnifiedQuota) {
        let current_claim = quota.representative_claim.as_deref();
        let transition = {
            let mut guard = match self.last_representative_claim.lock() {
                Ok(g) => g,
                // A poisoned mutex (a prior panic) must not break quota
                // logging; recover the inner value and carry on.
                Err(poisoned) => poisoned.into_inner(),
            };
            let t = ratelimit_unified::classify_overage_transition(guard.as_deref(), current_claim);
            *guard = current_claim.map(str::to_string);
            t
        };
        // Every one of these is an upstream header value: `to_str` rejects
        // \n / \r / ESC but lets tab through and caps nothing, so the
        // rendered `%` field still needs the upstream scrub and the
        // sanitizer's length cap -- applied at each field site.
        let claim = current_claim.unwrap_or("");
        let overage_status = quota.overage_status.as_deref().unwrap_or("");
        let utilization = quota.utilization.as_deref().unwrap_or("");
        let overage_utilization = quota.overage_utilization.as_deref().unwrap_or("");
        let reset = quota.reset.as_deref().unwrap_or("");
        match transition {
            Some(ratelimit_unified::OverageTransition::EnteredOverage) => {
                tracing::warn!(
                    provider = %self.cfg.id,
                    representative_claim = %routectl_core::upstream_text_for_log(claim),
                    overage_status = %routectl_core::upstream_text_for_log(overage_status),
                    utilization = %routectl_core::upstream_text_for_log(utilization),
                    overage_utilization = %routectl_core::upstream_text_for_log(overage_utilization),
                    reset = %routectl_core::upstream_text_for_log(reset),
                    "anthropic subscription billing flipped to overage",
                );
            }
            Some(ratelimit_unified::OverageTransition::RecoveredFromOverage) => {
                tracing::info!(
                    provider = %self.cfg.id,
                    representative_claim = %routectl_core::upstream_text_for_log(claim),
                    overage_status = %routectl_core::upstream_text_for_log(overage_status),
                    utilization = %routectl_core::upstream_text_for_log(utilization),
                    overage_utilization = %routectl_core::upstream_text_for_log(overage_utilization),
                    reset = %routectl_core::upstream_text_for_log(reset),
                    "anthropic subscription billing recovered from overage",
                );
            }
            None => {}
        }
    }
}

/// Whether `cfg` selects the Bedrock Mantle lane.
#[cfg(feature = "bedrock")]
const fn mantle_configured(cfg: &AnthropicApiConfig) -> bool {
    cfg.mantle.is_some()
}

#[cfg(not(feature = "bedrock"))]
const fn mantle_configured(_cfg: &AnthropicApiConfig) -> bool {
    false
}

/// Resolve the client-level `User-Agent` for an anthropic-api provider.
/// An operator override always wins, on any host. With no override, the
/// Claude Code SDK UA is used only by a provider that presents the Claude
/// Code client identity; every other provider keeps reqwest's default UA
/// (`None`).
pub(super) fn resolve_user_agent(
    user_agent: Option<&str>,
    client_identity: bool,
) -> Option<String> {
    match user_agent {
        Some(ua) => Some(ua.to_string()),
        None if client_identity => {
            Some(routectl_core::identity::anthropic::default_claude_code_user_agent().to_string())
        }
        None => None,
    }
}
