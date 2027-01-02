//! Provider selection: origin match ranked by path prefix and shared
//! segments, loopback, ambiguity, first-party fallback, exact
//! upstream lookup, pools, and cloud targets.

use serde_json::{Value, json};

use super::prices_test_support::{bytes, shipped_id, table};
use super::select::HostMatch;
use super::shipped::SHIPPED_JSON;
use super::*;

/// A provider row whose one model `m` costs `input` per Mtok, so each row
/// identifies which provider answered.
fn provider(id: &str, api_host: Option<&str>, input: f64) -> Value {
    provider_listing(id, api_host, input, &[])
}

/// [`provider`] that also lists each of `extra` at the same `input` price.
fn provider_listing(id: &str, api_host: Option<&str>, input: f64, extra: &[&str]) -> Value {
    let models: Vec<Value> = std::iter::once("m")
        .chain(extra.iter().copied())
        .map(|model| json!({ "id": model, "input": input }))
        .collect();
    let mut row = json!({ "id": id, "models": models });
    if let Some(host) = api_host {
        row["api_host"] = json!(host);
    }
    row
}

/// The `api_host` the shipped table lists for provider `id`, so a fixture
/// built on it moves with every shipped-table regeneration.
fn shipped_host(id: &str) -> String {
    let shipped: Value = serde_json::from_str(SHIPPED_JSON).expect("shipped table is JSON");
    shipped["providers"]
        .as_array()
        .expect("providers array")
        .iter()
        .find(|p| p["id"] == id)
        .and_then(|p| p["api_host"].as_str())
        .unwrap_or_else(|| panic!("the shipped table lists {id} with an api_host"))
        .to_owned()
}

/// A model only the `opencode` table provider lists.
const ONLY_OPENCODE: &str = "only-opencode";

/// The operator-facing OpenCode Go base URL, whose path shares no prefix
/// with either OpenCode table host.
const OPENCODE_GO_BASE: &str = "https://opencode.ai/zen/go/v1";

fn selection_table() -> PriceTable {
    parse_and_validate(&bytes(&table(json!([
        provider_listing(
            "opencode",
            Some(&shipped_host("opencode")),
            1.0,
            &[ONLY_OPENCODE]
        ),
        provider("opencode-go", Some(&shipped_host("opencode-go")), 2.0),
        provider("ollama-cloud", Some("https://ollama.com/v1"), 3.0),
        provider("lmstudio", Some("http://127.0.0.1:1234/v1"), 4.0),
        provider("local-name", Some("http://localhost:8080/v1"), 12.0),
        provider("local-v6", Some("http://[::1]:9000/v1"), 13.0),
        provider("any-addr", Some("http://0.0.0.0:1234/v1"), 14.0),
        provider("sub-local", Some("http://foo.localhost/v1"), 15.0),
        provider("mapped-v4", Some("http://[::ffff:127.0.0.1]:1234/v1"), 16.0),
        provider("twin-a", Some("https://shared.example/v1"), 5.0),
        provider("twin-b", Some("https://shared.example/v1/"), 6.0),
        provider("anthropic", None, 7.0),
        provider("openai", None, 8.0),
        provider("google", None, 9.0),
        provider("amazon-bedrock", None, 10.0),
        provider(
            "first-party-shadow",
            Some("https://api.anthropic.example/v1"),
            11.0
        ),
    ]))))
    .expect("selection fixture parses")
}

fn input_for(kind: &str, base_url: Option<&str>) -> Option<f64> {
    input_for_model(kind, base_url, "m")
}

fn input_for_model(kind: &str, base_url: Option<&str>, upstream: &str) -> Option<f64> {
    selection_table()
        .price_for_target(kind, base_url, upstream)
        .and_then(|row| row.prices.input_per_mtok)
}

#[test]
fn origin_match_selects_by_host_and_longest_path_prefix() {
    let opencode_go_host = shipped_host("opencode-go");
    let opencode_host = shipped_host("opencode");
    let rows = [
        (
            "opencode-go by its own host path",
            opencode_go_host.as_str(),
            Some(2.0),
        ),
        (
            "opencode by its own host path",
            opencode_host.as_str(),
            Some(1.0),
        ),
        ("ollama-cloud by host", "https://ollama.com/v1", Some(3.0)),
        (
            "ollama-cloud host case and port",
            "https://OLLAMA.com:443",
            Some(3.0),
        ),
        (
            "ollama-cloud trailing root dot",
            "https://ollama.com./v1",
            Some(3.0),
        ),
        (
            "other port is another origin",
            "https://ollama.com:8443/v1",
            None,
        ),
        (
            "other scheme is another origin",
            "http://ollama.com/v1",
            None,
        ),
        ("unknown host", "https://elsewhere.example/v1", None),
    ];
    for (name, base, expected) in rows {
        assert_eq!(input_for("openai-compat", Some(base)), expected, "{name}");
    }
}

/// With no common path prefix, the provider sharing more path segments in
/// any position wins; with those tied too, selection is unknown even when
/// only one provider lists the upstream. Hosts come from the shipped table,
/// so the rows move with it.
#[test]
fn same_origin_ties_break_by_shared_segments_only() {
    let target = format::ApiBase::parse(OPENCODE_GO_BASE).expect("base parses");
    let host = |id: &str| format::ApiBase::parse(&shipped_host(id)).expect("host parses");
    assert!(
        [host("opencode"), host("opencode-go")]
            .iter()
            .all(|api| api.origin == target.origin && api.segments[0] != target.segments[0]),
        "premise: both shipped hosts share the origin and no path prefix"
    );
    let rows = [
        (
            "more shared segments selects opencode-go",
            OPENCODE_GO_BASE,
            "m",
            Some(2.0),
        ),
        (
            "deeper path still shares more with opencode-go",
            "https://opencode.ai/zen/go/v1/chat",
            "m",
            Some(2.0),
        ),
        (
            "segments tie, only opencode lists the upstream",
            "https://opencode.ai/zen/v1",
            ONLY_OPENCODE,
            None,
        ),
        (
            "segments tie and both list the upstream",
            "https://opencode.ai/zen/v1",
            "m",
            None,
        ),
    ];
    for (name, base, upstream, expected) in rows {
        assert_eq!(
            input_for_model("openai-compat", Some(base), upstream),
            expected,
            "{name}"
        );
    }
}

/// A pay-as-you-go host shared with a coding plan: only the plan lists the
/// upstream, and that listing must not price the traffic from the plan's
/// rows. Runs against the shipped table itself, for every upstream the plan
/// alone lists, so the rows move with each regeneration.
#[test]
fn a_shared_pay_as_you_go_and_plan_host_is_unknown_for_a_plan_only_model() {
    const BASE: &str = "https://api.minimax.io/anthropic";
    let shipped = shipped::shipped_table().expect("shipped table parses");
    let target = format::ApiBase::parse(BASE).expect("base parses");
    let plan = shipped
        .provider("minimax-coding-plan")
        .expect("plan listed");
    let payg = shipped.provider("minimax").expect("pay-as-you-go listed");
    assert_eq!(
        shipped_host("minimax"),
        shipped_host("minimax-coding-plan"),
        "premise: both providers share one api_host"
    );
    assert!(
        format::ApiBase::parse(&shipped_host("minimax")).is_some_and(|h| h.origin == target.origin),
        "premise: the target is on that origin"
    );
    let plan_only: Vec<&str> = plan
        .models
        .keys()
        .filter(|id| !payg.models.contains_key(*id))
        .map(String::as_str)
        .collect();
    assert!(
        plan_only.iter().any(|id| id.ends_with("-Flash-Preview")),
        "premise: the plan alone lists the flash preview: {plan_only:?}"
    );

    for upstream in plan_only {
        let selected = shipped.price_for_target("anthropic-api", Some(BASE), upstream);

        assert!(
            selected.is_none(),
            "{upstream}: selected {:?}",
            selected.map(|r| r.provider)
        );
    }
}

#[test]
fn a_loopback_base_url_never_matches_a_table_host() {
    let t = selection_table();
    let rows = [
        ("ipv4 loopback", "http://127.0.0.1:1234/v1"),
        ("localhost", "http://localhost:8080/v1"),
        ("ipv6 loopback", "http://[::1]:9000/v1"),
        ("unspecified ipv4", "http://0.0.0.0:1234/v1"),
        ("localhost subdomain", "http://foo.localhost/v1"),
        ("ipv4-mapped loopback", "http://[::ffff:127.0.0.1]:1234/v1"),
    ];
    for (name, base) in rows {
        let parsed = format::ApiBase::parse(base).expect("base parses");
        assert!(
            t.match_host(&parsed).is_one(),
            "{name}: positive control, the origin alone would match a table row"
        );
        assert_eq!(input_for("openai-compat", Some(base)), None, "{name}");
        assert_eq!(
            input_for("anthropic-api", Some(base)),
            Some(7.0),
            "{name}: falls through to the first-party fallback"
        );
    }
}

#[test]
fn two_providers_on_one_host_and_path_are_unknown() {
    assert_eq!(
        input_for("openai-compat", Some("https://shared.example/v1/chat")),
        None
    );
    assert_eq!(
        input_for("anthropic-api", Some("https://shared.example/v1")),
        None,
        "an ambiguous origin does not fall back"
    );
}

#[test]
fn first_party_fallback_covers_the_four_fixed_vendor_kinds() {
    let rows = [
        ("anthropic-api", Some(7.0)),
        ("openai-responses", Some(8.0)),
        ("gemini", Some(9.0)),
        ("bedrock", Some(10.0)),
        ("openai-compat", None),
    ];
    for (kind, expected) in rows {
        assert_eq!(input_for(kind, None), expected, "{kind} with no base url");
        assert_eq!(
            input_for(kind, Some("https://unlisted.example/v1")),
            expected,
            "{kind} with an unmatched base url"
        );
    }
}

#[test]
fn an_origin_match_wins_over_the_first_party_fallback() {
    assert_eq!(
        input_for(
            "anthropic-api",
            Some("https://api.anthropic.example/v1/messages")
        ),
        Some(11.0)
    );
}

#[test]
fn the_upstream_id_is_looked_up_exactly() {
    let t = selection_table();
    let rows = [
        ("m", true),
        ("M", false),
        ("m ", false),
        ("m-2", false),
        ("", false),
    ];
    for (upstream, found) in rows {
        assert_eq!(
            t.price_for_target("gemini", None, upstream).is_some(),
            found,
            "{upstream:?}"
        );
    }
}

const POOL_CONFIG: &str = r#"
[providers.go-seat-1]
format = "openai-chat"
base_url = "https://opencode.ai/zen/go/v1"
credential = "env://A"
auth = "bearer"

[providers.go-seat-2]
format = "openai-chat"
base_url = "https://opencode.ai/zen/go/v1"
credential = "env://B"
auth = "bearer"

[providers.direct]
format = "openai-chat"
base_url = "https://ollama.com/v1"
credential = "env://C"
auth = "bearer"

[providers.claude]
format = "anthropic-messages"
base_url = "https://api.anthropic.com"
credential = "env://D"
auth = "x-api-key"

[pools.go]
members = ["go-seat-1", "go-seat-2"]

[pools.dangling]
members = ["absent"]
"#;

#[test]
fn config_targets_select_through_their_egress_base_url_and_pools_through_a_member() {
    let config: crate::config::Config = toml::from_str(POOL_CONFIG).expect("config parses");
    let t = selection_table();
    let rows = [
        ("pool selects through a member seat", "go", Some(2.0)),
        ("direct provider entry", "direct", Some(3.0)),
        (
            "first-party kind with its default host",
            "claude",
            Some(7.0),
        ),
        ("pool with no resolvable member", "dangling", None),
        ("unknown target", "absent", None),
    ];
    for (name, target, expected) in rows {
        assert_eq!(
            t.price_for(&config, target, "m")
                .and_then(|row| row.prices.input_per_mtok),
            expected,
            "{name}"
        );
    }
}

#[test]
fn openai_chat_on_exactly_the_openai_api_host_prices_from_openai() {
    let rows = [
        ("the api host", "https://api.openai.com/v1", Some(8.0)),
        ("host case", "https://API.openai.com/v1", Some(8.0)),
        ("explicit port", "https://api.openai.com:8443/v1", None),
        ("plain http", "http://api.openai.com/v1", None),
        ("a suffix host", "https://api.openai.com.example/v1", None),
        ("a subdomain", "https://eu.api.openai.com/v1", None),
    ];
    for (name, base, expected) in rows {
        assert_eq!(input_for("openai-compat", Some(base)), expected, "{name}");
    }
    assert_eq!(
        input_for("anthropic-api", Some("https://api.openai.com/v1")),
        Some(7.0),
        "the host maps only the openai-compat kind"
    );
}

/// One `cloud = aws` provider entry per format, each serving its own model.
const AWS_CLOUD_CONFIG: &str = r#"
[providers.mantle-responses]
format = "openai-responses"
cloud = { name = "aws", region = "us-east-1" }
credential = "env://A"
auth = "bearer"

[providers.mantle-chat]
format = "openai-chat"
cloud = { name = "aws", region = "us-east-1" }
credential = "env://B"
auth = "bearer"

[providers.mantle-messages]
format = "anthropic-messages"
cloud = { name = "aws", region = "us-east-1" }
credential = "env://C"
auth = "bearer"

[providers.invoke]
format = "bedrock-invoke"
cloud = { name = "aws", region = "us-east-1" }
credential = "aws://chain"
auth = "aws-sigv4"

[providers.converse]
format = "bedrock-converse"
cloud = { name = "aws", region = "us-east-1" }
credential = "aws://chain"
auth = "aws-sigv4"
"#;

fn aws_cloud_config() -> crate::config::Config {
    toml::from_str(AWS_CLOUD_CONFIG).expect("config parses")
}

/// Every format reached through AWS prices from the shipped `amazon-bedrock`
/// row for its Bedrock-form upstream id, the managed surface included. The
/// expected prices are read from that row, so the cases move with each
/// regeneration of the shipped table.
#[test]
fn every_aws_cloud_format_prices_from_the_amazon_bedrock_row() {
    let config = aws_cloud_config();
    let shipped = shipped::shipped_table().expect("shipped table parses");
    let bedrock = shipped.provider("amazon-bedrock").expect("bedrock listed");
    let id = |prefix| shipped_id("amazon-bedrock", prefix);
    let rows = [
        (
            "mantle openai-responses",
            "mantle-responses",
            id("openai.gpt-"),
        ),
        ("mantle openai-chat", "mantle-chat", id("openai.gpt-oss-")),
        (
            "mantle anthropic-messages",
            "mantle-messages",
            id("anthropic.claude-"),
        ),
        ("invoke us. profile", "invoke", id("us.anthropic.claude-")),
        ("invoke bare id", "invoke", id("anthropic.claude-")),
        (
            "converse global. profile",
            "converse",
            id("global.openai.gpt-"),
        ),
    ];
    for (name, target, upstream) in rows {
        let expected = bedrock
            .models
            .get(upstream)
            .unwrap_or_else(|| panic!("{name}: premise, the shipped table lists {upstream}"));
        assert!(expected.input_per_mtok.is_some(), "{name}: premise, priced");

        let selected = shipped.price_for(&config, target, upstream);

        let selected = selected.unwrap_or_else(|| panic!("{name}: no row selected"));
        assert_eq!(selected.provider, "amazon-bedrock", "{name}");
        assert_eq!(&selected.prices, expected, "{name}");
    }
}

/// An AWS target whose upstream the `amazon-bedrock` provider does not list
/// exactly (an application inference profile ARN, a first-party spelling)
/// is unknown: no other provider is consulted.
#[test]
fn an_aws_cloud_target_misses_on_an_id_bedrock_does_not_list() {
    let config = aws_cloud_config();
    let shipped = shipped::shipped_table().expect("shipped table parses");
    let gpt = shipped_id("openai", "gpt-");
    let claude = shipped_id("anthropic", "claude-");
    let rows = [
        (
            "invoke",
            "arn:aws:bedrock:us-east-1:000000000000:application-inference-profile/fixture",
        ),
        ("mantle-responses", gpt),
        ("mantle-messages", claude),
    ];
    for (target, upstream) in rows {
        assert!(
            shipped.price_for(&config, target, upstream).is_none(),
            "{target} {upstream}"
        );
    }
    assert!(
        shipped
            .price_for_target("openai-responses", None, gpt)
            .is_some(),
        "control: the first-party table prices the bare id"
    );
}

/// A table provider listing the derived managed-surface host would win the
/// origin match; the cloud selects `amazon-bedrock` before any host match.
#[cfg(feature = "bedrock")]
#[test]
fn a_cloud_target_selects_amazon_bedrock_over_a_host_match() {
    let config = aws_cloud_config();
    for target in [
        "mantle-responses",
        "mantle-chat",
        "mantle-messages",
        "invoke",
    ] {
        let (_, entry) = config
            .provider_entry_for_target(target)
            .expect("entry present");
        let egress = entry
            .classifiable_egress_base_url()
            .expect("the region derives an endpoint")
            .into_owned();
        let t = parse_and_validate(&bytes(&table(json!([
            provider("amazon-bedrock", None, 10.0),
            provider("aws-host-listing", Some(&egress), 20.0),
            provider("openai", None, 8.0),
            provider("anthropic", None, 7.0),
        ]))))
        .expect("fixture parses");
        assert_eq!(
            t.price_for_target(entry.kind_str(), Some(&egress), "m")
                .map(|row| row.provider),
            Some("aws-host-listing"),
            "{target}: control, the host alone selects the listing provider"
        );

        let selected = t.price_for(&config, target, "m").expect(target);

        assert_eq!(selected.provider, "amazon-bedrock", "{target}");
        assert_eq!(selected.prices.input_per_mtok, Some(10.0), "{target}");
    }
}

impl HostMatch<'_> {
    const fn is_one(&self) -> bool {
        matches!(self, Self::One(_))
    }
}
