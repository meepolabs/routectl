//! A Converse provider whose model id proves no vendor (an opaque ARN
//! resource) says so once, at INFO, with the provider id and the ARN's
//! resource type; it never repeats per request and never names request
//! content or the account the ARN carries.

use routectl_core::{ChatRequest, Provider};
use routectl_testkit::{CapturedEvent, capture_events};

use super::{BedrockApiShape, BedrockConfig, BedrockCreds, BedrockProvider, auth};

const MESSAGE: &str = "converse cannot prove the model vendor; forwarding request fields unjudged";
const ACCOUNT: &str = "123456789012";
const PROFILE_ARN: &str =
    "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/sentinelprofile77";
const PROMPT: &str = "SENTINEL-PROMPT-TEXT";
const ALIAS: &str = "sentinel-client-alias";

async fn provider(id: &str, model_id: &str, shape: BedrockApiShape) -> BedrockProvider {
    let creds = BedrockCreds::BearerKey {
        key: "unknown-family-test-key".into(),
    };
    let cfg = BedrockConfig {
        id: id.into(),
        region: "us-east-1".into(),
        model_id: model_id.into(),
        api_shape: shape,
        creds: creds.clone(),
        user_agent: None,
        header_extras: Vec::new(),
    };
    let resolved = auth::resolve(&creds, "us-east-1").await.expect("resolve");
    BedrockProvider::new(cfg, resolved).expect("canonical region")
}

fn request() -> ChatRequest {
    ChatRequest {
        model: ALIAS.into(),
        messages: vec![routectl_core::test_utils::user_msg(PROMPT)].into(),
        max_tokens: Some(16),
        ..Default::default()
    }
}

fn unknown_family_events(
    providers: &[&BedrockProvider],
    requests_each: usize,
) -> Vec<CapturedEvent> {
    capture_events(|| {
        for provider in providers {
            for _ in 0..requests_each {
                provider.normalize_request(&request()).expect("normalize");
            }
        }
    })
    .into_iter()
    .filter(|e| e.message == MESSAGE)
    .collect()
}

#[tokio::test]
async fn a_profile_arn_on_converse_logs_one_info_across_two_requests() {
    let provider = provider("bedrock-opaque", PROFILE_ARN, BedrockApiShape::Converse).await;

    let events = unknown_family_events(&[&provider], 2);

    assert_eq!(events.len(), 1, "one INFO for two requests: {events:?}");
    let event = &events[0];
    assert_eq!(event.level, tracing::Level::INFO);
    let fields: Vec<(&str, &str)> = event
        .fields
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    assert_eq!(
        fields,
        [
            ("provider", "bedrock-opaque"),
            ("resource_type", "application-inference-profile"),
            ("family", "unknown"),
            ("members", "forwarded_unjudged"),
        ]
    );
    let rendered = format!("{} {fields:?}", event.message);
    for absent in [PROMPT, ALIAS, ACCOUNT, "sentinelprofile77", "arn:"] {
        assert!(!rendered.contains(absent), "{absent} in {rendered}");
    }
}

#[tokio::test]
async fn each_opaque_provider_logs_its_own_line_once() {
    let first = provider("bedrock-opaque-a", PROFILE_ARN, BedrockApiShape::Converse).await;
    let second = provider("bedrock-opaque-b", PROFILE_ARN, BedrockApiShape::Converse).await;

    let events = unknown_family_events(&[&first, &second], 2);

    let providers: Vec<&str> = events
        .iter()
        .map(|e| e.field("provider").expect("provider field"))
        .collect();
    assert_eq!(providers, ["bedrock-opaque-a", "bedrock-opaque-b"]);
}

#[tokio::test]
async fn a_provable_vendor_or_the_invoke_shape_logs_nothing() {
    let rows = [
        (
            "claude id on converse",
            "us.anthropic.claude-sonnet-4-6",
            BedrockApiShape::Converse,
        ),
        (
            "nova id on converse",
            "us.amazon.nova-2-lite-v1:0",
            BedrockApiShape::Converse,
        ),
        (
            "profile arn on invoke",
            PROFILE_ARN,
            BedrockApiShape::Invoke,
        ),
    ];
    for (name, model_id, shape) in rows {
        let provider = provider("bedrock-control", model_id, shape).await;

        let events = unknown_family_events(&[&provider], 2);

        assert!(events.is_empty(), "{name}: {events:?}");
    }
}

#[test]
fn the_logged_resource_type_is_a_plain_token_or_unparsed() {
    let rows = [
        (
            "profile arn",
            PROFILE_ARN,
            Some("application-inference-profile"),
        ),
        (
            "provisioned arn",
            "arn:aws:bedrock:us-east-1:123456789012:provisioned-model/abc",
            Some("provisioned-model"),
        ),
        (
            "no resource slash",
            "arn:aws:bedrock:us-east-1:123456789012:x",
            None,
        ),
        (
            "account shifted into the type",
            "arn:aws:bedrock:us-east-1:x:y:123456789012/abc",
            None,
        ),
        ("truncated arn", "arn:aws:bedrock:us-east-1", None),
        (
            "empty type",
            "arn:aws:bedrock:us-east-1:123456789012:/abc",
            None,
        ),
    ];
    for (name, model_id, expected) in rows {
        assert_eq!(super::arn_resource_type(model_id), expected, "{name}");
    }
}
