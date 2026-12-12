//! The committed capture-cell lane configs for the Claude seat run the way
//! the live service does: the factory plans their provider as presenting the
//! Claude Code identity, and their daemon polls no usage endpoint.
//!
//! Each file is read from the repo and parsed by the config parser, so a
//! drifted credential, auth, format or host in either file turns this red.

use super::*;
use crate::config::Config;
use std::path::PathBuf;

const SEAT_LANES: [&str; 2] = ["anthropic-api.toml", "anthropic-api.front-proxy.toml"];
const SEAT_PROVIDER: &str = "anthropic";
const MANAGED_LOGIN: &str = "credential = \"oauth://anthropic\"";
const STATIC_CREDENTIAL: &str = "credential = \"env://ROUTECTL_DRIVER_ANTHROPIC_API_KEY\"";

fn lane_config_text(file: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/drivers/config")
        .join(file);
    std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
}

fn parse(file: &str, text: &str) -> Config {
    crate::preflight_raw_config(text).unwrap_or_else(|err| panic!("{file}: preflight: {err:?}"));
    crate::parse_config(text).unwrap_or_else(|err| panic!("{file}: parse: {err}"))
}

fn seat_plan_identity(file: &str, config: &Config) -> bool {
    let entry = config
        .providers
        .get(SEAT_PROVIDER)
        .unwrap_or_else(|| panic!("{file}: no [providers.{SEAT_PROVIDER}]"));
    plan_provider(SEAT_PROVIDER, entry)
        .unwrap_or_else(|err| panic!("{file}: the seat provider must plan: {err}"))
        .client_identity
}

#[test]
fn seat_lanes_present_the_claude_code_identity() {
    for file in SEAT_LANES {
        let config = parse(file, &lane_config_text(file));
        assert!(
            seat_plan_identity(file, &config),
            "{file}: the seat provider must present the Claude Code identity"
        );
    }
}

/// The paired control: the same file with the static credential the lanes
/// used before plans without the identity, so the assertion above is about
/// the credential line and not a verdict every entry gets.
#[test]
fn seat_lanes_with_a_static_credential_present_no_identity() {
    for file in SEAT_LANES {
        let text = lane_config_text(file);
        assert_eq!(
            text.matches(MANAGED_LOGIN).count(),
            1,
            "{file}: one managed-login credential line"
        );
        let config = parse(file, &text.replace(MANAGED_LOGIN, STATIC_CREDENTIAL));
        assert!(
            !seat_plan_identity(file, &config),
            "{file}: a static credential must not present the identity"
        );
    }
}

#[test]
fn seat_lanes_poll_no_usage_endpoint() {
    for file in SEAT_LANES {
        let config = parse(file, &lane_config_text(file));
        assert!(!config.usage.poll, "{file}: [usage] poll must be false");
    }
}
