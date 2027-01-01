// Names on `/status/query` seat groups that would read alike. `include!`d into
// `query::tests`, so its helpers are in scope; do not add `use` lines here.

/// One `(entry, credential)` the config holds.
type Configured = (&'static str, &'static str);

/// What served one ledger row: a login by its key, an entry by its API key, or
/// nothing recorded.
enum ServedBy {
    Login(&'static str),
    Key(&'static str),
    Unknown,
}

/// The seat-grouped answer over a config of `configured` and one row per
/// `served`, as `(label, display_name)`, sorted by label.
async fn seat_names(
    configured: &[Configured],
    served: &[ServedBy],
) -> Vec<(String, Option<String>)> {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("usage.db");
    let now = crate::local_time::unix_ms(time::OffsetDateTime::now_utc());
    let rows: Vec<super::fixture::LedgerRow<'_>> = served
        .iter()
        .enumerate()
        .map(|(i, by)| {
            let (provider, credential) = match *by {
                ServedBy::Login(key) => ("login-entry", RowCredential::Login(key)),
                ServedBy::Key(entry) => (entry, RowCredential::Key),
                ServedBy::Unknown => ("old-entry", RowCredential::Unrecorded),
            };
            super::fixture::LedgerRow {
                id: format!("r{i}"),
                ts_ms: now,
                model: "m",
                upstream: "u",
                provider,
                kind: "anthropic-api",
                credential,
                outcome: "ok",
                class: None,
                tokens: (100, 20, 0, 0),
                latency_ms: 50,
                ttfb_ms: 10,
            }
        })
        .collect();
    super::fixture::seed_rows(&path, &rows);
    let nicknames = ["m-0", "m-1", "m-2"];
    let seats: Vec<_> = configured
        .iter()
        .zip(nicknames)
        .map(|(&(entry, credential), nickname)| {
            (nickname, entry, anthropic_block(), credential.to_string())
        })
        .collect();
    assert_eq!(seats.len(), configured.len(), "a nickname per entry");
    let state = state_over_router(path, router_of(&seats));

    let (status, json) = send(state, QUERY_METHOD, r#"{"window":"all","group_by":"seat"}"#).await;

    assert_eq!(status, StatusCode::OK, "{json}");
    let mut names: Vec<(String, Option<String>)> = json["data"]["groups"]
        .as_array()
        .expect("groups")
        .iter()
        .map(|g| {
            let label = g["label"].as_str().expect("a label").to_string();
            (label, g["display_name"].as_str().map(str::to_string))
        })
        .collect();
    names.sort();
    names
}

/// No two groups of an answer read the same, each read as its name or, without
/// one, its label. A name goes only where a group shown by its label has that
/// text, and the label it leaves behind can take another name away.
///
/// Mutation checks: no drop_shared_names -> red; one round of it -> red on the
/// chain row; compare with every group's label -> red on the two rows that
/// keep their names.
#[tokio::test]
async fn no_two_seat_groups_of_an_answer_read_the_same() {
    use ServedBy::{Key, Login, Unknown};
    const KEY: &str = "env://ROUTECTL_QUERY_TEST_KEY";
    type Row = (
        &'static str,
        &'static [Configured],
        &'static [ServedBy],
        &'static [(&'static str, Option<&'static str>)],
    );
    let rows: [Row; 5] = [
        (
            "an entry named like a retired login",
            &[("anthropic", KEY)],
            &[Login("anthropic"), Key("anthropic")],
            &[("#anthropic", None), ("anthropic", None)],
        ),
        (
            "an entry named like a configured login shown by its own name",
            &[("anthropic", KEY), ("anthropic-main", "oauth://anthropic")],
            &[Login("anthropic"), Key("anthropic")],
            &[
                ("#anthropic", Some("anthropic")),
                ("anthropic", Some("anthropic-main")),
            ],
        ),
        (
            "an entry named like the group without an account",
            &[("(unattributed)", KEY)],
            &[Key("(unattributed)"), Unknown],
            &[("#(unattributed)", None), ("(unattributed)", None)],
        ),
        (
            "a name taken away whose label is another group's name",
            &[("codex", "oauth://anthropic"), ("anthropic", KEY)],
            &[Login("codex"), Login("anthropic"), Key("anthropic")],
            &[("#anthropic", None), ("anthropic", None), ("codex", None)],
        ),
        (
            "a login under an entry of its own name",
            &[("codex", "oauth://codex")],
            &[Login("codex")],
            &[("codex", Some("codex"))],
        ),
    ];
    for (case, configured, served, expected) in rows {
        let names = seat_names(configured, served).await;

        let shown: std::collections::BTreeSet<&str> = names
            .iter()
            .map(|(label, name)| name.as_deref().unwrap_or(label))
            .collect();
        assert_eq!(shown.len(), names.len(), "{case}: {names:?}");
        let names: Vec<(&str, Option<&str>)> = names
            .iter()
            .map(|(label, name)| (label.as_str(), name.as_deref()))
            .collect();
        assert_eq!(names, expected, "{case}");
    }
}
