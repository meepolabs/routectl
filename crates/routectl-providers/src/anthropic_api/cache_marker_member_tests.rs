//! The unmodeled members of a cache marker (`scope` and any other) on the
//! anthropic-api and Mantle Anthropic lanes: forwarded, unless the request
//! withholds the member's gating beta from the lane, or comes from another
//! dialect; then removed, counted once and declared at the client pointer.

use routectl_core::wire_check::{EditKind, EditSite, LaneClass, Leg, WireTap, diff};
use routectl_core::{ChatRequest, Provider, RequestProvenance};
use serde_json::{Value, json};

use super::{AnthropicApiConfig, AnthropicApiProvider, LANE};

const SCOPE_BETA: &str = "prompt-caching-scope-2026-01-05";
const CLASS: &str = "cache_control_members_dropped";

/// The client body: `scope` on a system block and a content block, plus an
/// unrelated member beside it on the content block.
fn client_body() -> Value {
    json!({
        "model": "claude-x",
        "max_tokens": 1024,
        "system": [{"type": "text", "text": "rules",
                    "cache_control": {"type": "ephemeral", "scope": "global"}}],
        "messages": [{"role": "user", "content": [
            {"type": "text", "text": "hi",
             "cache_control": {"type": "ephemeral", "ttl": "5m", "scope": "global",
                               "x_future": 1}}]}],
    })
}

fn request(withheld: &[&str], provenance: RequestProvenance) -> (ChatRequest, WireTap) {
    let mut req: ChatRequest =
        serde_json::from_value(client_body()).expect("fixture is a canonical request");
    req.routectl_internal.provenance = provenance;
    req.routectl_internal.withheld_betas = withheld.iter().map(|f| (*f).to_string()).collect();
    req.anthropic_beta = withheld.iter().map(|f| (*f).to_string()).collect();
    let tap = WireTap::admitted();
    req.routectl_internal.wire_tap = Some(tap.clone());
    (req, tap)
}

fn direct() -> AnthropicApiProvider {
    let mut cfg = AnthropicApiConfig::new("direct", "k");
    cfg.base_url = "https://anthropic-compatible.example".into();
    AnthropicApiProvider::new(cfg)
}

fn drop_count() -> u64 {
    crate::translation_drop_metrics::translation_drop_snapshot()
        .into_iter()
        .find(|e| e.lane == LANE && e.drop_class == CLASS)
        .map_or(0, |e| e.drop_count)
}

fn member_strips(tap: &WireTap) -> Vec<(EditKind, String)> {
    tap.take_request()
        .edits(Leg::Request)
        .iter()
        .filter(|edit| edit.site() == EditSite::CacheMarkerMemberStrip)
        .map(|edit| (edit.kind(), edit.path().to_string()))
        .collect()
}

fn owned(rows: &[(EditKind, &str)]) -> Vec<(EditKind, String)> {
    rows.iter().map(|(k, p)| (*k, (*p).to_string())).collect()
}

/// Assemble `req` on `provider`, returning the body and the drop-count delta.
fn assemble(provider: &AnthropicApiProvider, req: &ChatRequest) -> (Value, u64) {
    let before = drop_count();
    let body = provider.normalize_request(req).expect("assembles");
    (body, drop_count() - before)
}

#[test]
fn scope_reaches_the_direct_wire_and_the_fidelity_diff_is_clean_when_nothing_is_withheld() {
    let (req, tap) = request(&[], RequestProvenance::AnthropicIngress);

    let (body, counted) = assemble(&direct(), &req);

    assert_eq!(body["system"][0]["cache_control"]["scope"], "global");
    assert_eq!(
        body["messages"][0]["content"][0]["cache_control"]["x_future"],
        1
    );
    assert_eq!(counted, 0);
    let edits = tap.take_request().edits(Leg::Request).to_vec();
    let cache_findings: Vec<String> = diff(&client_body(), &body, LaneClass::Fidelity, &edits)
        .findings
        .iter()
        .map(|f| f.path.as_str().to_string())
        .filter(|p| p.contains("cache_control"))
        .collect();
    assert!(cache_findings.is_empty(), "{cache_findings:?}");
}

#[test]
fn a_withheld_scope_beta_drops_scope_counts_once_and_declares_it_on_anthropic_api() {
    let (req, tap) = request(&[SCOPE_BETA], RequestProvenance::AnthropicIngress);

    let (body, counted) = assemble(&direct(), &req);

    assert!(
        body["system"][0]["cache_control"].get("scope").is_none(),
        "{body}"
    );
    let marker = &body["messages"][0]["content"][0]["cache_control"];
    assert!(marker.get("scope").is_none(), "{body}");
    assert_eq!(marker["x_future"], 1, "an unrelated member still rides");
    assert_eq!(marker["ttl"], "5m");
    assert_eq!(counted, 1);
    assert_eq!(
        member_strips(&tap),
        owned(&[
            (EditKind::Remove, "/system/0/cache_control/scope"),
            (
                EditKind::Remove,
                "/messages/0/content/0/cache_control/scope"
            ),
        ])
    );
}

#[test]
fn the_withheld_check_spares_scope_when_the_provider_floor_pins_its_beta() {
    let mut cfg = AnthropicApiConfig::new("pinned", "k");
    cfg.base_url = "https://anthropic-compatible.example".into();
    cfg.header_extras = vec![("anthropic-beta".into(), SCOPE_BETA.into())];
    let operator_pinned = {
        let (mut req, _) = request(&[SCOPE_BETA], RequestProvenance::AnthropicIngress);
        req.routectl_internal.operator_betas = vec![SCOPE_BETA.into()];
        req
    };
    let (config_pinned, _) = request(&[SCOPE_BETA], RequestProvenance::AnthropicIngress);

    let (by_config, config_counted) = assemble(&AnthropicApiProvider::new(cfg), &config_pinned);
    let (by_operator, operator_counted) = assemble(&direct(), &operator_pinned);

    assert_eq!(by_config["system"][0]["cache_control"]["scope"], "global");
    assert_eq!(by_operator["system"][0]["cache_control"]["scope"], "global");
    assert_eq!((config_counted, operator_counted), (0, 0));
}

#[test]
fn a_forwarded_credential_request_withholds_no_marker_member() {
    let mut cfg = AnthropicApiConfig::new("forwarded", "");
    cfg.use_forwarded_bearer = true;
    let provider = AnthropicApiProvider::new(cfg);
    let (mut req, tap) = request(&[SCOPE_BETA], RequestProvenance::AnthropicIngress);
    req.routectl_internal.forwarded_bearer = Some(routectl_core::ForwardedBearer::new(
        "client-token".to_string(),
    ));

    let (body, counted) = assemble(&provider, &req);

    assert_eq!(body["system"][0]["cache_control"]["scope"], "global");
    assert_eq!(counted, 0);
    assert!(member_strips(&tap).is_empty());
}

#[test]
fn a_request_of_another_dialect_loses_every_member_counted_once_and_declared() {
    let (req, tap) = request(&[], RequestProvenance::OpenaiIngress);

    let (body, counted) = assemble(&direct(), &req);

    assert_eq!(
        body["messages"][0]["content"][0]["cache_control"],
        json!({"type": "ephemeral", "ttl": "5m"})
    );
    assert_eq!(
        body["system"][0]["cache_control"],
        json!({"type": "ephemeral"})
    );
    assert_eq!(counted, 1);
    assert_eq!(
        member_strips(&tap),
        owned(&[
            (EditKind::Remove, "/system/0/cache_control/scope"),
            (
                EditKind::Remove,
                "/messages/0/content/0/cache_control/scope"
            ),
            (
                EditKind::Remove,
                "/messages/0/content/0/cache_control/x_future"
            ),
        ])
    );
}

#[cfg(feature = "bedrock")]
async fn mantle() -> AnthropicApiProvider {
    let creds = crate::bedrock::auth::resolve(
        &crate::bedrock::BedrockCreds::BearerKey {
            key: "mantle-key".into(),
        },
        "us-west-2",
    )
    .await
    .expect("bearer creds resolve");
    let mut cfg = AnthropicApiConfig::new("mantle", "");
    cfg.mantle = Some(super::MantleAuth {
        region: "us-west-2".into(),
        creds,
    });
    AnthropicApiProvider::new(cfg)
}

#[cfg(feature = "bedrock")]
#[tokio::test(flavor = "current_thread")]
async fn mantle_forwards_scope_unless_its_beta_is_withheld() {
    let provider = mantle().await;
    let (open, _) = request(&[], RequestProvenance::AnthropicIngress);
    let (withheld, tap) = request(&[SCOPE_BETA], RequestProvenance::AnthropicIngress);

    let (forwarded, open_counted) = assemble(&provider, &open);
    let (dropped, withheld_counted) = assemble(&provider, &withheld);

    assert_eq!(forwarded["system"][0]["cache_control"]["scope"], "global");
    assert!(dropped["system"][0]["cache_control"].get("scope").is_none());
    assert_eq!(
        dropped["messages"][0]["content"][0]["cache_control"]["x_future"],
        1
    );
    assert_eq!((open_counted, withheld_counted), (0, 1));
    assert_eq!(
        member_strips(&tap),
        owned(&[
            (EditKind::Remove, "/system/0/cache_control/scope"),
            (
                EditKind::Remove,
                "/messages/0/content/0/cache_control/scope"
            ),
        ])
    );
}
