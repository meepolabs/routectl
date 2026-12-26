use std::collections::BTreeSet;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, Method};
use axum::response::{IntoResponse, Response};
use routectl_router::ActivationState;
use serde_json::{Value, json};

use crate::proxy::forward::{
    DEFAULT_MAX_CONCURRENT_STREAMS, ForwardBody, ForwardRequest, ForwardState, STREAM_IDLE_WINDOW,
    forward, is_from_upstream,
};
use crate::proxy::metrics::{Leg, PathClass, ProxyMetrics};
use crate::server::AppState;

/// `GET /v1/models` -- discovery endpoint that lists every routable
/// identifier the server accepts on the `model` field.
///
/// Sources walked in order, deduplicated:
///   1. `[aliases]` keys     (wire model -> nickname/chain)
///   2. `[models]` keys      (wire model -> direct nickname)
///
/// Two classes of alias keys are intentionally omitted because they
/// are not selectable identifiers on their own:
///   - the literal `default` catch-all key, used as the fallback
///     when no other route matches
///   - any glob-pattern key (containing `*`, e.g. `claude-opus-*`),
///     used by the router for prefix matching at dispatch time but
///     not a model the client may select. This matters for clients
///     like claude-code 2.1.129+ with
///     `CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY=1` that surface
///     `/v1/models` ids as a picker -- listing `claude-opus-*`
///     would put a non-selectable pattern in front of the user.
///
/// On the forwarded (pure-proxy) lane, this local list is a fallback,
/// not the primary answer: when a `credential = "forwarded"`
/// provider is configured AND this request arrived via the MITM
/// reinject leg carrying a captured client bearer, the handler proxies
/// through to Anthropic's real `/v1/models` list instead (see
/// `forwarded_proxy_target`) and returns THAT response verbatim.
/// Every other case -- no forwarded provider, or a forwarded provider
/// configured but this particular request carries no captured bearer
/// (a direct call to the main listener, never routed through the MITM
/// seam) -- falls through to the local list below unchanged.
pub async fn list_models(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    // Snapshot Router and ActivationState together, before any await, so
    // a hot-swap mid-request (or the forwarded-lane network round trip
    // below) cannot widen the gap between the two beyond what a single
    // request already tolerates.
    let router = state.router.load_full();
    let activation = state.activation.load_full();

    if let Some((outbound_headers, base_url)) =
        forwarded_proxy_target(&headers, &router, &state.mitm_seam_nonce)
        && let Some(resp) = proxy_models_through(
            &base_url,
            forwarded_provider_name(&router),
            outbound_headers,
        )
        .await
    {
        return resp;
    }

    Json(local_models_list(&router, &activation)).into_response()
}

/// One entry of the local `/v1/models` payload. `context_length` is an
/// OpenRouter-compatible extension: an ABSENT key means the id's first
/// target configures no `context_window`, which the `skip_serializing_if` makes
/// structural -- no code path can emit `null` or `0` for it.
#[derive(serde::Serialize)]
struct ModelListEntry {
    id: String,
    object: &'static str,
    created: i64,
    owned_by: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_length: Option<u32>,
}

/// Build the local alias/model discovery payload from `router`. No routing
/// side effects -- the window read goes through
/// `Router::context_window_for`, never `dispatch_chain`: the
/// forwarded-lane fallback path in [`list_models`] and every existing
/// local-discovery caller share this one implementation.
///
/// `activation` is the live credential inventory snapshot taken alongside
/// `router` (both `AppState` ArcSwaps). When the first chain target's
/// `credential` names an oauth provider id that `activation` does not
/// report as `Activated`, `context_length` is suppressed even though the
/// router itself built a clean dispatch target for it: the provider's
/// lazy oauth-ref resolution never touches the credential store at build
/// time (deliberate, for live token rotation), so a missing credential
/// would otherwise be invisible until dispatch actually 503s.
fn local_models_list(router: &routectl_router::Router, activation: &ActivationState) -> Value {
    let config = &router.config;
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut entries: Vec<ModelListEntry> = Vec::new();
    let emit = |id: &str, entries: &mut Vec<ModelListEntry>, seen: &mut BTreeSet<String>| {
        if !seen.insert(id.to_string()) {
            return;
        }
        let context_length =
            router.context_window_for(id, |oauth_id| is_oauth_activated(activation, oauth_id));
        entries.push(ModelListEntry {
            id: id.to_string(),
            object: "model",
            created: now,
            owned_by: "routectl",
            context_length,
        });
    };

    for alias in config.aliases.keys() {
        // Skip the `default` catch-all key; it isn't a routable
        // identifier on its own.
        if alias == "default" {
            continue;
        }
        // Skip suffix-glob pattern keys (e.g. `claude-opus-*`) --
        // they're routing patterns the dispatcher matches against,
        // not selectable model ids. Surfacing them as picker entries
        // (claude-code 2.1.129+ gateway model discovery) would let a
        // user click a pattern and produce a request the server
        // can't dispatch.
        if alias.contains('*') {
            continue;
        }
        emit(alias, &mut entries, &mut seen);
    }
    for nickname in config.models.keys() {
        emit(nickname, &mut entries, &mut seen);
    }

    json!({
        "object": "list",
        "data": entries,
    })
}

/// True when `activation` reports `oauth_id` as `Activated`. An oauth id
/// with NO `activation` record -- a typo, or an id outside the tracked
/// universe -- is NOT activated: routectl cannot confirm the credential, and
/// suppressing is the conservative default for an unconfirmed one.
fn is_oauth_activated(activation: &ActivationState, oauth_id: &str) -> bool {
    activation
        .get(oauth_id)
        .is_some_and(|entry| entry.status.is_activated())
}

/// Decide, without touching the network, whether `/v1/models` should
/// proxy through to Anthropic's real list on the forwarded lane -- and
/// if so, the exact outbound headers + pinned origin to use. Pure:
/// safe to unit test without a live host (the WIRE gate's Anthropic
/// host pin cannot be driven through wiremock -- see the router
/// learnings this task inherited).
///
/// `None` on every fall-soft trigger, all of which the caller reads as
/// "stay on the local list, never a 5xx":
///   - no `credential = "forwarded"` provider is configured
///     (`Router::has_forwarded_provider`);
///   - the two-key capture gate the ingress path already uses
///     (`handlers::ingress_handle::forwarded_capture_armed`) is not
///     armed -- most commonly because this request never carried the
///     nonce-matching MITM seam header, i.e. it did not arrive via the
///     reinject leg. A direct `GET /v1/models` against the main
///     listener is exactly this case: capture is seam-gated, so it
///     never carries a captured bearer regardless of `[providers]`;
///   - no inbound `Authorization: Bearer` to relay -- routectl never
///     mints or substitutes a credential for this call;
///   - the configured forwarded provider's `base_url` is not (still,
///     defense-in-depth) `https` on exactly `api.anthropic.com` with no
///     userinfo and no port. Config
///     validation already enforces this at load time; this is a
///     second checkpoint, mirroring the WIRE gate, so the full-scope
///     token is never sent anywhere else regardless.
///
/// When armed, the returned headers are the inbound set minus the
/// internal `x-routectl-mitm-proxied` seam marker, which must never
/// leak to a real upstream.
fn forwarded_proxy_target(
    headers: &HeaderMap,
    router: &routectl_router::Router,
    seam_nonce: &crate::ingress::MitmSeamNonce,
) -> Option<(HeaderMap, String)> {
    if !router.has_forwarded_provider() {
        return None;
    }
    if !crate::handlers::ingress_handle::forwarded_capture_armed(headers, router, seam_nonce) {
        return None;
    }
    crate::handlers::ingress_handle::extract_authorization_bearer(headers)?;
    let base_url = forwarded_provider_base_url(router)?;
    if !routectl_core::identity::anthropic::is_anthropic_api_https_base(&base_url) {
        return None;
    }

    let mut outbound_headers = headers.clone();
    outbound_headers.remove(crate::ingress::MITM_PROXIED_HEADER);
    Some((outbound_headers, base_url))
}

/// The `base_url` of the configured `credential = "forwarded"` provider,
/// if any. Config validation already requires this be unique-enough for
/// the pin to matter (only an `anthropic-messages` entry sent as `bearer`
/// may set `credential = "forwarded"` at all, and it must be pinned to
/// `https://api.anthropic.com`) -- the first match is authoritative.
fn forwarded_provider_base_url(router: &routectl_router::Router) -> Option<String> {
    router
        .config
        .providers
        .values()
        .find_map(|entry| entry.forwarded_base_url().map(str::to_owned))
}

/// The name of the entry [`forwarded_provider_base_url`] reads.
fn forwarded_provider_name(router: &routectl_router::Router) -> Option<String> {
    router
        .config
        .providers
        .iter()
        .find_map(|(name, entry)| entry.forwarded_base_url().map(|_| name.clone()))
}

/// Proxy `/v1/models` through to `base_url` using
/// `crate::proxy::forward`'s shared byte-forwarder -- the SAME
/// machinery both MITM split legs reuse -- rather than building a
/// bespoke client for this one call site. The lazily-built, process-wide
/// [`ForwardState`] (see [`forward_state`]) is constructed once and
/// reused across calls, exactly like the MITM proxy's own `ForwardState`.
///
/// `base_url` is the CALLER-validated, already-pinned origin (see
/// [`forwarded_proxy_target`]) -- this function does not re-validate
/// the host, only issues the request against whatever origin it is
/// given. Kept separate from the host pin so the forwarding mechanics
/// themselves stay testable against an injected test origin: the real
/// `api.anthropic.com` host cannot be driven through wiremock.
///
/// Fail-soft: a malformed `base_url`, an unreachable upstream, or any
/// non-2xx response returns `None` so the caller degrades to the local
/// model list rather than surfacing a proxy-side failure as a 5xx that
/// would block discovery.
async fn proxy_models_through(
    base_url: &str,
    provider: Option<String>,
    headers: HeaderMap,
) -> Option<Response> {
    let state = forward_state()?;
    let upstream_base = reqwest::Url::parse(base_url).ok()?;

    let metrics = Arc::new(ProxyMetrics::new());
    let request = ForwardRequest {
        method: Method::GET,
        raw_path_and_query: "/v1/models".to_string(),
        headers,
        body: reqwest::Body::from(Vec::new()),
        provider,
    };
    let response = forward(
        state,
        &metrics,
        &upstream_base,
        request,
        Leg::ControlPlane,
        PathClass::ControlPlane,
    )
    .await;

    if !response.status().is_success() {
        if is_from_upstream(&response) {
            tracing::warn!(
                status = response.status().as_u16(),
                "the upstream did not return its model list for a forwarded /v1/models \
                 request; serving the local model list"
            );
        }
        return None;
    }
    Some(into_axum_response(response))
}

/// Rebuild `response`'s status/headers/body as an axum [`Response`].
/// [`ForwardBody`] already satisfies axum's body bounds (`Send` +
/// `Data = Bytes` + an error convertible to `axum::BoxError`), so this
/// is a bare re-wrap, not a buffering copy.
fn into_axum_response(response: http::Response<ForwardBody>) -> Response {
    let (parts, body) = response.into_parts();
    Response::from_parts(parts, axum::body::Body::new(body))
}

/// The process-wide [`ForwardState`] backing [`proxy_models_through`],
/// built once on first use and reused for the life of the process --
/// mirrors the MITM proxy's own `ForwardState` lifecycle without
/// sharing its instance (that one lives inside the proxy listener task,
/// which may never start at all when `[mitm]` is absent; this handler
/// needs its own regardless of whether the front-proxy is running).
/// `None` only if [`ForwardState::new`] itself fails to build a client
/// (no working TLS backend) -- logged once, then every call degrades to
/// the local list rather than retrying a build that will not succeed.
fn forward_state() -> Option<&'static ForwardState> {
    static STATE: std::sync::OnceLock<Option<ForwardState>> = std::sync::OnceLock::new();
    STATE
        .get_or_init(|| {
            match ForwardState::new(DEFAULT_MAX_CONCURRENT_STREAMS, STREAM_IDLE_WINDOW) {
                Ok(state) => Some(state),
                Err(error) => {
                    tracing::warn!(
                        error = %error,
                        "failed to build the forwarded /v1/models proxy client; \
                         falling back to the local model list"
                    );
                    None
                }
            }
        })
        .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    use axum::http::HeaderValue;
    use axum::http::header::AUTHORIZATION;
    use http_body_util::BodyExt;
    use routectl_auth::LocalProbe;
    use routectl_router::{
        AliasValue, Config, ModelEntry, ProviderEntry, ResolvedModel, RetryPolicy, Router,
        ServerConfig, compute_activation,
    };
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::ingress::MitmSeamNonce;

    async fn json_body_of(resp: Response) -> Value {
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    /// A router with one installed model `claude` on a provider whose
    /// `credential` is `api_key_ref`, plus an activation snapshot computed
    /// from a single `anthropic` probe outcome. Mirrors
    /// `compute_activation`'s real caller shape (one probe per known oauth
    /// id) rather than hand-building an `ActivationState`, which has no
    /// public constructor outside that path. The model carries a configured
    /// context window so a suppressed `context_length` is distinguishable
    /// from a fixture that never had one to report.
    fn router_and_activation(
        api_key_ref: &str,
        probe: LocalProbe,
    ) -> (Router, routectl_router::ActivationState) {
        router_with_window(api_key_ref, probe, Some(128_000))
    }

    /// [`router_and_activation`] with the model's configured window stated.
    fn router_with_window(
        api_key_ref: &str,
        probe: LocalProbe,
        window: Option<u32>,
    ) -> (Router, routectl_router::ActivationState) {
        let mut providers = BTreeMap::new();
        providers.insert("p".into(), ProviderEntry::anthropic_api(api_key_ref));
        let mut entry = ModelEntry::new("p", "claude-upstream");
        let mut resolved_model =
            ResolvedModel::new("claude", "p", Arc::new(TestProvider), "claude-upstream");
        if let Some(window) = window {
            entry = entry.with_context_window(window);
            resolved_model = resolved_model.with_context_window(window);
        }
        let mut models = BTreeMap::new();
        models.insert("claude".into(), entry);
        let config = Arc::new(Config {
            providers,
            models,
            ..Default::default()
        });

        let mut router = Router::new(config.clone());
        let mut resolved = BTreeMap::new();
        resolved.insert("claude".to_string(), Arc::new(resolved_model));
        router.install_resolved_models(resolved);

        let activation = compute_activation(&[("anthropic", probe)], &config);
        (router, activation)
    }

    /// `context_length` is the configured `context_window`, and is absent
    /// when the model configures none.
    ///
    /// Mutation check: make `ResolvedModel::context_window_tokens` return
    /// `None` -> red on the configured row.
    #[test]
    fn local_models_list_reports_context_length_only_for_a_configured_window() {
        let rows: [(&str, Option<u32>, Option<u64>); 2] = [
            ("configured", Some(200_000), Some(200_000)),
            ("unconfigured", None, None),
        ];

        for (name, window, expected) in rows {
            let (router, activation) =
                router_with_window("literal:sk-test", LocalProbe::Missing, window);

            let body = local_models_list(&router, &activation);
            let entry = &body["data"][0];

            assert_eq!(entry["id"], "claude", "{name}");
            assert_eq!(
                entry.get("context_length").and_then(Value::as_u64),
                expected,
                "{name}: {entry:?}"
            );
        }
    }

    /// Bare no-op provider, only ever used to satisfy `ResolvedModel::new`'s
    /// provider-handle slot in these discovery-payload tests -- none of
    /// them dispatch a request.
    struct TestProvider;

    #[async_trait::async_trait]
    impl routectl_core::Provider for TestProvider {
        fn id(&self) -> &'static str {
            "test"
        }
        fn normalize_request(
            &self,
            _req: &routectl_core::ChatRequest,
        ) -> routectl_core::Result<Value> {
            unimplemented!("discovery-payload tests never dispatch")
        }
        fn normalize_response(
            &self,
            _raw: Value,
        ) -> routectl_core::Result<routectl_core::ChatResponse> {
            unimplemented!("discovery-payload tests never dispatch")
        }
        async fn complete(
            &self,
            _req: routectl_core::ChatRequest,
        ) -> routectl_core::Result<routectl_core::ChatResponse> {
            unimplemented!("discovery-payload tests never dispatch")
        }
        async fn stream(
            &self,
            _req: routectl_core::ChatRequest,
        ) -> routectl_core::Result<
            futures::stream::BoxStream<'static, routectl_core::Result<routectl_core::ChatChunk>>,
        > {
            unimplemented!("discovery-payload tests never dispatch")
        }
    }

    #[test]
    fn local_models_list_omits_context_length_when_the_oauth_credential_is_missing() {
        let (router, activation) = router_and_activation("oauth://anthropic", LocalProbe::Missing);

        let body = local_models_list(&router, &activation);
        let entry = &body["data"][0];
        assert_eq!(entry["id"], "claude");
        assert!(
            entry.get("context_length").is_none(),
            "an absent oauth credential must suppress context_length: {entry:?}"
        );
    }

    #[test]
    fn local_models_list_reports_context_length_when_the_oauth_credential_is_present() {
        // Positive control for the test above: same fixture shape, only the
        // probe outcome differs, and the enrichment comes back.
        let (router, activation) = router_and_activation("oauth://anthropic", LocalProbe::Present);

        let body = local_models_list(&router, &activation);
        let entry = &body["data"][0];
        assert_eq!(entry["id"], "claude");
        assert!(
            entry.get("context_length").is_some(),
            "a present oauth credential must not suppress context_length: {entry:?}"
        );
    }

    #[test]
    fn local_models_list_is_unaffected_by_activation_for_an_api_key_ref() {
        // An api-key/env-ref model names no oauth id at all, so the
        // suppression check is a no-op regardless of the activation
        // snapshot's contents -- even one where the matching oauth id is
        // Missing.
        let (router, activation) = router_and_activation("literal:sk-test", LocalProbe::Missing);

        let body = local_models_list(&router, &activation);
        let entry = &body["data"][0];
        assert_eq!(entry["id"], "claude");
        assert!(
            entry.get("context_length").is_some(),
            "a non-oauth ref must report its configured window unconditionally: {entry:?}"
        );
    }

    #[tokio::test]
    async fn list_models_skips_glob_keys_and_default() {
        let mut providers = BTreeMap::new();
        providers.insert(
            "p".into(),
            ProviderEntry::openai_compat("http://127.0.0.1:1", "literal:test-key"),
        );

        let mut models = BTreeMap::new();
        models.insert("haiku".into(), ModelEntry::new("p", "claude-haiku-x"));
        models.insert("opus".into(), ModelEntry::new("p", "claude-opus-x"));

        let mut aliases = BTreeMap::new();
        aliases.insert("claude-opus-*".into(), AliasValue::Single("opus".into()));
        aliases.insert("default".into(), AliasValue::Single("haiku".into()));
        aliases.insert("claude-3".into(), AliasValue::Single("haiku".into()));

        let config = Arc::new(Config {
            server: ServerConfig::default(),
            providers,
            aliases,
            retry: RetryPolicy::default(),
            models,
            ..Default::default()
        });
        let router = Router::new(config);
        let state = AppState::for_test(Arc::new(arc_swap::ArcSwap::from_pointee(router)));

        let body = json_body_of(list_models(State(state), HeaderMap::new()).await).await;
        assert_eq!(body["object"], "list");

        let mut ids: Vec<String> = body["data"]
            .as_array()
            .expect("data must be an array")
            .iter()
            .map(|e| e["id"].as_str().expect("id must be a string").to_string())
            .collect();
        ids.sort();

        assert_eq!(
            ids,
            vec![
                "claude-3".to_string(),
                "haiku".to_string(),
                "opus".to_string(),
            ],
            "expected exactly [claude-3, haiku, opus] (sorted); got: {ids:?}"
        );
        assert!(
            !ids.iter().any(|id| id.contains('*')),
            "no entry may contain '*'; glob alias keys must be filtered: {ids:?}"
        );
        assert!(
            !ids.iter().any(|id| id == "default"),
            "literal `default` catch-all must be filtered: {ids:?}"
        );
    }

    fn router_with_forwarded_provider() -> Arc<Router> {
        router_with_forwarded_provider_on("https://api.anthropic.com")
    }

    fn router_with_forwarded_provider_on(base_url: &str) -> Arc<Router> {
        let mut providers = BTreeMap::new();
        providers.insert(
            "forwarded".to_string(),
            ProviderEntry::anthropic_api("forwarded")
                .with_auth(routectl_router::config::Auth::Bearer)
                .with_base_url(base_url),
        );
        let config = Arc::new(Config {
            providers,
            ..Default::default()
        });
        Arc::new(Router::new(config))
    }

    fn router_without_forwarded_provider() -> Arc<Router> {
        Arc::new(Router::new(Arc::new(Config::default())))
    }

    fn headers_with(nonce: Option<&MitmSeamNonce>, bearer: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(nonce) = nonce {
            headers.insert(
                axum::http::HeaderName::from_static(crate::ingress::MITM_PROXIED_HEADER),
                nonce.header_value(),
            );
        }
        if let Some(bearer) = bearer {
            headers.insert(
                AUTHORIZATION,
                HeaderValue::from_str(&format!("Bearer {bearer}")).unwrap(),
            );
        }
        headers
    }

    // ---- forwarded_proxy_target: pure predicate, no network ----

    #[test]
    fn forwarded_proxy_target_is_none_without_a_forwarded_provider() {
        let router = router_without_forwarded_provider();
        let nonce = MitmSeamNonce::generate();
        let headers = headers_with(Some(&nonce), Some("sk-ant-oat01-tok"));

        assert!(forwarded_proxy_target(&headers, &router, &nonce).is_none());
    }

    #[test]
    fn forwarded_proxy_target_is_none_without_the_seam_header() {
        let router = router_with_forwarded_provider();
        let nonce = MitmSeamNonce::generate();
        // No seam header at all -- e.g. a direct GET /v1/models against
        // the main listener, never routed through the MITM reinject leg.
        let headers = headers_with(None, Some("sk-ant-oat01-tok"));

        assert!(
            forwarded_proxy_target(&headers, &router, &nonce).is_none(),
            "capture is seam-gated; a direct call must never proxy through"
        );
    }

    #[test]
    fn forwarded_proxy_target_is_none_without_a_bearer() {
        let router = router_with_forwarded_provider();
        let nonce = MitmSeamNonce::generate();
        let headers = headers_with(Some(&nonce), None);

        assert!(
            forwarded_proxy_target(&headers, &router, &nonce).is_none(),
            "no captured credential to relay -- routectl must never mint one"
        );
    }

    #[test]
    fn forwarded_proxy_target_is_armed_and_strips_the_seam_header() {
        let router = router_with_forwarded_provider();
        let nonce = MitmSeamNonce::generate();
        let headers = headers_with(Some(&nonce), Some("sk-ant-oat01-tok"));

        let (outbound, base_url) = forwarded_proxy_target(&headers, &router, &nonce)
            .expect("armed: forwarded provider configured, seam matches, bearer present");

        assert_eq!(base_url, "https://api.anthropic.com");
        assert!(
            outbound.get(crate::ingress::MITM_PROXIED_HEADER).is_none(),
            "the internal seam marker must never reach a real upstream"
        );
        assert_eq!(
            outbound.get(AUTHORIZATION).unwrap(),
            "Bearer sk-ant-oat01-tok",
            "the client's Authorization header must reach the outbound request untouched"
        );
    }

    /// The relay re-checks the forwarded base on its own: a base the plan
    /// would refuse never receives the client's bearer, even when the
    /// configured entry reached the router. The canonical base is the
    /// positive control.
    #[test]
    fn forwarded_proxy_target_relays_only_to_the_https_anthropic_base() {
        let nonce = MitmSeamNonce::generate();
        let headers = headers_with(Some(&nonce), Some("sk-ant-oat01-tok"));
        let refused = [
            ("plain http", "http://api.anthropic.com"),
            ("non-default port", "https://api.anthropic.com:8443"),
            ("userinfo", "https://user:pw@api.anthropic.com"),
            ("trailing-dot host", "https://api.anthropic.com."),
        ];

        for (label, base) in refused {
            let router = router_with_forwarded_provider_on(base);
            assert!(
                forwarded_proxy_target(&headers, &router, &nonce).is_none(),
                "{label}: {base}"
            );
        }
        let router = router_with_forwarded_provider_on("https://api.anthropic.com");
        assert!(forwarded_proxy_target(&headers, &router, &nonce).is_some());
    }

    // ---- proxy_models_through: forward mechanics, injected origin ----

    #[tokio::test]
    async fn proxy_models_through_passes_through_anthropics_response_on_success() {
        let mock = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .and(wiremock::matchers::header(
                "authorization",
                "Bearer sk-ant-oat01-tok",
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"object": "list", "data": [{"id": "claude-x"}]})),
            )
            .mount(&mock)
            .await;

        let mut headers = HeaderMap::new();
        headers.insert(
            AUTHORIZATION,
            HeaderValue::from_static("Bearer sk-ant-oat01-tok"),
        );

        let resp = proxy_models_through(&mock.uri(), None, headers)
            .await
            .expect("a successful upstream response must proxy through");
        assert_eq!(resp.status(), 200);
        let body = json_body_of(resp).await;
        assert_eq!(body["data"][0]["id"], "claude-x");
    }

    #[tokio::test]
    async fn proxy_models_through_fails_soft_on_a_non_success_upstream_status() {
        let mock = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(401).set_body_json(json!({"error": "bad token"})))
            .mount(&mock)
            .await;

        let resp = proxy_models_through(&mock.uri(), None, HeaderMap::new()).await;
        assert!(
            resp.is_none(),
            "a non-2xx upstream response must degrade to the local list, never surface directly"
        );
    }

    #[tokio::test]
    async fn proxy_models_through_fails_soft_when_upstream_is_unreachable() {
        // A closed loopback port: `forward` returns a synthetic 502
        // (BAD_GATEWAY), which must also degrade to the local list.
        let resp = proxy_models_through("http://127.0.0.1:1", None, HeaderMap::new()).await;
        assert!(resp.is_none());
    }

    /// The WARN and ERROR lines one relayed list request writes, with whether
    /// it was answered by the upstream's own list.
    async fn relayed(base_url: &str) -> (bool, Vec<routectl_testkit::CapturedEvent>) {
        let (resp, events) = routectl_testkit::with_capture(proxy_models_through(
            base_url,
            Some("claude".into()),
            HeaderMap::new(),
        ))
        .await;
        let loud = events
            .into_iter()
            .filter(|e| e.level <= tracing::Level::WARN)
            .collect();
        (resp.is_some(), loud)
    }

    #[tokio::test]
    async fn a_list_the_upstream_does_not_give_is_logged_once_with_its_status() {
        for status in [302_u16, 401, 404, 500] {
            // Arrange
            let mock = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/v1/models"))
                .respond_with(ResponseTemplate::new(status).set_body_string("reply-text"))
                .mount(&mock)
                .await;

            // Act
            let (is_relayed, events) = relayed(&mock.uri()).await;

            // Assert
            assert!(!is_relayed, "{status}");
            assert_eq!(events.len(), 1, "{status}: {events:#?}");
            assert_eq!(events[0].level, tracing::Level::WARN, "{status}");
            assert_eq!(events[0].target, "routectl_cli::handlers::models");
            assert_eq!(
                events[0].message,
                "the upstream did not return its model list for a forwarded /v1/models \
                 request; serving the local model list"
            );
            assert_eq!(
                events[0].fields,
                [("status".to_string(), status.to_string())],
            );
        }
    }

    #[tokio::test]
    async fn an_upstream_that_never_answered_is_logged_without_a_status() {
        // Arrange: a bound socket that does not listen, so connecting fails
        // and no other test can take the port.
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let base_url = format!("http://{}", socket.local_addr().unwrap());

        // Act
        let (is_relayed, events) = relayed(&base_url).await;

        // Assert
        assert!(!is_relayed);
        let messages: Vec<&str> = events.iter().map(|e| e.message.as_str()).collect();
        assert_eq!(messages, ["upstream unreachable"]);
        assert_eq!(events[0].field("status"), None);
        assert_eq!(
            events[0].field("error"),
            Some(
                format!(
                    "could not reach {base_url}/v1/models (provider: claude): connection refused"
                )
                .as_str()
            )
        );
    }

    #[tokio::test]
    async fn a_relayed_list_writes_no_warning() {
        let mock = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": []})))
            .mount(&mock)
            .await;

        let (is_relayed, events) = relayed(&mock.uri()).await;

        assert!(is_relayed);
        assert!(events.is_empty(), "{events:#?}");
    }

    // ---- list_models end-to-end: fallback paths never 5xx or hang on a live host ----

    #[tokio::test]
    async fn list_models_falls_back_to_local_list_when_no_bearer_was_captured() {
        let mut providers = BTreeMap::new();
        providers.insert(
            "forwarded".to_string(),
            ProviderEntry::anthropic_api("forwarded")
                .with_auth(routectl_router::config::Auth::Bearer),
        );
        let mut aliases = BTreeMap::new();
        aliases.insert("heavy".to_string(), AliasValue::Single("haiku".into()));
        let config = Arc::new(Config {
            providers,
            aliases,
            ..Default::default()
        });
        let router = Router::new(config);
        let state = AppState::for_test(Arc::new(arc_swap::ArcSwap::from_pointee(router)));

        // Seam header present but no captured bearer -- must never attempt
        // a network call, and must return the local list unchanged.
        let nonce_headers = headers_with(Some(&state.mitm_seam_nonce), None);
        let body = json_body_of(list_models(State(state.clone()), nonce_headers).await).await;
        assert_eq!(body["object"], "list");
        let ids: Vec<&str> = body["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["id"].as_str().unwrap())
            .collect();
        assert!(ids.contains(&"heavy"), "expected local alias list: {ids:?}");

        // No seam header at all -- same fallback.
        let body = json_body_of(list_models(State(state), HeaderMap::new()).await).await;
        assert_eq!(body["object"], "list");
    }
}
