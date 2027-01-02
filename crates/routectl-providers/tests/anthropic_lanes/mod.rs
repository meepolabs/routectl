//! The egress lanes that send an Anthropic Messages body, each driven through
//! its own provider to the final request body.

use routectl_core::{ChatRequest, Provider};
use routectl_providers::anthropic_api::{
    AnthropicApiConfig, AnthropicApiProvider, AuthKind, CloakConfig, MantleAuth,
};
use routectl_providers::bedrock::{
    BedrockApiShape, BedrockConfig, BedrockCreds, BedrockProvider, auth::ResolvedCreds,
};
use serde_json::Value;

pub struct Lane {
    pub name: &'static str,
    pub normalize: fn(&ChatRequest) -> Value,
}

fn anthropic_api_config(mantle: Option<MantleAuth>) -> AnthropicApiConfig {
    AnthropicApiConfig {
        id: "anthropic-lanes".into(),
        auth: std::sync::Arc::new(routectl_core::StaticToken::new("test-key")),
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
        mantle,
    }
}

fn on_anthropic_api(req: &ChatRequest) -> Value {
    AnthropicApiProvider::new(anthropic_api_config(None))
        .normalize_request(req)
        .expect("anthropic-api normalize")
}

fn on_mantle(req: &ChatRequest) -> Value {
    let mantle = MantleAuth {
        region: "us-west-2".into(),
        creds: ResolvedCreds::Bearer {
            key: "test-key".into(),
        },
    };
    AnthropicApiProvider::new(anthropic_api_config(Some(mantle)))
        .normalize_request(req)
        .expect("mantle normalize")
}

fn on_invoke(req: &ChatRequest) -> Value {
    let cfg = BedrockConfig {
        id: "anthropic-lanes-invoke".into(),
        region: "us-east-1".into(),
        model_id: "anthropic.claude-opus-4-8".into(),
        api_shape: BedrockApiShape::Invoke,
        creds: BedrockCreds::BearerKey {
            key: "test-key".into(),
        },
        user_agent: None,
        header_extras: Vec::new(),
    };
    let resolved = ResolvedCreds::Bearer {
        key: "test-key".into(),
    };
    BedrockProvider::new(cfg, resolved)
        .expect("canonical region")
        .normalize_request(req)
        .expect("invoke normalize")
}

pub const LANES: [Lane; 3] = [
    Lane {
        name: "anthropic-api",
        normalize: on_anthropic_api,
    },
    Lane {
        name: "bedrock-mantle",
        normalize: on_mantle,
    },
    Lane {
        name: "bedrock-invoke",
        normalize: on_invoke,
    },
];
