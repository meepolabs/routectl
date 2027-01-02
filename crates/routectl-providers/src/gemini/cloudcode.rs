//! Cloud Code ("antigravity") egress mode for the Gemini provider.
//!
//! This is a second wire dialect for the same Gemini translation. Instead
//! of the public `generativelanguage.googleapis.com` REST surface (api-key
//! auth, `/models/{model}:generateContent`), Cloud Code talks to
//! `cloudcode-pa.googleapis.com/v1internal:*` with a bearer token and a
//! request envelope: the normalized inner `GenerateContentRequest` is
//! wrapped under a `request` key alongside a `project` and `model`. The
//! response arrives wrapped under a top-level `response` key (per-chunk on
//! the streaming path), which this module unwraps before handing the inner
//! body to the shared response / SSE translation.
//!
//! Onboarding: the project id is not known up front. `resolve_project_id`
//! ports the reference `FetchProjectID` flow -- `loadCodeAssist` to read an
//! already-provisioned project, falling back to `onboardUser` (polled) when
//! none exists. The resolved id is cached by the caller so the onboarding
//! HTTP is never re-run once known. All three calls -- generate,
//! `loadCodeAssist`, `onboardUser` -- go to the ONE configured base: there
//! is no separate onboarding host, so a pinned base moves the whole lane.

use std::time::Duration;

use reqwest::{Client, RequestBuilder};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use routectl_core::identity::antigravity::{IDE_NAME, PINNED_IDE_VERSION, antigravity_user_agent};
use routectl_core::{Error, ParsedErrorBody, Result, sanitize_upstream_body};

use crate::upstream_error::{CarriedBody, UpstreamErrorRead};

// Wire constants. Kept private to this module: they are part of the
// Cloud Code dialect, not configurable provider knobs. The two host
// constants are the single source of the Cloud Code hosts and are
// re-exported from `gemini` so router-side surfaces never copy the literals.

/// Production Cloud Code host.
pub const PROD_BASE_URL: &str = "https://cloudcode-pa.googleapis.com";
/// Daily Cloud Code host -- the default for a `cloud-code` entry.
pub const DAILY_BASE_URL: &str = "https://daily-cloudcode-pa.googleapis.com";

/// The replacement id for a Cloud Code model id Google has deprecated
/// server-side, or `None` when `upstream` is not a known deprecated alias.
///
/// This mirrors GOOGLE'S server-side alias state, not a routectl policy: the
/// ids below still resolve on the Cloud Code lane today, but they resolve to
/// something other than what their name says, and Google churns the catalog
/// on a weekly cadence. The list is deliberately tiny -- exactly the two ids
/// routectl's own docs and examples recommended for the cloud-code lane, so
/// an operator who copied config from this repo gets told what to move to.
/// Ids circulating elsewhere are not listed: routectl never handed them out,
/// and guessing at another tool's aliases would warn on config routectl
/// knows nothing about.
///
/// Replacements are pinned from a live end-to-end verification against the
/// Cloud Code catalog; a future churn pass re-verifies and edits HERE, the
/// single home for the mapping.
///
/// Scope: the CLOUD CODE lane only. `gemini-2.5-flash` is a live, current id
/// on the native api-key REST surface -- a caller must gate on the
/// `cloud-code` auth mode before treating a hit here as a finding.
/// SEED-VERDICT: acceptance-seed -- the deprecated ids still resolve without
/// any rejection, so nothing upstream signals the drift; the mapping is a baked
/// prior re-verified by hand against the live catalog.
#[must_use]
pub const fn deprecated_alias_replacement(upstream: &str) -> Option<&'static str> {
    // Matching on bytes, not &str, is what lets this be `const fn`.
    match upstream.as_bytes() {
        b"gemini-2.5-flash" => Some("gemini-3.1-flash-lite"),
        b"gemini-2.5-pro" => Some("gemini-3.1-pro-low"),
        _ => None,
    }
}

pub const GENERATE_PATH: &str = "/v1internal:generateContent";
pub const STREAM_PATH: &str = "/v1internal:streamGenerateContent?alt=sse";
const LOAD_CODE_ASSIST_PATH: &str = "/v1internal:loadCodeAssist";
const ONBOARD_USER_PATH: &str = "/v1internal:onboardUser";

/// Pinned pending capture from a real client onboarding: the repro account
/// is already provisioned, so the fresh-account `onboardUser` path cannot
/// be observed live.
const GOOG_API_CLIENT: &str = "gl-node/22.21.1";

const DEFAULT_TIER: &str = "free-tier";

const ONBOARD_MAX_ATTEMPTS: u32 = 5;

/// Selects which Gemini wire dialect a provider speaks.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum GeminiAuthMode {
    /// Public `generativelanguage.googleapis.com` REST surface with an
    /// `x-goog-api-key` header.
    #[default]
    ApiKey,
    /// Cloud Code (`cloudcode-pa.googleapis.com`) with a bearer token and
    /// the request/response envelope.
    CloudCode,
}

/// Wrap a normalized inner request body in the Cloud Code envelope.
///
/// The inner `GenerateContentRequest` carries no top-level `model` field
/// (Gemini's `generateContent` puts the model in the URL); the Cloud Code
/// surface instead names the model in the envelope, so it is added here.
pub fn wrap_envelope(inner: Value, project_id: &str, model: &str) -> Value {
    json!({
        "project": project_id,
        "request": inner,
        "model": model,
    })
}

/// Unwrap a Cloud Code generate response. The upstream returns the real
/// `GenerateContentResponse` nested under a top-level `response` object;
/// peel it off so the shared response translator sees the same shape the
/// public REST surface returns. Lenient: a body that is not wrapped is
/// passed through unchanged (matches the reference's tolerance).
pub fn unwrap_response(raw: Value) -> Value {
    match raw.get("response") {
        Some(inner) if inner.is_object() => inner.clone(),
        _ => raw,
    }
}

/// Unwrap one SSE `data:` payload. Each streamed chunk is itself a
/// `{"response": {GenerateContentResponse}}` envelope; return the inner
/// object serialized so the shared SSE parser sees the bare partial
/// response. Anything that is not a wrapped object is returned unchanged.
pub fn unwrap_sse_data(data: &str) -> String {
    let parsed: Value = match serde_json::from_str(data) {
        Ok(v) => v,
        Err(_) => return data.to_string(),
    };
    match parsed.get("response") {
        Some(inner) if inner.is_object() => inner.to_string(),
        _ => data.to_string(),
    }
}

/// Apply `Authorization: Bearer <token>`, `Accept: */*` and
/// `Content-Type: application/json` to an onboarding request builder.
fn onboarding_headers(rb: RequestBuilder, token: &str) -> RequestBuilder {
    rb.header("authorization", format!("Bearer {token}"))
        .header("accept", "*/*")
        .header("content-type", "application/json")
}

/// Extract a project id from a Cloud Code JSON object. Tries
/// `cloudaicompanionProject`, `projectId`, then `project`; each value may
/// be a non-empty (trimmed) string, or an object whose `.id` is a
/// non-empty string. Returns `None` when nothing usable is present.
pub fn extract_project_id(obj: &Value) -> Option<String> {
    for key in ["cloudaicompanionProject", "projectId", "project"] {
        match obj.get(key) {
            Some(Value::String(s)) => {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
            Some(Value::Object(_)) => {
                if let Some(id) = obj[key].get("id").and_then(Value::as_str) {
                    let trimmed = id.trim();
                    if !trimmed.is_empty() {
                        return Some(trimmed.to_string());
                    }
                }
            }
            // TRANSLATION-DROP: structural -- a key of an unusable JSON type holds no project id; this reads an onboarding RESPONSE and translates no request content
            _ => {}
        }
    }
    None
}

/// Compute the onboarding tier from a `loadCodeAssist` response: the
/// `allowedTiers[]` entry flagged `isDefault`, else `currentTier.id`, else
/// the `free-tier` fallback.
pub fn default_tier(load_resp: &Value) -> String {
    if let Some(tiers) = load_resp.get("allowedTiers").and_then(Value::as_array) {
        for tier in tiers {
            let is_default = tier.get("isDefault").and_then(Value::as_bool) == Some(true);
            // TRANSLATION-DROP: structural -- a non-default tier is not this scan's subject; reads an onboarding RESPONSE and translates no request content
            if !is_default {
                continue;
            }
            if let Some(id) = tier.get("id").and_then(Value::as_str) {
                let trimmed = id.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_string();
                }
            }
        }
    }
    if let Some(id) = load_resp
        .get("currentTier")
        .and_then(|t| t.get("id"))
        .and_then(Value::as_str)
    {
        let trimmed = id.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    DEFAULT_TIER.to_string()
}

/// Trim and sanitize an upstream error body for inclusion in a routectl
/// Error. Two-pass, mirroring the shared reference pattern (bedrock):
/// `sanitize_upstream_body` trims edges, collapses HTML pages to a short
/// marker, scrubs, and caps length on a char boundary (never panics
/// mid-codepoint on multibyte UTF-8); `upstream_excerpt_for_log` then
/// scrubs the excerpt before it strips the control / ANSI chars the first
/// pass leaves and, when the excerpt runs past its shorter cap before or
/// after that scrub, cuts it and appends the truncation marker, so no cut
/// or filter lands ahead of a scrub and a cut excerpt never parses. Never
/// carries the bearer token (the token
/// is only ever set in the Authorization header, never echoed by these
/// endpoints in a body).
///
/// The redaction runs over the read's own parse, so the body is not parsed
/// again; a body with no parse (not JSON, over the cap, unparseable) goes
/// through the text redactor, which never parses an over-cap body.
fn clean_error_body(read: &UpstreamErrorRead) -> String {
    let redacted = match read.parsed().map(ParsedErrorBody::value) {
        Some(parsed) => routectl_core::redact_parsed_error_body(read.text(), parsed),
        None => routectl_core::redact_error_body_text(read.text()),
    };
    routectl_core::upstream_excerpt_for_log(&sanitize_upstream_body(&redacted))
}

/// Whether `err` signals that the resolved Cloud Code project no longer
/// applies (revoked, deleted, or never valid for this caller), so the
/// cached project id must be invalidated and re-resolved on the next
/// request. The signal is the bare Google canonical classifier only:
/// `PERMISSION_DENIED` or `NOT_FOUND` on an `Upstream` error.
///
/// Everything else is not a mismatch and leaves the cache untouched:
/// `UNAUTHENTICATED` (a credential problem, not a project one),
/// `RESOURCE_EXHAUSTED` (quota), any 5xx or transport-level (`status 0`)
/// failure, and any non-`Upstream` variant. No body-substring inspection --
/// the enum token is the whole signal.
pub(super) fn is_project_mismatch(err: &Error) -> bool {
    matches!(
        err,
        Error::Upstream { upstream_type: Some(t), .. }
            if &**t == "PERMISSION_DENIED" || &**t == "NOT_FOUND"
    )
}

/// The host (plus explicit port, when the URL carries one) of `base_url`,
/// for naming the egress host in an operator-facing diagnostic.
///
/// Parsed rather than substringed, for two reasons. The parser's host is the
/// host the request actually egressed to, so the diagnostic cannot name a
/// different authority than the one that answered. And `base_url` may carry
/// `user:pass@` credentials, which the raw string would leak into an error
/// body that reaches the caller and the logs -- the parsed host drops them.
/// A `base_url` with no parseable host cannot have produced an upstream
/// response at all, so that arm yields a neutral placeholder.
pub(super) fn host_label(base_url: &str) -> String {
    match reqwest::Url::parse(base_url) {
        Ok(url) => match (url.host_str(), url.port()) {
            (Some(host), Some(port)) => format!("{host}:{port}"),
            (Some(host), None) => host.to_string(),
            (None, _) => "unknown".to_string(),
        },
        Err(_) => "unknown".to_string(),
    }
}

/// Key [`annotate_host_rejection`] writes the diagnostic under when the
/// upstream body is a JSON object. Namespaced as routectl-owned so it can
/// never collide with a Google-authored field in the same envelope.
const HOST_REJECTION_HINT_KEY: &str = "routectl_hint";

/// Fixed diagnostic sentence appended by [`annotate_host_rejection`]. Names
/// possibilities only: on the Cloud Code lane a permission / not-found /
/// quota verdict from the host in play is indistinguishable from the same
/// verdict earned honestly, so the sentence must never assert a host
/// mismatch as fact.
const HOST_REJECTION_HINT: &str = "This Cloud Code request egressed to the host named above; a \
     rejection here can also come from serving on a host this seat is not entitled to. If the seat \
     serves on the other Cloud Code host, adjust `base_url` on the provider entry -- routectl does \
     not retry against a different host.";

/// Attach a fixed host-diagnostic sentence to the classes of Cloud Code
/// rejection a wrong-host lane can produce: the [`is_project_mismatch`] set
/// (`PERMISSION_DENIED` / `NOT_FOUND`) plus `RESOURCE_EXHAUSTED`. Every
/// other class -- `UNAUTHENTICATED`, any 5xx, a transport failure, any
/// non-`Upstream` variant -- returns unchanged, byte-identical.
///
/// A Cloud Code rejection body is a JSON error envelope, and the
/// client-facing sinks mine it by PARSING it (`error.message`,
/// `error.param`). So the diagnostic goes INSIDE the envelope under a
/// routectl-owned key rather than as a prose suffix: a suffix would break
/// the parse and cost the client the upstream's own message. Prose suffix
/// remains the fallback for a body that is not valid JSON.
///
/// The rebuild preserves the whole structured surface (`status`,
/// `retry_after`, `upstream_type`, `upstream_code`, `upstream_request_id`)
/// via `Error::upstream_full` + `with_upstream_request_id`, the same fields
/// [`map_onboarding_error`] sets: the router's class policy and breaker read
/// those fields, so a diagnostic that dropped one would silently change
/// routing behavior.
///
/// Diagnostic only: it never rewrites `base_url` and never issues a second
/// request against the other host.
pub(super) fn annotate_host_rejection(err: Error, effective_host: &str) -> Error {
    match err {
        Error::Upstream {
            provider,
            status,
            body,
            retry_after,
            upstream_type: Some(upstream_type),
            upstream_code,
            extras,
        } if is_host_sensitive_class(&upstream_type) => {
            let upstream_request_id = extras.request_id().map(String::from);
            Error::upstream_full(
                provider,
                status,
                annotated_rejection_body(&body, effective_host),
                retry_after,
                Some(String::from(upstream_type)),
                upstream_code.map(String::from),
            )
            .with_upstream_request_id(upstream_request_id)
        }
        other => other,
    }
}

/// Build the annotated body for a host-sensitive rejection.
///
/// JSON object: the hint is injected under
/// [`HOST_REJECTION_HINT_KEY`] inside the `error` object when the envelope
/// carries one (that is where a reader looks), else at the top level, and the
/// envelope is re-serialized so the client-facing extractors still parse it.
/// Anything else (non-JSON, or JSON that is not an object): fall back to the
/// prose suffix, since there is no envelope to preserve.
fn annotated_rejection_body(body: &str, effective_host: &str) -> String {
    let hint = format!("(cloud-code host: {effective_host}) {HOST_REJECTION_HINT}");
    let Some(mut envelope) = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .filter(serde_json::Value::is_object)
    else {
        return format!("{body} {hint}");
    };
    let target = match envelope.get_mut("error") {
        Some(err_obj) if err_obj.is_object() => err_obj,
        _ => &mut envelope,
    };
    if let Some(map) = target.as_object_mut() {
        map.insert(
            HOST_REJECTION_HINT_KEY.to_string(),
            serde_json::Value::String(hint.clone()),
        );
    }
    serde_json::to_string(&envelope).unwrap_or_else(|_| format!("{body} {hint}"))
}

/// The Google canonical classifiers a wrong-host Cloud Code lane can
/// produce: the [`is_project_mismatch`] set plus the quota verdict. Any
/// other token is left alone by [`annotate_host_rejection`].
fn is_host_sensitive_class(upstream_type: &str) -> bool {
    matches!(
        upstream_type,
        "PERMISSION_DENIED" | "NOT_FOUND" | "RESOURCE_EXHAUSTED"
    )
}

/// Map an onboarding (`loadCodeAssist` / `onboardUser`) HTTP failure into a
/// routectl upstream error, preserving the Google Cloud Code classifier
/// (`error.status` / `error.code`) and any rate-limit reset hint, so a
/// `RESOURCE_EXHAUSTED` / `UNAUTHENTICATED` is not collapsed into an
/// indistinguishable generic 429 / 401.
///
/// Google's envelope is `{"error":{"code":<num>,"status":"<CANONICAL>"}}`:
/// `status` becomes the upstream type and the numeric `code` the upstream
/// code. The classifier lifts from the read's one capped parse, so a body
/// over [`routectl_core::MAX_ERROR_BODY_BYTES`] lifts nothing.
///
/// When `hit_cap` is set the body was truncated at the shared response-body
/// cap and is untrustworthy: the client-facing message collapses to the
/// fixed cap-exceeded text (never echoing truncated bytes) while the
/// classifier enum tokens still lift when the prefix happens to parse.
fn map_onboarding_error(
    provider_id: &str,
    status: u16,
    headers: &reqwest::header::HeaderMap,
    body_text: &str,
    hit_cap: bool,
) -> Error {
    let read = UpstreamErrorRead::from_parts(status, headers, body_text, hit_cap);
    let tokens = read.parsed().map_or((None, None), |p| {
        crate::upstream_error::lift_nested_status_tokens(p.value())
    });
    let carried = if hit_cap {
        CarriedBody::Own(crate::http_client::body_cap_exceeded_message())
    } else {
        let cleaned = clean_error_body(&read);
        if cleaned == read.text() {
            CarriedBody::Original
        } else {
            CarriedBody::Replacement(cleaned)
        }
    };
    let retry_after = read.retry_after();
    read.into_error_with_tokens(provider_id, carried, retry_after, tokens)
}

/// POST `loadCodeAssist` and return the parsed JSON response. The caller
/// reads the project id (or computes the default tier) from it.
pub async fn load_code_assist(
    client: &Client,
    token: &str,
    base: &str,
    provider_id: &str,
) -> Result<Value> {
    let url = format!("{}{}", base.trim_end_matches('/'), LOAD_CODE_ASSIST_PATH);
    let body = json!({"metadata": {"ideType": "ANTIGRAVITY"}});
    let rb =
        onboarding_headers(client.post(&url), token).header("user-agent", antigravity_user_agent());
    let resp = rb
        .json(&body)
        .send()
        .await
        .map_err(|e| crate::http_client::send_error(provider_id, Some(base), &e))?;

    let status = resp.status().as_u16();
    if (300..400).contains(&status) {
        return Err(crate::http_client::redirect_not_followed_error(provider_id));
    }
    let headers = resp.headers().clone();
    let content_length = resp.content_length();
    let (bytes, hit_cap) = match crate::http_client::read_body_capped(
        resp,
        crate::http_client::MAX_RESPONSE_BODY_BYTES,
    )
    .await
    {
        Ok(read) => read,
        // A mid-read transport failure on an error response is not a cap
        // trip: degrade to an empty body plus a WARN so the real upstream
        // status is preserved, matching the five sibling error-body paths.
        // A read failure on a 2xx still surfaces as a transport error below.
        Err(e) if status >= 400 => {
            tracing::warn!(
                provider = %provider_id,
                status,
                error = %e,
                "failed to read upstream error body",
            );
            (Vec::new(), false)
        }
        Err(e) => return Err(Error::upstream_own(provider_id, 0, e.to_string())),
    };
    let body_text = String::from_utf8_lossy(&bytes);
    if status >= 400 {
        if hit_cap {
            crate::http_client::warn_body_cap(provider_id, status, content_length, "error_body");
        }
        return Err(map_onboarding_error(
            provider_id,
            status,
            &headers,
            &body_text,
            hit_cap,
        ));
    }
    if hit_cap {
        crate::http_client::warn_body_cap(provider_id, status, content_length, "success_body");
        return Err(Error::upstream_own(
            provider_id,
            502,
            crate::http_client::body_cap_exceeded_message(),
        ));
    }
    serde_json::from_str(&body_text).map_err(|e| {
        Error::Internal(format!(
            "gemini provider `{provider_id}`: loadCodeAssist decode failed: {e}"
        ))
    })
}

/// POST `onboardUser` (polled up to `ONBOARD_MAX_ATTEMPTS`) and return the
/// resolved project id. On a 200 with `done == true`, reads the id from the
/// nested `response` object; otherwise sleeps `poll_interval` and retries.
/// A non-200 is a hard error; a 2xx other than 200 is
/// `Error::NormalizeResponse`, so its status never reaches the client.
/// Exhausting the attempts is a hard error.
pub async fn onboard_user(
    client: &Client,
    token: &str,
    base: &str,
    tier_id: &str,
    poll_interval: Duration,
    provider_id: &str,
) -> Result<String> {
    let url = format!("{}{}", base.trim_end_matches('/'), ONBOARD_USER_PATH);
    let body = json!({
        "tier_id": tier_id,
        "metadata": {
            "ide_type": "ANTIGRAVITY",
            "ide_version": PINNED_IDE_VERSION,
            "ide_name": IDE_NAME,
        },
    });

    for attempt in 0..ONBOARD_MAX_ATTEMPTS {
        let rb = onboarding_headers(client.post(&url), token)
            .header("user-agent", antigravity_user_agent())
            .header("x-goog-api-client", GOOG_API_CLIENT);
        let resp = rb
            .json(&body)
            .send()
            .await
            .map_err(|e| crate::http_client::send_error(provider_id, Some(base), &e))?;

        let status = resp.status().as_u16();
        if (300..400).contains(&status) {
            return Err(crate::http_client::redirect_not_followed_error(provider_id));
        }
        if (201..300).contains(&status) {
            return Err(Error::normalize_response(
                provider_id,
                format!("onboardUser answered HTTP {status}, expected 200"),
            ));
        }
        let headers = resp.headers().clone();
        let content_length = resp.content_length();
        let (bytes, hit_cap) = match crate::http_client::read_body_capped(
            resp,
            crate::http_client::MAX_RESPONSE_BODY_BYTES,
        )
        .await
        {
            Ok(read) => read,
            // A mid-read transport failure on an error response is not a cap
            // trip: degrade to an empty body plus a WARN so the real upstream
            // status is preserved, matching the five sibling error-body paths.
            // A read failure on a 2xx still surfaces as a transport error below.
            Err(e) if status >= 400 => {
                tracing::warn!(
                    provider = %provider_id,
                    status,
                    error = %e,
                    "failed to read upstream error body",
                );
                (Vec::new(), false)
            }
            Err(e) => return Err(Error::upstream_own(provider_id, 0, e.to_string())),
        };
        let body_text = String::from_utf8_lossy(&bytes);
        if status != 200 {
            if hit_cap {
                crate::http_client::warn_body_cap(
                    provider_id,
                    status,
                    content_length,
                    "error_body",
                );
            }
            return Err(map_onboarding_error(
                provider_id,
                status,
                &headers,
                &body_text,
                hit_cap,
            ));
        }
        if hit_cap {
            crate::http_client::warn_body_cap(provider_id, status, content_length, "success_body");
            return Err(Error::upstream_own(
                provider_id,
                502,
                crate::http_client::body_cap_exceeded_message(),
            ));
        }

        let data: Value = serde_json::from_str(&body_text).map_err(|e| {
            Error::Internal(format!(
                "gemini provider `{provider_id}`: onboardUser decode failed: {e}"
            ))
        })?;

        if data.get("done").and_then(Value::as_bool) == Some(true) {
            let project = data
                .get("response")
                .filter(|r| r.is_object())
                .and_then(extract_project_id);
            return project.ok_or_else(|| {
                Error::Internal(format!(
                    "gemini provider `{provider_id}`: onboardUser completed without a project id; if this seat already has a Cloud Code project, set cloud_project_id on the provider entry"
                ))
            });
        }

        // Wait between polls only -- never after the final attempt, so an
        // account that never provisions surfaces the error without an
        // extra idle delay.
        if attempt + 1 < ONBOARD_MAX_ATTEMPTS {
            tokio::time::sleep(poll_interval).await;
        }
    }

    Err(Error::Internal(format!(
        "gemini provider `{provider_id}`: onboardUser did not complete after {ONBOARD_MAX_ATTEMPTS} attempts"
    )))
}

/// Resolve the Cloud Code project id: read it from `loadCodeAssist`, or
/// onboard via `onboardUser` when no project is provisioned yet. Ports the
/// reference `FetchProjectID` flow. Both calls target the same `base` as
/// generate.
pub async fn resolve_project_id(
    client: &Client,
    token: &str,
    base: &str,
    poll_interval: Duration,
    provider_id: &str,
) -> Result<String> {
    let load_resp = load_code_assist(client, token, base, provider_id).await?;
    if let Some(project) = extract_project_id(&load_resp) {
        return Ok(project);
    }
    let tier = default_tier(&load_resp);
    onboard_user(client, token, base, &tier, poll_interval, provider_id).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn wrap_envelope_shapes_project_request_model() {
        let inner = json!({"contents": [{"role": "user"}]});
        let env = wrap_envelope(inner, "proj-1", "gemini-2.5-pro");
        assert_eq!(env["project"], "proj-1");
        assert_eq!(env["model"], "gemini-2.5-pro");
        assert!(env["request"]["contents"].is_array());
    }

    #[test]
    fn unwrap_response_peels_response_object() {
        let raw = json!({"response": {"candidates": []}});
        let inner = unwrap_response(raw);
        assert!(inner.get("candidates").is_some());
        assert!(inner.get("response").is_none());
    }

    #[test]
    fn unwrap_response_passes_through_unwrapped() {
        let raw = json!({"candidates": []});
        let inner = unwrap_response(raw.clone());
        assert_eq!(inner, raw);
    }

    #[test]
    fn unwrap_sse_data_peels_response_object() {
        let data = r#"{"response":{"candidates":[{"index":0}]}}"#;
        let out = unwrap_sse_data(data);
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert!(parsed.get("candidates").is_some());
        assert!(parsed.get("response").is_none());
    }

    #[test]
    fn unwrap_sse_data_passes_through_non_envelope() {
        let data = r#"{"candidates":[]}"#;
        assert_eq!(unwrap_sse_data(data), data);
    }

    #[test]
    fn unwrap_sse_data_passes_through_non_json() {
        let data = "not json";
        assert_eq!(unwrap_sse_data(data), data);
    }

    #[test]
    fn extract_project_id_from_string() {
        let obj = json!({"cloudaicompanionProject": "proj-xyz"});
        assert_eq!(extract_project_id(&obj).as_deref(), Some("proj-xyz"));
    }

    #[test]
    fn extract_project_id_trims_and_skips_empty() {
        let obj = json!({"cloudaicompanionProject": "  ", "projectId": "  p2  "});
        assert_eq!(extract_project_id(&obj).as_deref(), Some("p2"));
    }

    #[test]
    fn extract_project_id_from_object_id() {
        let obj = json!({"project": {"id": "proj-obj"}});
        assert_eq!(extract_project_id(&obj).as_deref(), Some("proj-obj"));
    }

    #[test]
    fn extract_project_id_none_when_absent() {
        let obj = json!({"other": "value"});
        assert!(extract_project_id(&obj).is_none());
    }

    #[test]
    fn default_tier_picks_is_default() {
        let resp = json!({"allowedTiers": [
            {"id": "free-tier", "isDefault": false},
            {"id": "pro-tier", "isDefault": true},
        ]});
        assert_eq!(default_tier(&resp), "pro-tier");
    }

    #[test]
    fn default_tier_falls_back_to_current_tier() {
        let resp = json!({"currentTier": {"id": "cur-tier"}});
        assert_eq!(default_tier(&resp), "cur-tier");
    }

    #[test]
    fn default_tier_falls_back_to_free_tier() {
        let resp = json!({});
        assert_eq!(default_tier(&resp), "free-tier");
    }

    #[test]
    fn clean_error_body_handles_multibyte_and_strips_control_chars() {
        // A body far longer than the old fixed 500-byte cap whose byte 500
        // lands inside a multibyte UTF-8 sequence used to panic on a raw
        // byte slice ("byte index 500 is not a char boundary"). It also
        // embeds control / ANSI chars an upstream could use for log
        // injection. Build it, clean it, and assert: no panic, and the
        // control chars do not survive.
        let mut body = String::new();
        body.push('\u{1b}'); // ESC (ANSI control), never trimmed
        body.push('\r');
        body.push('\n');
        for _ in 0..300 {
            body.push('\u{1F680}'); // 4-byte rocket emoji -> ~1200 bytes
        }

        // Must not panic on the mid-codepoint boundary.
        let read =
            UpstreamErrorRead::from_parts(500, &reqwest::header::HeaderMap::new(), body, false);
        let cleaned = clean_error_body(&read);

        assert!(!cleaned.contains('\r'), "CR must be stripped");
        assert!(!cleaned.contains('\n'), "LF must be stripped");
        assert!(!cleaned.contains('\u{1b}'), "ESC must be stripped");
    }

    #[test]
    fn clean_error_body_is_written_anew_with_a_credential_named_key() {
        let body = r#"{"access_token":["TOKEN-SENTINEL"],"access_token":"<redacted len=7>"}"#;
        let headers = reqwest::header::HeaderMap::new();
        let read = UpstreamErrorRead::from_parts(500, &headers, body, false);

        let cleaned = clean_error_body(&read);

        assert_eq!(cleaned, r#"{"access_token":"[redacted]"}"#);
    }

    /// Run `f` and count the capped error-body parses it ran, with logging
    /// off so no log sink redacts its own copy of the body.
    fn capped_parses_during<T>(f: impl FnOnce() -> T) -> (T, usize) {
        tracing::subscriber::with_default(tracing::subscriber::NoSubscriber::default(), || {
            let before = routectl_core::test_utils::capped_parse_count();
            let out = f();
            (
                out,
                routectl_core::test_utils::capped_parse_count() - before,
            )
        })
    }

    #[test]
    fn onboarding_error_parses_once_and_lifts_classifier() {
        let quota = r#"{"error":{"code":429,"status":"RESOURCE_EXHAUSTED","message":"quota"}}"#;
        let over_cap = format!(
            r#"{{"error":{{"code":429,"status":"RESOURCE_EXHAUSTED","message":"{}"}}}}"#,
            "x".repeat(routectl_core::MAX_ERROR_BODY_BYTES)
        );
        let plain = "503 Service Unavailable (plain text)";
        // (name, body, parses, lifted (type, code))
        let cases = [
            (
                "in-cap envelope",
                quota,
                1,
                Some(("RESOURCE_EXHAUSTED", "429")),
            ),
            ("over the error-body cap", over_cap.as_str(), 0, None),
            ("plain text", plain, 0, None),
        ];
        for (name, body, want_parses, want_lifted) in cases {
            let (err, parses) = capped_parses_during(|| {
                map_onboarding_error(
                    "gemini-cc",
                    429,
                    &reqwest::header::HeaderMap::new(),
                    body,
                    false,
                )
            });

            assert_eq!(parses, want_parses, "{name}");
            let Error::Upstream {
                status,
                upstream_type,
                upstream_code,
                ..
            } = &err
            else {
                panic!("{name}: expected Error::Upstream, got {err:?}");
            };
            assert_eq!(*status, 429, "{name}");
            assert_eq!(
                upstream_type.as_deref(),
                want_lifted.map(|(t, _)| t),
                "{name}"
            );
            assert_eq!(
                upstream_code.as_deref(),
                want_lifted.map(|(_, c)| c),
                "{name}"
            );
            assert_eq!(
                err.parsed_body().is_some(),
                want_parses == 1,
                "{name}: the carried parse is the read's"
            );
        }
    }

    #[test]
    fn onboarding_error_preserves_google_classifier() {
        // Arrange: an UNAUTHENTICATED body that a bare Error::upstream
        // would have collapsed into an indistinguishable generic 401.
        let body = r#"{"error":{"code":401,"status":"UNAUTHENTICATED","message":"bad token"}}"#;

        // Act
        let err = map_onboarding_error(
            "gemini-cc",
            401,
            &reqwest::header::HeaderMap::new(),
            body,
            false,
        );

        // Assert: the classifier survives onto the canonical error.
        match err {
            Error::Upstream {
                status,
                upstream_type,
                upstream_code,
                ..
            } => {
                assert_eq!(status, 401);
                assert_eq!(upstream_type.as_deref(), Some("UNAUTHENTICATED"));
                assert_eq!(upstream_code.as_deref(), Some("401"));
            }
            other => panic!("expected Error::Upstream, got {other:?}"),
        }
    }

    #[test]
    fn onboarding_error_over_cap_hides_prefix_and_lifts_classifier() {
        // On a cap trip the classifier still lifts from the (parseable)
        // prefix, but the client body collapses to the fixed cap message --
        // the truncated prefix is never echoed -- and the status is preserved.
        let prefix = r#"{"error":{"code":429,"status":"RESOURCE_EXHAUSTED","message":"secret upstream detail"}}"#;

        let err = map_onboarding_error(
            "gemini-cc",
            429,
            &reqwest::header::HeaderMap::new(),
            prefix,
            true,
        );

        match err {
            Error::Upstream {
                status,
                upstream_type,
                upstream_code,
                body,
                ..
            } => {
                assert_eq!(status, 429, "original status preserved on cap trip");
                assert_eq!(
                    upstream_type.as_deref(),
                    Some("RESOURCE_EXHAUSTED"),
                    "classifier must lift from a parseable prefix"
                );
                assert_eq!(upstream_code.as_deref(), Some("429"));
                assert_eq!(
                    body,
                    crate::http_client::body_cap_exceeded_message(),
                    "client body must be the fixed cap message, never the prefix"
                );
                assert!(
                    !body.contains("secret upstream detail"),
                    "truncated prefix must not be echoed: {body}"
                );
            }
            other => panic!("expected Error::Upstream, got {other:?}"),
        }
    }

    #[test]
    fn deprecated_alias_replacement_maps_only_the_two_doc_recommended_ids() {
        assert_eq!(
            deprecated_alias_replacement("gemini-2.5-flash"),
            Some("gemini-3.1-flash-lite")
        );
        assert_eq!(
            deprecated_alias_replacement("gemini-2.5-pro"),
            Some("gemini-3.1-pro-low")
        );
        // The replacements themselves, near-miss ids, and the empty string
        // must not map -- otherwise the WARN would tell an operator to
        // change config that is already correct.
        for current in [
            "gemini-3.1-flash-lite",
            "gemini-3.1-pro-low",
            "gemini-2.5-flash-lite",
            "gemini-2.5-flash-thinking",
            "gemini-2.5-flash ",
            "GEMINI-2.5-FLASH",
            "",
        ] {
            assert_eq!(
                deprecated_alias_replacement(current),
                None,
                "`{current}` must not be treated as a deprecated alias"
            );
        }
    }

    fn upstream_with_type(status: u16, upstream_type: &str) -> Error {
        Error::upstream_full(
            "gemini:test",
            status,
            "{}",
            None,
            Some(upstream_type.to_string()),
            Some(status.to_string()),
        )
    }

    #[test]
    fn is_project_mismatch_true_for_permission_denied_and_not_found() {
        assert!(is_project_mismatch(&upstream_with_type(
            403,
            "PERMISSION_DENIED"
        )));
        assert!(is_project_mismatch(&upstream_with_type(404, "NOT_FOUND")));
    }

    #[test]
    fn is_project_mismatch_false_for_auth_quota_and_server_errors() {
        assert!(!is_project_mismatch(&upstream_with_type(
            401,
            "UNAUTHENTICATED"
        )));
        assert!(!is_project_mismatch(&upstream_with_type(
            429,
            "RESOURCE_EXHAUSTED"
        )));
        assert!(!is_project_mismatch(&upstream_with_type(500, "INTERNAL")));
        // Transport-level failure: status 0, no classifier token.
        assert!(!is_project_mismatch(&Error::upstream(
            "gemini:test",
            0,
            "connection reset"
        )));
    }

    #[test]
    fn is_project_mismatch_false_for_non_upstream_variant() {
        assert!(!is_project_mismatch(&Error::Auth("token expired".into())));
    }

    /// Full-surface upstream error: every structured field populated, so a
    /// rebuild that drops one is visible. The body is the JSON error envelope
    /// a real Cloud Code rejection carries.
    fn full_upstream(status: u16, upstream_type: &str) -> Error {
        Error::upstream_full(
            "gemini:test",
            status,
            serde_json::json!({
                "error": {
                    "code": status,
                    "message": "original upstream message",
                    "status": upstream_type,
                    "param": "project",
                }
            })
            .to_string(),
            Some(Duration::from_secs(31)),
            Some(upstream_type.to_string()),
            Some(status.to_string()),
        )
        .with_upstream_request_id(Some("req-abc".to_string()))
    }

    #[test]
    fn annotate_host_rejection_preserves_the_whole_structured_surface() {
        for (status, upstream_type) in [
            (403, "PERMISSION_DENIED"),
            (404, "NOT_FOUND"),
            (429, "RESOURCE_EXHAUSTED"),
        ] {
            // Arrange
            let err = full_upstream(status, upstream_type);

            // Act
            let annotated = annotate_host_rejection(err, "daily-cloudcode-pa.googleapis.com");

            // Assert
            assert_eq!(annotated.upstream_request_id(), Some("req-abc"));
            match annotated {
                Error::Upstream {
                    provider,
                    status: got_status,
                    body,
                    retry_after,
                    upstream_type: got_type,
                    upstream_code,
                    ..
                } => {
                    assert_eq!(provider, "gemini:test");
                    assert_eq!(got_status, status, "status must survive the rebuild");
                    assert_eq!(
                        retry_after,
                        Some(Duration::from_secs(31)),
                        "retry_after drives breaker parking and must survive"
                    );
                    assert_eq!(got_type.as_deref(), Some(upstream_type));
                    assert_eq!(upstream_code.as_deref(), Some(status.to_string().as_str()));

                    let parsed: serde_json::Value = serde_json::from_str(&body).expect(
                        "the annotated body must stay parseable JSON -- the client-facing \
                         extractors mine it by parsing",
                    );
                    assert_eq!(
                        parsed["error"]["message"], "original upstream message",
                        "the upstream's own message must survive: {body}"
                    );
                    assert_eq!(
                        parsed["error"]["param"], "project",
                        "the upstream's own param must survive: {body}"
                    );
                    assert_eq!(parsed["error"]["status"], upstream_type);
                    let hint = parsed["error"][HOST_REJECTION_HINT_KEY]
                        .as_str()
                        .unwrap_or_else(|| {
                            panic!("hint must land inside the error object: {body}")
                        });
                    assert!(
                        hint.contains("daily-cloudcode-pa.googleapis.com"),
                        "the hint must name the effective host: {hint}"
                    );
                    assert!(
                        hint.contains("base_url"),
                        "the hint must name the recovery knob: {hint}"
                    );
                }
                other => panic!("expected Error::Upstream, got {other:?}"),
            }
        }
    }

    #[test]
    fn annotate_host_rejection_injects_at_top_level_without_an_error_object() {
        let err = Error::upstream_full(
            "gemini:test",
            403,
            "{\"message\":\"forbidden\"}",
            None,
            Some("PERMISSION_DENIED".to_string()),
            None,
        );

        let annotated = annotate_host_rejection(err, "cloudcode-pa.googleapis.com");

        let body = upstream_body(&annotated);
        let parsed: serde_json::Value =
            serde_json::from_str(&body).expect("body must stay JSON: {body}");
        assert_eq!(parsed["message"], "forbidden", "siblings preserved: {body}");
        assert!(
            parsed[HOST_REJECTION_HINT_KEY]
                .as_str()
                .is_some_and(|hint| hint.contains("cloudcode-pa.googleapis.com")),
            "the hint goes top-level when there is no error object: {body}"
        );
    }

    #[test]
    fn annotate_host_rejection_suffixes_prose_onto_a_non_json_body() {
        // Nothing to preserve in a non-JSON body (an HTML gateway page, a
        // cap-exceeded placeholder), so the prose suffix is the fallback.
        let err = Error::upstream_full(
            "gemini:test",
            429,
            "quota exceeded",
            None,
            Some("RESOURCE_EXHAUSTED".to_string()),
            None,
        );

        let body = upstream_body(&annotate_host_rejection(
            err,
            "daily-cloudcode-pa.googleapis.com",
        ));

        assert!(
            body.starts_with("quota exceeded"),
            "the upstream detail stays ahead of the suffix: {body}"
        );
        assert!(
            body.contains("daily-cloudcode-pa.googleapis.com") && body.contains("base_url"),
            "the suffix must name the host and the recovery knob: {body}"
        );
    }

    /// Pull the body out of an `Error::Upstream`, panicking on any other
    /// variant.
    fn upstream_body(err: &Error) -> String {
        match err {
            Error::Upstream { body, .. } => body.clone(),
            other => panic!("expected Error::Upstream, got {other:?}"),
        }
    }

    #[test]
    fn annotate_host_rejection_never_asserts_a_mismatch_as_fact() {
        let annotated = annotate_host_rejection(
            full_upstream(429, "RESOURCE_EXHAUSTED"),
            "daily-cloudcode-pa.googleapis.com",
        );
        let body = annotated.to_string();
        assert!(
            body.contains("can also come from"),
            "the sentence must stay hedged -- a quota verdict on the daily host is \
             indistinguishable from real quota: {body}"
        );
    }

    #[test]
    fn annotate_host_rejection_passes_other_classes_through_unchanged() {
        // UNAUTHENTICATED is a credential verdict and a 500 is a server
        // fault: neither says anything about which host served, so both must
        // come back byte-identical.
        for (status, upstream_type) in [(401, "UNAUTHENTICATED"), (500, "INTERNAL")] {
            let before = full_upstream(status, upstream_type);
            let before_debug = format!("{before:?}");
            let after = annotate_host_rejection(before, "cloudcode-pa.googleapis.com");
            assert_eq!(
                format!("{after:?}"),
                before_debug,
                "{upstream_type} must pass through unmodified"
            );
        }
    }

    #[test]
    fn annotate_host_rejection_passes_unclassified_and_non_upstream_errors_through() {
        // No classifier token lifted (transport failure), and a non-Upstream
        // variant: the annotation has nothing to key on in either case.
        let transport = Error::upstream("gemini:test", 0, "connection reset");
        let transport_debug = format!("{transport:?}");
        assert_eq!(
            format!(
                "{:?}",
                annotate_host_rejection(transport, "cloudcode-pa.googleapis.com")
            ),
            transport_debug
        );

        let auth = Error::Auth("token expired".into());
        let auth_debug = format!("{auth:?}");
        assert_eq!(
            format!(
                "{:?}",
                annotate_host_rejection(auth, "cloudcode-pa.googleapis.com")
            ),
            auth_debug
        );
    }

    #[test]
    fn host_label_names_the_parsed_host_and_drops_credentials() {
        assert_eq!(
            host_label(DAILY_BASE_URL),
            "daily-cloudcode-pa.googleapis.com"
        );
        assert_eq!(host_label(PROD_BASE_URL), "cloudcode-pa.googleapis.com");
        assert_eq!(
            host_label("https://cloudcode-pa.googleapis.com/v1internal:generateContent"),
            "cloudcode-pa.googleapis.com",
            "the path must not reach the label"
        );
        assert_eq!(
            host_label("http://127.0.0.1:8080/v1internal"),
            "127.0.0.1:8080",
            "an explicit port disambiguates a local test host"
        );
        // A credentials prefix would otherwise ride into an error body that
        // reaches the caller and the logs.
        assert_eq!(
            host_label("https://user:pass@cloudcode-pa.googleapis.com"),
            "cloudcode-pa.googleapis.com"
        );
        assert!(
            !host_label("https://user:pass@cloudcode-pa.googleapis.com").contains("pass"),
            "the label must never carry a credential"
        );
        assert_eq!(host_label("not a url"), "unknown");
    }

    /// Spawn a one-shot raw TCP server that replies with `status` and a
    /// chunked body that dies mid-stream (one partial chunk, then the socket
    /// closes without the terminating `0\r\n\r\n`). wiremock always sends a
    /// complete, honest-length response, so a raw socket is the only way to
    /// drive a mid-read transport failure while the status line is intact.
    async fn spawn_mid_read_failure_server(status: u16) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf).await;
            let head = format!(
                "HTTP/1.1 {status} X\r\n\
                 Content-Type: application/json\r\n\
                 Transfer-Encoding: chunked\r\n\
                 \r\n"
            );
            let _ = socket.write_all(head.as_bytes()).await;
            // One partial chunk, then drop -- no terminating chunk, so the
            // client sees an incomplete message mid-body.
            let _ = socket.write_all(b"10\r\n{\"error\":{\"code").await;
            let _ = socket.flush().await;
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn load_code_assist_mid_read_failure_preserves_status_and_warns() {
        let base = spawn_mid_read_failure_server(500).await;
        let client = Client::new();

        let (result, events) =
            routectl_testkit::with_capture(load_code_assist(&client, "tok", &base, "gemini-cc"))
                .await;

        match result.expect_err("a mid-read transport failure must be an error") {
            Error::Upstream { status, body, .. } => {
                assert_eq!(status, 500, "the real upstream status is preserved, not 0");
                assert!(
                    body.is_empty(),
                    "an unreadable error body degrades to empty, got {body:?}"
                );
            }
            other => panic!("expected Error::Upstream, got {other:?}"),
        }
        assert!(
            events
                .iter()
                .any(|e| e.message == "failed to read upstream error body"),
            "the error-body read failure must emit the shared WARN"
        );
    }

    #[tokio::test]
    async fn onboard_user_never_reports_a_success_status_as_the_error_status() {
        for status in [201, 202, 204, 299] {
            let server = wiremock::MockServer::start().await;
            wiremock::Mock::given(wiremock::matchers::method("POST"))
                .respond_with(wiremock::ResponseTemplate::new(status))
                .expect(1)
                .mount(&server)
                .await;

            let result = onboard_user(
                &Client::new(),
                "tok",
                &server.uri(),
                "free-tier",
                Duration::from_millis(0),
                "gemini-cc",
            )
            .await;

            match result.expect_err("only a 200 completes onboarding") {
                Error::NormalizeResponse(provider, _) => assert_eq!(provider, "gemini-cc"),
                other => panic!("HTTP {status}: expected Error::NormalizeResponse, got {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn onboard_user_mid_read_failure_preserves_status_and_warns() {
        let base = spawn_mid_read_failure_server(500).await;
        let client = Client::new();

        let (result, events) = routectl_testkit::with_capture(onboard_user(
            &client,
            "tok",
            &base,
            "free-tier",
            Duration::from_millis(0),
            "gemini-cc",
        ))
        .await;

        match result.expect_err("a mid-read transport failure must be an error") {
            Error::Upstream { status, body, .. } => {
                assert_eq!(status, 500, "the real upstream status is preserved, not 0");
                assert!(
                    body.is_empty(),
                    "an unreadable error body degrades to empty, got {body:?}"
                );
            }
            other => panic!("expected Error::Upstream, got {other:?}"),
        }
        assert!(
            events
                .iter()
                .any(|e| e.message == "failed to read upstream error body"),
            "the error-body read failure must emit the shared WARN"
        );
    }
}
