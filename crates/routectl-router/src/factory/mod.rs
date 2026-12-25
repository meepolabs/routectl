//! Provider factory root + re-exports.

mod beta_floor_warnings;
mod build;
mod inert_provider;
#[cfg(feature = "openai-responses")]
mod installation_id;
#[cfg(feature = "openai-responses")]
mod login_identity;
mod plan;
mod validate;
#[cfg(feature = "bedrock")]
mod validate_region;
mod validate_state_keys;
mod warnings;

pub use beta_floor_warnings::egress_ships_withheld_flag;
#[cfg(test)]
pub use build::apply_model_knobs;
pub use build::ipv4_compatible_embedded;
pub use build::{
    BuildOptions, ResolvedModelBuild, build_provider, build_provider_with_options,
    build_resolved_models, build_resolved_models_reported, pool_member_refusals,
};
#[cfg(feature = "bedrock")]
pub use validate::validate_bedrock_invoke_model_family;
pub use validate::{
    ConfigValidation, MAX_POOL_MEMBERS, ModelProviderTarget, collect_config_validation,
    configured_codex_version, resolve_model_provider, resolved_codex_version,
    validate_alias_chain_targets, validate_alias_patterns, validate_class_policy,
    validate_codex_version, validate_managed_anthropic_credential, validate_mitm_config,
    validate_pools,
};
#[cfg(feature = "bedrock")]
pub use validate_region::validate_aws_regions;
pub use warnings::{
    auth_reserved_header_warnings, cloudcode_host_warnings, cloudcode_model_warnings,
    codex_identity_warnings, payload_extras_warnings,
};
