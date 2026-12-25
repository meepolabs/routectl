use super::*;

fn providers(entries: &[(&str, ProviderEntry)]) -> BTreeMap<String, ProviderEntry> {
    entries
        .iter()
        .map(|(name, entry)| ((*name).to_string(), entry.clone()))
        .collect()
}

fn compat() -> ProviderEntry {
    ProviderEntry::openai_compat("https://compat.example.test/v1", "literal:k")
}

fn anthropic() -> ProviderEntry {
    ProviderEntry::anthropic_api("literal:k")
}

/// `(name, configured entries, recorded kind, expected)`.
type OwnerCase = (
    &'static str,
    Vec<(&'static str, ProviderEntry)>,
    &'static str,
    OwnerDecision,
);

#[test]
fn owner_decision_compares_the_lane_entry_and_the_recorded_kind() {
    let lane = StateKey::new("p", "model-x").expect("a separator-free entry name");
    let cases: &[OwnerCase] = &[
        (
            "same entry, same kind",
            vec![("p", compat())],
            "openai-compat",
            OwnerDecision::Owned,
        ),
        (
            "entry removed",
            vec![("other", compat())],
            "openai-compat",
            OwnerDecision::EntryRemoved,
        ),
        (
            "entry kind flipped",
            vec![("p", anthropic())],
            "openai-compat",
            OwnerDecision::KindChanged,
        ),
        (
            "kind not recorded",
            vec![("p", compat())],
            "",
            OwnerDecision::KindUnrecorded,
        ),
        (
            "removed wins over an unrecorded kind",
            vec![],
            "",
            OwnerDecision::EntryRemoved,
        ),
    ];
    for (name, entries, recorded, expected) in cases {
        assert_eq!(
            owner_decision(&lane, recorded, &providers(entries)),
            *expected,
            "{name}",
        );
    }
}

fn parsed(format: &str, auth: &str, place: &str, credential: &str) -> ProviderEntry {
    toml::from_str(&format!(
        "format = \"{format}\"\nauth = \"{auth}\"\n{place}\ncredential = \"{credential}\"\n"
    ))
    .unwrap_or_else(|e| panic!("{place}: {e}"))
}

/// Whether going from `a` to `b` under one name moves the entry.
fn moves(a: &ProviderEntry, b: &ProviderEntry) -> bool {
    let moved = moved_addresses(
        &providers(&[("p", a.clone())]),
        &providers(&[("p", b.clone())]),
    );
    !moved.is_empty()
}

#[test]
fn an_address_is_the_same_however_it_is_spelled() {
    let chat = |place: &str| parsed("openai-chat", "bearer", place, "env://K");
    let base = r#"base_url = "https://api.example.test/v1""#;
    let cases = [
        ("same text", base, false),
        (
            "trailing slash",
            r#"base_url = "https://api.example.test/v1/""#,
            false,
        ),
        (
            "host and scheme case",
            r#"base_url = "HTTPS://API.Example.test/v1""#,
            false,
        ),
        (
            "default port",
            r#"base_url = "https://api.example.test:443/v1""#,
            false,
        ),
        (
            "host",
            r#"base_url = "https://other.example.test/v1""#,
            true,
        ),
        (
            "port",
            r#"base_url = "https://api.example.test:8443/v1""#,
            true,
        ),
        ("path", r#"base_url = "https://api.example.test/v2""#, true),
        (
            "path case",
            r#"base_url = "https://api.example.test/V1""#,
            true,
        ),
        ("scheme", r#"base_url = "http://api.example.test/v1""#, true),
        (
            "a cloud",
            r#"cloud = { name = "aws", region = "us-east-1" }"#,
            true,
        ),
    ];
    for (name, place, want) in cases {
        assert_eq!(moves(&chat(base), &chat(place)), want, "{name}");
    }
    assert!(
        !moves(
            &chat(base),
            &parsed("openai-chat", "bearer", base, "env://OTHER")
        ),
        "a new credential is no move",
    );
}

#[test]
fn a_cloud_entry_has_the_address_its_region_resolves_to() {
    let cloud = |format: &str, region: &str| {
        let place = format!(r#"cloud = {{ name = "aws", region = "{region}" }}"#);
        parsed(format, "aws-sigv4", &place, "aws://chain")
    };
    for format in ["anthropic-messages", "openai-chat", "bedrock-invoke"] {
        let east = cloud(format, "us-east-1");
        assert!(!moves(&east, &cloud(format, "us-east-1")), "{format}: same");
        assert!(
            moves(&east, &cloud(format, "us-west-2")),
            "{format}: region"
        );
        if let Some(base) = east.classifiable_egress_base_url() {
            let place = format!(r#"base_url = "{base}""#);
            let direct = parsed("openai-chat", "bearer", &place, "env://K");
            assert!(
                !moves(&east, &direct),
                "{format}: the base URL it resolves to"
            );
        }
    }
}

#[test]
fn an_address_begins_only_for_an_entry_the_previous_config_had_elsewhere_or_not() {
    let elsewhere = ProviderEntry::openai_compat("https://elsewhere.example.test/v1", "literal:k");
    let before = providers(&[
        ("moved", compat()),
        ("resting", compat()),
        ("gone", compat()),
    ]);
    let after = providers(&[
        ("moved", elsewhere),
        ("resting", compat()),
        ("new", compat()),
    ]);

    let moved: Vec<String> = moved_addresses(&before, &after).into_keys().collect();

    assert_eq!(moved, ["moved", "new"]);
}

#[test]
fn an_address_digest_shows_nothing_of_the_address() {
    let secret = ProviderEntry::openai_compat("https://h.example.test/tok-5f1c", "literal:k");
    let digest = &address_digests(&providers(&[("p", secret)]))["p"];

    assert_eq!(digest.len(), 64);
    assert!(digest.bytes().all(|b| b.is_ascii_hexdigit()), "{digest}");
}

/// The owner check sees a name and a kind only: a new address is
/// [`moved_addresses`]' to find, not a change of owner.
#[test]
fn the_owner_check_does_not_judge_the_address() {
    let lane = StateKey::new("p", "model-x").expect("a separator-free entry name");
    let repointed = ProviderEntry::openai_compat("https://elsewhere.example.test/v1", "literal:k");

    let decision = owner_decision(&lane, "openai-compat", &providers(&[("p", repointed)]));

    assert_eq!(decision, OwnerDecision::Owned);
}

#[test]
fn only_owned_has_no_skip_reason() {
    assert_eq!(OwnerDecision::Owned.skip_reason(), None);
    for decision in [
        OwnerDecision::EntryRemoved,
        OwnerDecision::KindChanged,
        OwnerDecision::KindUnrecorded,
    ] {
        assert!(decision.skip_reason().is_some(), "{decision:?}");
    }
}

#[test]
fn recorded_kind_decision_matches_owner_decision_for_a_present_entry() {
    let lane = StateKey::new("p", "model-x").expect("a separator-free entry name");
    for recorded in ["openai-compat", "anthropic-api", ""] {
        for (current, entry) in [("openai-compat", compat()), ("anthropic-api", anthropic())] {
            assert_eq!(
                recorded_kind_decision(recorded, current),
                owner_decision(&lane, recorded, &providers(&[("p", entry)])),
                "recorded={recorded:?} current={current:?}",
            );
        }
    }
}

#[test]
fn recorded_kind_decision_compares_the_writer_and_reader_kinds() {
    let cases: &[(&str, &str, &str, OwnerDecision)] = &[
        (
            "same kind",
            "openai-compat",
            "openai-compat",
            OwnerDecision::Owned,
        ),
        (
            "kind flipped",
            "openai-compat",
            "anthropic-api",
            OwnerDecision::KindChanged,
        ),
        (
            "reader has no kind",
            "openai-compat",
            "",
            OwnerDecision::KindChanged,
        ),
        (
            "writer had no kind",
            "",
            "anthropic-api",
            OwnerDecision::KindUnrecorded,
        ),
        ("neither has a kind", "", "", OwnerDecision::Owned),
    ];
    for (name, recorded, current, expected) in cases {
        assert_eq!(
            recorded_kind_decision(recorded, current),
            *expected,
            "{name}"
        );
    }
}
