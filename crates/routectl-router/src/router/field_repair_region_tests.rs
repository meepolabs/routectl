//! `inference_geo`, refused as a field: only the exact value `global`, the
//! provider's own default, is ever left out over a refusal. Any other value asks
//! for a place, so the target that refuses it is never asked without it.

use std::sync::Arc;

use routectl_core::{ChatRequest, Error, Provider};
use serde_json::{Value, json};

use super::preflight::acknowledge;
use super::{ALIAS, MemberSeat, carried_req, learned_keys, member_router, plain_client};
use crate::config::{AliasValue, Config};
use crate::resolved::ResolvedModel;
use crate::router::{DispatchMeta, Router, RouterOptions};

const GEO: &str = "inference_geo";
const GEO_POINTER: &str = "/inference_geo";
const NOWHERE: &str = "/routectl_never_sent";
const EXTRA_INPUT: &str = "inference_geo: Extra inputs are not permitted";

/// The `error.message` of the committed capture.
fn captured() -> &'static str {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/rejections/anthropic-api/inference-geo-unsupported-organization.json"
    ))
    .expect("fixture parses");
    let body: Value =
        serde_json::from_str(fixture["body"].as_str().expect("a body")).expect("body parses");
    body["error"]["message"]
        .as_str()
        .expect("a message")
        .to_owned()
        .leak()
}

fn geo_req(value: &Value) -> ChatRequest {
    let client = plain_client(|c| c[GEO] = value.clone());
    carried_req(&client, |r| r.provider_extras = Some(json!({ GEO: value })))
}

fn places() -> [Value; 8] {
    [
        json!("us"),
        json!("eu"),
        json!("GLOBAL"),
        json!(" global"),
        Value::Null,
        json!(1),
        json!({"region": "global"}),
        json!(["global"]),
    ]
}

#[derive(Clone, Copy, Debug)]
enum Walk {
    Whole,
    Stream,
    Count,
}

const WALKS: [Walk; 3] = [Walk::Whole, Walk::Stream, Walk::Count];

async fn send(
    router: &Router,
    req: ChatRequest,
    walk: Walk,
) -> (routectl_core::Result<()>, DispatchMeta) {
    match walk {
        Walk::Whole => {
            let done = Box::pin(router.complete_with_options(req, RouterOptions::new())).await;
            (done.result.map(drop), done.meta)
        }
        Walk::Stream => {
            let done = Box::pin(router.stream_with_options(req, RouterOptions::new())).await;
            (done.result.map(drop), done.meta)
        }
        Walk::Count => {
            let done = router.count_tokens_with_meta(req).await;
            (done.result.map(drop), done.meta)
        }
    }
}

/// What each attempt sent, `None` where the member was absent.
fn sent(seat: &MemberSeat) -> Vec<Option<Value>> {
    seat.bodies()
        .iter()
        .map(|body| body.get(GEO).cloned())
        .collect()
}

/// Have `router`'s one target refuse `global` and remember it.
async fn learn(router: &Router, walk: Walk) {
    let (result, meta) = send(router, geo_req(&json!("global")), walk).await;
    assert!(result.is_ok(), "{walk:?}: {:?}", result.err());
    assert_eq!(learned_keys(&meta), [geo_key()], "{walk:?}");
    acknowledge(router, &meta);
}

fn geo_key() -> String {
    crate::field_capability::field_capability_key(GEO).expect("a qualified path")
}

#[tokio::test]
async fn a_refused_global_is_removed_once_and_left_out_of_the_next_request() {
    for walk in WALKS {
        let seat = MemberSeat::refusing_at(captured(), GEO_POINTER);
        let router = member_router(&seat);

        learn(&router, walk).await;
        let (second, meta) = send(&router, geo_req(&json!("global")), walk).await;

        assert!(second.is_ok(), "{walk:?}: {:?}", second.err());
        assert_eq!(sent(&seat), [Some(json!("global")), None, None], "{walk:?}");
        assert!(
            meta.field_repairs.is_empty(),
            "{walk:?}: left out before sending"
        );
    }
}

/// Whatever words refuse the field, and whether or not `global` was refused
/// there before.
#[tokio::test]
async fn any_other_value_goes_out_as_sent_and_its_refusal_reaches_the_client() {
    for message in [captured(), EXTRA_INPUT] {
        for value in places() {
            for walk in WALKS {
                for is_learned in [false, true] {
                    let name = format!("{message} {value} {walk:?} learned {is_learned}");
                    let seat = MemberSeat::refusing_at(message, GEO_POINTER);
                    let router = member_router(&seat);
                    if is_learned {
                        learn(&router, Walk::Whole).await;
                    }
                    let before = seat.bodies().len();

                    let (result, meta) = send(&router, geo_req(&value), walk).await;

                    let err = result.expect_err(&name);
                    assert!(
                        matches!(&err, Error::Upstream { status: 400, .. }),
                        "{name}: {err:?}"
                    );
                    assert_eq!(sent(&seat)[before..], [Some(value.clone())], "{name}");
                    assert!(meta.field_repairs.is_empty(), "{name}");
                    assert!(learned_keys(&meta).is_empty(), "{name}");
                    assert!(
                        meta.field_preflight.iter().all(|r| r.member_path.is_none()),
                        "{name}"
                    );
                }
            }
        }
    }
}

/// Synthetic texts, none of them seen from a provider.
#[tokio::test]
async fn a_refusal_in_other_words_is_passed_on() {
    let exact = captured();
    let near_misses = [
        "inference_geo 'global' is not allowed for this workspace.".to_owned(),
        "inference_geo is not supported for this workspace.".to_owned(),
        "inference_geo global is not supported for this organization type.".to_owned(),
        "inference_geo: value is not in the synthetic allowed list".to_owned(),
        "inference_geo, zz_knob is not supported for this organization type.".to_owned(),
        exact.trim_end_matches('.').to_owned(),
        format!("{exact} Synthetic advice."),
        format!("Synthetic lead. {exact}"),
        exact.to_uppercase(),
    ];
    for message in near_misses {
        let message: &'static str = message.leak();
        let seat = MemberSeat::refusing_at(message, GEO_POINTER);
        let router = member_router(&seat);

        let (result, meta) = send(&router, geo_req(&json!("global")), Walk::Whole).await;

        assert!(result.is_err(), "{message}");
        assert_eq!(sent(&seat), [Some(json!("global"))], "{message}");
        assert!(learned_keys(&meta).is_empty(), "{message}");
    }
}

/// Two targets on their own provider entries, tried in order.
fn chain(first: &Arc<MemberSeat>, second: &Arc<MemberSeat>) -> Router {
    let entry = |name: &str| {
        format!(
            "[providers.{name}]\nformat = \"anthropic-messages\"\nbase_url = \
             \"https://api.anthropic.com\"\ncredential = \"literal:k\"\nauth = \"x-api-key\"\n"
        )
    };
    let mut config: Config =
        toml::from_str(&format!("{}{}", entry("p0"), entry("p1"))).expect("valid test toml");
    config.retry.max_attempts = 1;
    config.aliases.insert(
        ALIAS.to_string(),
        AliasValue::Chain(vec!["m0".to_string(), "m1".to_string()]),
    );
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(
        [("m0", "p0", first), ("m1", "p1", second)]
            .map(|(model, provider, seat)| {
                let seat = Arc::clone(seat) as Arc<dyn Provider>;
                let resolved = ResolvedModel::new(model, provider, seat, "upstream");
                (model.to_string(), Arc::new(resolved))
            })
            .into(),
    );
    router.with_capability_writes_assumed_durable_for_tests()
}

/// The first target refuses the field and then cannot serve the request
/// without it.
#[tokio::test]
async fn the_next_target_receives_global_after_the_first_refused_it() {
    let first = MemberSeat::refusing_then_unavailable(captured(), GEO_POINTER);
    let second = MemberSeat::refusing_at(captured(), NOWHERE);
    let router = chain(&first, &second);

    let (result, _) = send(&router, geo_req(&json!("global")), Walk::Whole).await;

    assert!(result.is_ok(), "{:?}", result.err());
    assert_eq!(sent(&first), [Some(json!("global")), None]);
    assert_eq!(sent(&second), [Some(json!("global"))]);
}
