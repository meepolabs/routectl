//! Which provider kinds give a built target a seat, the evidence that a row was
//! served by a managed login.

use std::collections::BTreeMap;
use std::time::Instant;

use routectl_router::Config;

use super::opening_rig;

/// Provider blocks for every format, carrier and login vendor, each beside
/// whether the target it builds carries a seat.
fn every_kind() -> Vec<(&'static str, String, Option<&'static str>)> {
    let key = crate::test_secret::file_ref("k");
    let block = |format: &str, carrier: &str, credential: &str, auth: &str| {
        format!(
            "format = \"{format}\"\n{carrier}\ncredential = \"{credential}\"\nauth = \"{auth}\"\n"
        )
    };
    let url = |base: &str| format!("base_url = \"{base}\"");
    let aws = "cloud = { name = \"aws\", region = \"us-east-1\" }";
    let account = format!("account_id_ref = \"{key}\"\n");
    let anthropic = url("https://api.anthropic.com");
    let codex = url("https://chatgpt.com/backend-api/codex");
    vec![
        (
            "login-anthropic",
            block(
                "anthropic-messages",
                &anthropic,
                "oauth://anthropic#a",
                "bearer",
            ),
            Some("anthropic#a"),
        ),
        (
            "login-codex",
            block("openai-responses", &codex, "oauth://codex", "bearer") + &account,
            Some("codex"),
        ),
        (
            "login-xai",
            block(
                "openai-chat",
                &url("https://api.x.ai/v1"),
                "oauth://xai",
                "bearer",
            ),
            Some("xai"),
        ),
        (
            "login-antigravity",
            block(
                "gemini-cloud-code",
                &url("https://daily-cloudcode-pa.googleapis.com"),
                "oauth://antigravity",
                "bearer",
            ),
            Some("antigravity"),
        ),
        (
            "key-anthropic",
            block("anthropic-messages", &anthropic, &key, "x-api-key"),
            None,
        ),
        (
            "static-token-anthropic",
            block("anthropic-messages", &anthropic, &key, "bearer"),
            None,
        ),
        (
            "static-token-codex",
            block("openai-responses", &codex, &key, "bearer") + &account,
            None,
        ),
        (
            "key-openai-chat",
            block(
                "openai-chat",
                &url("https://api.openai.com/v1"),
                &key,
                "bearer",
            ),
            None,
        ),
        (
            "key-gemini",
            block(
                "gemini",
                &url("https://generativelanguage.googleapis.com"),
                &key,
                "x-goog-api-key",
            ),
            None,
        ),
        (
            "cloud-converse",
            block("bedrock-converse", aws, &key, "bearer"),
            None,
        ),
        (
            "cloud-messages",
            block("anthropic-messages", aws, &key, "bearer"),
            None,
        ),
    ]
}

#[tokio::test]
async fn only_a_managed_login_gives_a_built_target_a_seat_whatever_its_kind() {
    // Arrange
    let kinds = every_kind();
    let mut text = String::new();
    for (name, block, _) in &kinds {
        text.push_str(&format!("[providers.{name}]\n{block}"));
        text.push_str(&format!(
            "[models.m-{name}]\nprovider = \"{name}\"\nupstream = \"anthropic.claude-test\"\n"
        ));
    }
    let config: Config = toml::from_str(&text).expect("config parses");

    // Act
    let router = opening_rig::build(config).await;
    let built: BTreeMap<String, Option<String>> = router
        .status_targets(Instant::now())
        .into_iter()
        .map(|target| (target.provider_name, target.account))
        .collect();

    // Assert: an own-credential target with no seat is accounted to its entry
    // behind a `#`, so the account shows whether a seat was derived.
    for (name, _, seat) in &kinds {
        let account = built
            .get(*name)
            .unwrap_or_else(|| panic!("{name} did not build: {built:?}"));
        let expected = seat.map_or_else(|| format!("#{name}"), str::to_string);
        assert_eq!(account.as_deref(), Some(expected.as_str()), "{name}");
    }
}
