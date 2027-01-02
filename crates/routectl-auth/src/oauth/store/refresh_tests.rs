use super::*;
use crate::oauth::store::test_support::*;
use routectl_core::UpstreamReason;

#[tokio::test]
async fn get_near_expiry_triggers_refresh_and_returns_new_token() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    // Seed a near-expiry record on disk first (no flow yet).
    let seed = OAuthStore::open(&path).await.unwrap();
    seed.write_record("anthropic", rec_at(unix_now() + 10))
        .await
        .unwrap();
    drop(seed);

    let flow = Arc::new(CountingFlow::new(ScriptedRefresh::Mint(
        "tok-refreshed".into(),
    )));
    let store = open_with_flow(&path, flow.clone()).await;

    let tok = store
        .get(&SecretRef::OAuth {
            provider: "anthropic".into(),
            label: None,
        })
        .await
        .unwrap();
    assert_eq!(tok, "tok-refreshed");
    assert_eq!(flow.call_count(), 1, "exactly one refresh fired");

    // The refreshed record must have been persisted: a fresh open
    // sees the new access token.
    let reopened = OAuthStore::open(&path).await.unwrap();
    let listed = reopened.list().await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].1.access_token.expose(), "tok-refreshed");
}

#[tokio::test]
async fn get_does_not_refresh_when_token_is_fresh_via_seam() {
    // Same wiring as the seam-based test above, but with a
    // not-near-expiry seed: refresh must NOT fire, even though the
    // override is set.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let seed = OAuthStore::open(&path).await.unwrap();
    seed.write_record("anthropic", rec_at(unix_now() + 3600))
        .await
        .unwrap();
    drop(seed);

    let flow = Arc::new(CountingFlow::new(ScriptedRefresh::Mint(
        "tok-should-not-be-used".into(),
    )));
    let store = open_with_flow(&path, flow.clone()).await;

    let tok = store
        .get(&SecretRef::OAuth {
            provider: "anthropic".into(),
            label: None,
        })
        .await
        .unwrap();
    assert_eq!(tok, "tok-abc");
    assert_eq!(
        flow.call_count(),
        0,
        "no refresh should fire on fresh token"
    );
}

#[tokio::test]
async fn concurrent_get_calls_collapse_to_single_refresh() {
    // Two concurrent get() calls on a near-expiry token must
    // collapse to exactly one refresh through the per-provider
    // single-flight mutex. The double-check after acquiring the
    // lock returns the freshly-written record without re-POSTing.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let seed = OAuthStore::open(&path).await.unwrap();
    seed.write_record("anthropic", rec_at(unix_now() + 10))
        .await
        .unwrap();
    drop(seed);

    let flow =
        Arc::new(CountingFlow::new(ScriptedRefresh::Mint("tok-refreshed".into())).with_yield());
    let store = open_with_flow(&path, flow.clone()).await;
    let store2 = store.clone();
    let r = SecretRef::OAuth {
        provider: "anthropic".into(),
        label: None,
    };
    let r2 = r.clone();

    let (a, b) = tokio::join!(async move { store.get(&r).await }, async move {
        store2.get(&r2).await
    });
    let tok_a = a.unwrap();
    let tok_b = b.unwrap();
    assert_eq!(tok_a, "tok-refreshed");
    assert_eq!(tok_b, "tok-refreshed");
    assert_eq!(
        flow.call_count(),
        1,
        "single-flight gate should collapse two concurrent gets to one refresh"
    );
}

#[tokio::test]
async fn concurrent_on_auth_failure_calls_collapse_to_single_refresh() {
    // Mirror of `concurrent_get_calls_collapse_to_single_refresh`
    // for the force-refresh path. Two concurrent
    // `on_auth_failure` calls (e.g., a 401 storm where multiple
    // in-flight requests all simultaneously detect their tokens
    // are dead) must collapse to exactly one refresh through the
    // per-provider single-flight mutex. This pins the
    // double-check semantics on the force path: the second
    // waiter compares the in-memory access token against its
    // dead-token snapshot and short-circuits when the first
    // waiter already rotated. Without this test the
    // double-check could regress to "always refresh under the
    // lock" and the test suite would not catch the redundant
    // refresh-token rotation.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    // Seed a healthy (not near expiry) record so the lazy path
    // does NOT fire; only the force path should run.
    let seed = OAuthStore::open(&path).await.unwrap();
    seed.write_record("anthropic", rec_at(unix_now() + 3600))
        .await
        .unwrap();
    drop(seed);

    let flow =
        Arc::new(CountingFlow::new(ScriptedRefresh::Mint("tok-after-401".into())).with_yield());
    let store = open_with_flow(&path, flow.clone()).await;
    let store2 = store.clone();
    let r = SecretRef::OAuth {
        provider: "anthropic".into(),
        label: None,
    };
    let r2 = r.clone();

    let (a, b) = tokio::join!(async move { store.on_auth_failure(&r).await }, async move {
        store2.on_auth_failure(&r2).await
    });
    a.expect("first concurrent on_auth_failure should succeed");
    b.expect("second concurrent on_auth_failure should succeed");
    assert_eq!(
        flow.call_count(),
        1,
        "single-flight + double-check should collapse two concurrent 401-recoveries to one refresh",
    );
}

#[tokio::test]
async fn on_auth_failure_forces_refresh_even_when_token_not_near_expiry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    // Seed a healthy (not near expiry) record. on_auth_failure
    // must refresh anyway -- the upstream said the token is dead.
    let seed = OAuthStore::open(&path).await.unwrap();
    seed.write_record("anthropic", rec_at(unix_now() + 3600))
        .await
        .unwrap();
    drop(seed);

    let flow = Arc::new(CountingFlow::new(ScriptedRefresh::Mint(
        "tok-after-401".into(),
    )));
    let store = open_with_flow(&path, flow.clone()).await;

    store
        .on_auth_failure(&SecretRef::OAuth {
            provider: "anthropic".into(),
            label: None,
        })
        .await
        .expect("forced refresh should succeed");
    assert_eq!(flow.call_count(), 1);

    // Subsequent `get` returns the new token.
    let tok = store
        .get(&SecretRef::OAuth {
            provider: "anthropic".into(),
            label: None,
        })
        .await
        .unwrap();
    assert_eq!(tok, "tok-after-401");
}

#[tokio::test]
async fn on_auth_failure_on_a_seat_without_a_refresh_token_still_asks_the_token_endpoint() {
    let rows = [
        (
            "refused as invalid_grant",
            ScriptedRefresh::RefreshExpired,
            Some(UpstreamReason::CredentialInvalid),
        ),
        (
            "token endpoint 400",
            ScriptedRefresh::TokenEndpoint(400),
            None,
        ),
    ];
    for (name, outcome, expected) in rows {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("creds.json");
        let seed = OAuthStore::open(&path).await.unwrap();
        seed.write_record("anthropic", rec_no_refresh(unix_now() + 3600))
            .await
            .unwrap();
        drop(seed);
        let flow = Arc::new(CountingFlow::new(outcome));
        let store = open_with_flow(&path, flow.clone()).await;

        // Act
        let err = store
            .on_auth_failure(&anthropic_ref())
            .await
            .expect_err(name);

        // Assert
        assert_eq!(flow.call_count(), 1, "{name}: the refresh was attempted");
        assert_eq!(err.upstream_reason(), expected, "{name}: {err:?}");
    }
}

/// A refused refresh, or a refresh of a seat with no stored login, names
/// the seat and the cause, and no `routectl login` command: the store
/// cannot know the invocation that would log that seat in again, and a
/// command without the seat's label would log in a different one. A seat
/// key that does not print exactly as stored is never printed stripped,
/// since the stripped key can be another seat's. The 401-driven path is the
/// one the server takes.
#[tokio::test]
async fn a_refused_refresh_names_the_seat_and_no_login_command() {
    const UNPRINTABLE: &str =
        "the seat for `anthropic` whose label holds characters that cannot be printed";
    const REFUSED: &str = "oauth refresh failed: refresh token for";
    let rows = [
        (
            "refused, default seat",
            true,
            None,
            format!("{REFUSED} `anthropic` expired or revoked"),
        ),
        (
            "refused, labeled seat",
            true,
            Some("work"),
            format!("{REFUSED} `anthropic#work` expired or revoked"),
        ),
        (
            "refused, control in label",
            true,
            Some("wo\u{1b}[2Jrk"),
            format!("{REFUSED} {UNPRINTABLE} expired or revoked"),
        ),
        (
            "refused, CSI before label",
            true,
            Some("\u{1b}[2Jwork"),
            format!("{REFUSED} {UNPRINTABLE} expired or revoked"),
        ),
        (
            "refused, non-ASCII label",
            true,
            Some("Jos\u{e9}"),
            format!("{REFUSED} `anthropic#Jos\u{e9}` expired or revoked"),
        ),
        (
            "not logged in, default seat",
            false,
            None,
            "no credentials for `anthropic`".to_string(),
        ),
        (
            "not logged in, labeled seat",
            false,
            Some("work"),
            "no credentials for `anthropic#work`".to_string(),
        ),
        (
            "not logged in, control in label",
            false,
            Some("wo\u{1b}[2Jrk"),
            format!("no credentials for {UNPRINTABLE}"),
        ),
        (
            "not logged in, CSI before label",
            false,
            Some("\u{1b}[2Jwork"),
            format!("no credentials for {UNPRINTABLE}"),
        ),
    ];
    for (row, is_stored, label, expected) in rows {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("creds.json");
        if is_stored {
            let seed = OAuthStore::open(&path).await.unwrap();
            seed.write_record(&seat_key("anthropic", label), rec_at(unix_now() + 10))
                .await
                .unwrap();
        }
        let flow = Arc::new(CountingFlow::new(ScriptedRefresh::RefreshExpired));
        let store = open_with_flow(&path, flow.clone()).await;

        // Act
        let err = store
            .on_auth_failure(&SecretRef::OAuth {
                provider: "anthropic".into(),
                label: label.map(str::to_string),
            })
            .await
            .unwrap_err();

        // Assert
        let msg = err.to_string();
        assert_eq!(
            flow.call_count(),
            u32::from(is_stored),
            "row `{row}`: a refresh is attempted only for a stored seat"
        );
        assert_eq!(msg, format!("auth: {expected}"), "row `{row}`");
        assert!(!msg.contains("routectl"), "row `{row}`: {msg}");
        assert!(!msg.chars().any(char::is_control), "row `{row}`: {msg}");
    }
}

#[tokio::test]
async fn force_refresh_returns_new_record_for_cli() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let seed = OAuthStore::open(&path).await.unwrap();
    seed.write_record("anthropic", rec_at(unix_now() + 3600))
        .await
        .unwrap();
    drop(seed);

    let flow = Arc::new(CountingFlow::new(ScriptedRefresh::Mint(
        "tok-cli-refresh".into(),
    )));
    let store = open_with_flow(&path, flow).await;

    let new_rec = store.force_refresh("anthropic", None).await.unwrap();
    assert_eq!(new_rec.access_token.expose(), "tok-cli-refresh");
    assert!(new_rec.expires_at_unix > unix_now());
}

#[tokio::test]
async fn refresh_label_targets_named_seat() {
    // `force_refresh(provider, Some(label))` must refresh ONLY the
    // named seat's record and leave the default seat byte-for-byte
    // intact. Drives the `routectl refresh <provider> --label <name>`
    // store path.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let seed = OAuthStore::open(&path).await.unwrap();
    // Both seats healthy: only the forced refresh on seat-b runs.
    seed.write_record(
        "anthropic",
        rec_named("tok-default-orig", unix_now() + 3600),
    )
    .await
    .unwrap();
    seed.write_record(
        "anthropic#seat-b",
        rec_named("tok-b-orig", unix_now() + 3600),
    )
    .await
    .unwrap();
    drop(seed);

    let flow = Arc::new(CountingFlow::new(ScriptedRefresh::Mint(
        "tok-b-refreshed".into(),
    )));
    let store = open_with_flow(&path, flow.clone()).await;

    let new_rec = store
        .force_refresh("anthropic", Some("seat-b"))
        .await
        .unwrap();
    assert_eq!(new_rec.access_token.expose(), "tok-b-refreshed");
    assert_eq!(flow.call_count(), 1, "exactly one refresh fired");

    // seat-b rotated; the default seat is untouched.
    let listed: BTreeMap<String, TokenRecord> = store.list().await.into_iter().collect();
    assert_eq!(
        listed["anthropic#seat-b"].access_token.expose(),
        "tok-b-refreshed"
    );
    assert_eq!(
        listed["anthropic"].access_token.expose(),
        "tok-default-orig",
        "the default seat must be untouched by a labeled refresh"
    );
}

/// `reload_from_disk` happy path: an external writer (sibling
/// `routectl login`, an editor) updated the credentials file. The
/// next reload must surface the new record via `list()`.
#[tokio::test]
async fn reload_from_disk_picks_up_external_mutation() {
    // Arrange: open a store, then mutate the on-disk file from
    // outside the store handle (mirroring a sibling `routectl
    // login` that writes through its own OAuthStore instance).
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("credentials.json");
    let store = OAuthStore::open(&path).await.unwrap();
    // First run: empty cache.
    assert!(store.list().await.is_empty());
    // External write through a fresh OAuthStore handle pinned to
    // the same path.
    let external = OAuthStore::open(&path).await.unwrap();
    external
        .write_record("anthropic", rec_at(unix_now() + 3600))
        .await
        .unwrap();
    drop(external);
    // The original handle's cache is still empty until reload.
    assert!(store.list().await.is_empty());

    // Act
    store.reload_from_disk().await.unwrap();

    // Assert: the freshly-loaded cache surfaces the new record.
    let listed: Vec<String> = store.list().await.into_iter().map(|(k, _)| k).collect();
    assert_eq!(listed, vec!["anthropic"]);
}

/// One external change to the credentials file between two reloads.
enum DiskEdit {
    None,
    Write(&'static str, &'static str),
    Remove(&'static str),
}

/// `reload_from_disk` reports exactly the seat keys whose stored record
/// differs between the cache it replaced and the file it loaded: a seat
/// added, removed or rewritten with a new value. Untouched seats beside the
/// edited one are the negative control in every row.
#[tokio::test]
async fn reload_from_disk_returns_exactly_the_changed_seat_keys() {
    let rows: [(&str, DiskEdit, &[&str]); 5] = [
        ("identical file", DiskEdit::None, &[]),
        (
            "seat added",
            DiskEdit::Write("anthropic#c", "tok-c"),
            &["anthropic#c"],
        ),
        (
            "seat removed",
            DiskEdit::Remove("anthropic#b"),
            &["anthropic#b"],
        ),
        (
            "seat value changed",
            DiskEdit::Write("anthropic#b", "tok-b2"),
            &["anthropic#b"],
        ),
        (
            "same value rewritten",
            DiskEdit::Write("anthropic#b", "tok-b"),
            &[],
        ),
    ];
    for (name, edit, expected) in rows {
        // Arrange: two seats loaded into the store's cache.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("credentials.json");
        let store = OAuthStore::open(&path).await.unwrap();
        let expiry = unix_now() + 3600;
        store
            .write_record("anthropic", rec_named("tok-a", expiry))
            .await
            .unwrap();
        store
            .write_record("anthropic#b", rec_named("tok-b", expiry))
            .await
            .unwrap();
        let external = OAuthStore::open(&path).await.unwrap();
        match edit {
            DiskEdit::None => {}
            DiskEdit::Write(seat, token) => {
                external
                    .write_record(seat, rec_named(token, expiry))
                    .await
                    .unwrap();
            }
            DiskEdit::Remove(seat) => {
                assert!(external.remove_provider(seat).await.unwrap(), "{name}");
            }
        }

        // Act
        let changed = store.reload_from_disk().await.unwrap();

        // Assert
        let expected: BTreeSet<String> = expected.iter().map(|k| (*k).to_string()).collect();
        assert_eq!(changed, expected, "{name}");
    }
}

/// A routine in-process refresh persists the rotated token to disk, and the
/// file watcher then reloads the store. The reload must see no change: the
/// cache already holds what the refresh wrote.
#[tokio::test]
async fn reload_after_an_in_process_refresh_reports_no_changed_seat() {
    // Arrange: a near-expiry seat refreshed through the store itself.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("credentials.json");
    let seed = OAuthStore::open(&path).await.unwrap();
    seed.write_record("anthropic", rec_at(unix_now() + 10))
        .await
        .unwrap();
    drop(seed);
    let flow = Arc::new(CountingFlow::new(ScriptedRefresh::Mint(
        "tok-refreshed".into(),
    )));
    let store = open_with_flow(&path, flow.clone()).await;
    let token = store
        .get(&SecretRef::OAuth {
            provider: "anthropic".into(),
            label: None,
        })
        .await
        .unwrap();
    assert_eq!(
        token, "tok-refreshed",
        "premise: the refresh rewrote the file"
    );
    assert_eq!(flow.call_count(), 1, "premise: one refresh ran");

    let reopened = OAuthStore::open(&path).await.unwrap();
    let on_disk: BTreeMap<String, TokenRecord> = reopened.list().await.into_iter().collect();
    let cached: BTreeMap<String, TokenRecord> = store.list().await.into_iter().collect();
    assert_eq!(on_disk["anthropic"].access_token.expose(), "tok-refreshed");
    assert_eq!(cached["anthropic"], on_disk["anthropic"]);

    // Act
    let changed = store.reload_from_disk().await.unwrap();

    // Assert
    assert!(changed.is_empty(), "got {changed:?}");
}

/// Seed `seats` on disk, then open a flow-backed store whose fake refresh
/// blocks on `barrier` until the test's external writer has run.
async fn open_rendezvous_store(
    path: &std::path::Path,
    seats: &[(&str, TokenRecord)],
    barrier: Arc<tokio::sync::Barrier>,
) -> (OAuthStore, Arc<CountingFlow>) {
    let seed = OAuthStore::open(path).await.unwrap();
    for (seat, rec) in seats {
        seed.write_record(seat, rec.clone()).await.unwrap();
    }
    drop(seed);
    let flow = Arc::new(
        CountingFlow::new(ScriptedRefresh::Mint("tok-a-refreshed".into())).with_rendezvous(barrier),
    );
    let store = open_with_flow(path, flow.clone()).await;
    (store, flow)
}

/// Refresh seat-a through `store` while a second handle writes
/// `external_seat` to disk between the refresh POST and its commit.
async fn refresh_seat_a_racing_external_write(
    store: &OAuthStore,
    path: &std::path::Path,
    barrier: Arc<tokio::sync::Barrier>,
    external_seat: &str,
    external_rec: TokenRecord,
) -> routectl_core::Result<String> {
    let external = OAuthStore::open(path).await.unwrap();
    let seat_a = SecretRef::OAuth {
        provider: "anthropic".into(),
        label: Some("seat-a".into()),
    };
    let (got, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(store.get(&seat_a), async {
            external
                .write_record(external_seat, external_rec)
                .await
                .unwrap();
            barrier.wait().await;
        })
    })
    .await
    .expect("the refresh must reach the token endpoint and rendezvous with the writer");
    got
}

/// A refresh that races an external re-login of the SAME seat keeps the
/// re-login on disk, hands it to the caller, and leaves the seat's cache
/// entry stale so the next watcher reload reports the seat changed.
#[tokio::test]
async fn refresh_racing_a_relogin_of_the_same_seat_keeps_the_relogin() {
    // Arrange
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("credentials.json");
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let seats = [(
        "anthropic#seat-a",
        rec_named("tok-a-stale", unix_now() + 10),
    )];
    let (store, flow) = open_rendezvous_store(&path, &seats, barrier.clone()).await;
    let relogin = rec_named("tok-a-relogin", unix_now() + 7200);

    // Act
    let got =
        refresh_seat_a_racing_external_write(&store, &path, barrier, "anthropic#seat-a", relogin)
            .await;

    // Assert
    assert_eq!(flow.call_count(), 1, "premise: the refresh POST ran");
    assert_eq!(
        got.unwrap(),
        "tok-a-relogin",
        "the caller gets the re-login"
    );
    let reopened = OAuthStore::open(&path).await.unwrap();
    let on_disk: BTreeMap<String, TokenRecord> = reopened.list().await.into_iter().collect();
    assert_eq!(
        on_disk["anthropic#seat-a"].access_token.expose(),
        "tok-a-relogin",
        "the re-login must survive on disk"
    );
    let changed = store.reload_from_disk().await.unwrap();
    assert!(
        changed.contains("anthropic#seat-a"),
        "the watcher must see the re-login; got {changed:?}"
    );
}

/// A sibling seat changed on disk during a refresh stays visible to the
/// next watcher reload; the refreshed seat itself reports no change.
#[tokio::test]
async fn sibling_change_during_a_refresh_is_reported_by_the_next_reload() {
    // Arrange
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("credentials.json");
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let seats = [
        (
            "anthropic#seat-a",
            rec_named("tok-a-stale", unix_now() + 10),
        ),
        ("anthropic#seat-b", rec_named("tok-b", unix_now() + 3600)),
    ];
    let (store, flow) = open_rendezvous_store(&path, &seats, barrier.clone()).await;
    let seat_b_relogin = rec_named("tok-b-relogin", unix_now() + 7200);

    // Act
    let got = refresh_seat_a_racing_external_write(
        &store,
        &path,
        barrier,
        "anthropic#seat-b",
        seat_b_relogin,
    )
    .await;

    // Assert
    assert_eq!(flow.call_count(), 1, "premise: the refresh POST ran");
    assert_eq!(got.unwrap(), "tok-a-refreshed");
    let reopened = OAuthStore::open(&path).await.unwrap();
    let on_disk: BTreeMap<String, TokenRecord> = reopened.list().await.into_iter().collect();
    assert_eq!(
        on_disk["anthropic#seat-a"].access_token.expose(),
        "tok-a-refreshed",
        "seat-a's refresh must be on disk"
    );
    assert_eq!(
        on_disk["anthropic#seat-b"].access_token.expose(),
        "tok-b-relogin"
    );
    let changed = store.reload_from_disk().await.unwrap();
    let expected: BTreeSet<String> = ["anthropic#seat-b".to_string()].into();
    assert_eq!(changed, expected);
}

/// `reload_from_disk` against a corrupted file (garbage bytes
/// written between snapshots) must surface the parse error AND
/// leave the in-memory cache untouched. Mirrors the disk-first
/// ordering invariant of `write_record`.
#[tokio::test]
async fn reload_from_disk_corrupt_file_keeps_cache() {
    // Arrange: seed a healthy record on disk and in memory.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("credentials.json");
    let store = OAuthStore::open(&path).await.unwrap();
    store
        .write_record("anthropic", rec_at(unix_now() + 3600))
        .await
        .unwrap();
    let pre: Vec<String> = store.list().await.into_iter().map(|(k, _)| k).collect();
    assert_eq!(pre, vec!["anthropic"]);

    // Overwrite the file with garbage that still passes the
    // mode-600 hygiene check but fails JSON parse.
    std::fs::write(&path, b"<<corrupt-json>>").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    // Act
    let err = store.reload_from_disk().await.unwrap_err();

    // Assert: error is a CorruptedFile, cache unchanged.
    match err {
        OAuthError::CorruptedFile { .. } => {}
        other => panic!("expected CorruptedFile, got {other:?}"),
    }
    let post: Vec<String> = store.list().await.into_iter().map(|(k, _)| k).collect();
    assert_eq!(
        pre, post,
        "memory cache must not change when reload parse fails"
    );
}

/// `reload_from_disk` against a missing file (deleted between
/// snapshots) must succeed with an empty cache -- callers treat
/// this as a degraded state but it is not a crash. Matches
/// `file_io::load`'s NotFound -> empty semantics.
#[tokio::test]
async fn reload_from_disk_missing_file_returns_empty_cache() {
    // Arrange: seed, then delete the file.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("credentials.json");
    let store = OAuthStore::open(&path).await.unwrap();
    store
        .write_record("anthropic", rec_at(unix_now() + 3600))
        .await
        .unwrap();
    std::fs::remove_file(&path).unwrap();

    // Act
    store
        .reload_from_disk()
        .await
        .expect("reload of missing file should succeed (empty cache)");

    // Assert: cache reflects on-disk truth (nothing).
    assert!(
        store.list().await.is_empty(),
        "missing file must yield empty cache"
    );
}

/// Refresh preserves session_id across token rotation. The
/// OAuthFlow trait has no slot for the prior record; the store
/// backfills `session_id` from the in-memory `current` record
/// before persisting the freshly-minted one.
#[tokio::test]
async fn refresh_preserves_session_id_across_rotation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    // Seed a record with a known session_id and a near-expiry
    // access token so the lazy refresh path fires.
    let seed = OAuthStore::open(&path).await.unwrap();
    let mut seeded = rec_at(unix_now() + 10);
    seeded.session_id = Some("seeded-session-uuid".into());
    seed.write_record("anthropic", seeded).await.unwrap();
    drop(seed);

    let flow = Arc::new(CountingFlow::new(ScriptedRefresh::Mint(
        "tok-refreshed".into(),
    )));
    let store = open_with_flow(&path, flow.clone()).await;

    // Trigger refresh through `get`.
    let _ = store
        .get(&SecretRef::OAuth {
            provider: "anthropic".into(),
            label: None,
        })
        .await
        .unwrap();
    assert_eq!(flow.call_count(), 1, "exactly one refresh fired");

    // The persisted record carries the original session_id.
    let listed = store.list().await;
    assert_eq!(listed.len(), 1);
    let post = &listed[0].1;
    assert_eq!(
        post.session_id.as_deref(),
        Some("seeded-session-uuid"),
        "session_id must be preserved across token rotation",
    );
    assert_eq!(post.access_token.expose(), "tok-refreshed");
}

/// A `reload_from_disk` that brings in a re-login of the seat while a
/// refresh POST is in flight must win: the refresh result is discarded
/// and the reloaded token left in cache, because the commit finds a
/// different grant for the seat on disk.
///
/// Interleaving: `CountingFlow` yields twice inside `refresh_token`.
/// The reload arm yields once first (so the refresh task starts), then
/// calls `reload_from_disk`. When the refresh task resumes, its commit
/// sees the re-login on disk and returns it without clobbering the cache.
#[tokio::test]
async fn reload_during_refresh_wins_over_stale_result() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");

    // Seed a near-expiry record on disk so `get` triggers a refresh.
    let seed = OAuthStore::open(&path).await.unwrap();
    seed.write_record("anthropic", rec_at(unix_now() + 10))
        .await
        .unwrap();
    drop(seed);

    // CountingFlow with yield_once: refresh POST suspends mid-flight
    // so the reload arm can run between gen-snapshot and write-back.
    let flow =
        Arc::new(CountingFlow::new(ScriptedRefresh::Mint("tok-from-refresh".into())).with_yield());
    let store = open_with_flow(&path, flow.clone()).await;

    // Write a newer record to disk via a separate handle -- this is
    // what reload_from_disk will pick up.
    let writer = OAuthStore::open(&path).await.unwrap();
    writer
        .write_record("anthropic", rec_named("tok-from-reload", unix_now() + 7200))
        .await
        .unwrap();
    drop(writer);

    // Run both operations concurrently on the same store. The refresh
    // (triggered by near-expiry) wins the per-provider mutex first,
    // captures gen_before, then yields to let the reload arm advance.
    // The reload arm yields once so the refresh arm can start and
    // reach its yield point before reload runs.
    let store_a = store.clone();
    let store_b = store.clone();
    let (get_result, reload_result) = tokio::join!(
        // Arm A: trigger a refresh via the near-expiry path.
        async move {
            store_a
                .get(&SecretRef::OAuth {
                    provider: "anthropic".into(),
                    label: None,
                })
                .await
        },
        // Arm B: yield once (so A starts), then reload the re-login
        // before A can acquire the file write lock.
        async move {
            tokio::task::yield_now().await;
            store_b.reload_from_disk().await
        }
    );

    assert!(get_result.is_ok(), "get should succeed: {get_result:?}");
    assert!(
        reload_result.is_ok(),
        "reload should succeed: {reload_result:?}"
    );
    // The refresh endpoint was called exactly once (it just
    // discarded its result because the seat was re-logged in).
    assert_eq!(flow.call_count(), 1, "refresh endpoint called exactly once");

    // The in-memory cache must reflect the reloaded token, not the
    // refresh result: the re-login on disk must have forced the
    // refresh arm to discard its write-back.
    let listed = store.list().await;
    assert_eq!(listed.len(), 1, "exactly one provider in cache");
    let in_memory_tok = listed[0].1.access_token.expose().to_string();
    assert_eq!(
        in_memory_tok, "tok-from-reload",
        "reload must win over in-flight stale refresh; got: {in_memory_tok}"
    );
}

#[tokio::test]
async fn refresh_single_flight_is_per_seat() {
    // Two distinct near-expiry seats refreshed concurrently must run
    // their refreshes CONCURRENTLY -- per-seat single-flight keys the
    // gate on the seat key, so seat-a's refresh takes a different lock
    // than seat-b's and the two overlap. The concurrency gauge in the
    // fake flow observes max-in-flight == 2 only when both arms are
    // inside `refresh_token` at once; a shared per-provider lock would
    // serialize them (max == 1) even though the total count is 2 in
    // both designs (each seat's double-check still finds its own
    // record stale). The gauge is therefore the discriminating
    // assertion; the count is a secondary check.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let seed = OAuthStore::open(&path).await.unwrap();
    seed.write_record("anthropic", rec_named("tok-a-stale", unix_now() + 10))
        .await
        .unwrap();
    seed.write_record(
        "anthropic#seat-b",
        rec_named("tok-b-stale", unix_now() + 10),
    )
    .await
    .unwrap();
    drop(seed);

    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let flow = Arc::new(
        CountingFlow::new(ScriptedRefresh::Mint("tok-refreshed".into()))
            .with_concurrency_gauge()
            .with_rendezvous(barrier.clone()),
    );
    let store = open_with_flow(&path, flow.clone()).await;
    let store2 = store.clone();
    let r_a = SecretRef::OAuth {
        provider: "anthropic".into(),
        label: None,
    };
    let r_b = SecretRef::OAuth {
        provider: "anthropic".into(),
        label: Some("seat-b".into()),
    };

    // Bound the join with a timeout: with per-seat locks both arms
    // reach the rendezvous and proceed; a shared per-provider lock
    // parks the second arm on the lock so it never reaches the
    // barrier, deadlocking -- the timeout turns that into a loud
    // failure rather than a silent pass.
    let (a, b) = tokio::time::timeout(std::time::Duration::from_secs(5), async move {
        tokio::join!(async move { store.get(&r_a).await }, async move {
            store2.get(&r_b).await
        })
    })
    .await
    .expect(
        "per-seat single-flight must let both seats refresh concurrently; \
         a shared per-provider lock would deadlock the rendezvous barrier",
    );
    assert_eq!(a.unwrap(), "tok-refreshed");
    assert_eq!(b.unwrap(), "tok-refreshed");
    assert_eq!(
        flow.max_in_flight(),
        2,
        "distinct seats must refresh concurrently: a shared per-provider \
         lock would serialize them to max-in-flight 1"
    );
    assert_eq!(flow.call_count(), 2, "one refresh per seat");
}

#[tokio::test]
async fn concurrent_get_same_seat_collapses_to_one_refresh() {
    // Regression pin for the labeled-seat path: two concurrent gets
    // on the SAME labeled seat must still collapse to one refresh
    // through that seat's single-flight gate (mirrors the unlabeled
    // `concurrent_get_calls_collapse_to_single_refresh`).
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let seed = OAuthStore::open(&path).await.unwrap();
    seed.write_record(
        "anthropic#seat-b",
        rec_named("tok-b-stale", unix_now() + 10),
    )
    .await
    .unwrap();
    drop(seed);

    let flow =
        Arc::new(CountingFlow::new(ScriptedRefresh::Mint("tok-refreshed".into())).with_yield());
    let store = open_with_flow(&path, flow.clone()).await;
    let store2 = store.clone();
    let r = SecretRef::OAuth {
        provider: "anthropic".into(),
        label: Some("seat-b".into()),
    };
    let r2 = r.clone();

    let (a, b) = tokio::join!(async move { store.get(&r).await }, async move {
        store2.get(&r2).await
    });
    assert_eq!(a.unwrap(), "tok-refreshed");
    assert_eq!(b.unwrap(), "tok-refreshed");
    assert_eq!(
        flow.call_count(),
        1,
        "same-seat concurrent gets must collapse to one refresh"
    );
}

#[tokio::test]
async fn session_id_preserved_per_seat_across_refresh() {
    // seat-b's session_id must survive its own refresh and be
    // independent of the default seat's session_id. Per-seat map
    // keys make preservation automatic: the refresh reads and
    // re-writes the SAME seat's record.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let seed = OAuthStore::open(&path).await.unwrap();
    // Default seat: distinct session id, fresh (no refresh).
    let mut default = rec_named("tok-a", unix_now() + 3600);
    default.session_id = Some("session-default".into());
    seed.write_record("anthropic", default).await.unwrap();
    // seat-b: distinct session id, near-expiry so its refresh fires.
    let mut seat_b = rec_named("tok-b-stale", unix_now() + 10);
    seat_b.session_id = Some("session-seat-b".into());
    seed.write_record("anthropic#seat-b", seat_b).await.unwrap();
    drop(seed);

    let flow = Arc::new(CountingFlow::new(ScriptedRefresh::Mint(
        "tok-b-refreshed".into(),
    )));
    let store = open_with_flow(&path, flow.clone()).await;

    // Trigger seat-b's refresh via the near-expiry get path.
    let _ = store
        .get(&SecretRef::OAuth {
            provider: "anthropic".into(),
            label: Some("seat-b".into()),
        })
        .await
        .unwrap();
    assert_eq!(flow.call_count(), 1, "exactly one refresh fired");

    // Read both seats back from the in-memory cache.
    let listed: BTreeMap<String, TokenRecord> = store.list().await.into_iter().collect();
    assert_eq!(
        listed["anthropic#seat-b"].session_id.as_deref(),
        Some("session-seat-b"),
        "seat-b's session_id must survive its own refresh"
    );
    assert_eq!(
        listed["anthropic#seat-b"].access_token.expose(),
        "tok-b-refreshed"
    );
    assert_eq!(
        listed["anthropic"].session_id.as_deref(),
        Some("session-default"),
        "the default seat's session_id must be independent and untouched"
    );
}

#[tokio::test]
async fn refresh_commit_does_not_clobber_sibling_seat() {
    // Arrange: seed seat A near-expiry so a `get` triggers a refresh;
    // open a handle with the fake flow (cache holds only seat A).
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let seed = OAuthStore::open(&path).await.unwrap();
    seed.write_record("anthropic", rec_at(unix_now() + 10))
        .await
        .unwrap();
    drop(seed);
    let flow = Arc::new(CountingFlow::new(ScriptedRefresh::Mint(
        "tok-a-refreshed".into(),
    )));
    let store = open_with_flow(&path, flow.clone()).await;

    // A sibling writes seat B to disk out of band, after the flow-backed
    // handle's cache loaded.
    let sibling = OAuthStore::open(&path).await.unwrap();
    sibling
        .write_record("anthropic#seat-b", rec_named("tok-b", unix_now() + 3600))
        .await
        .unwrap();
    drop(sibling);

    // Act: trigger seat A's refresh through the near-expiry get path.
    let tok = store
        .get(&SecretRef::OAuth {
            provider: "anthropic".into(),
            label: None,
        })
        .await
        .unwrap();
    assert_eq!(tok, "tok-a-refreshed");
    assert_eq!(flow.call_count(), 1, "exactly one refresh fired");

    // Assert: the refresh commit merged onto the disk-fresh state, so the
    // sibling seat survives alongside the rotated seat A.
    let reopened = OAuthStore::open(&path).await.unwrap();
    let listed: BTreeMap<String, TokenRecord> = reopened.list().await.into_iter().collect();
    assert_eq!(
        listed["anthropic"].access_token.expose(),
        "tok-a-refreshed",
        "seat A must carry the refreshed token"
    );
    assert_eq!(
        listed["anthropic#seat-b"].access_token.expose(),
        "tok-b",
        "sibling seat B must survive the refresh commit"
    );
}

#[tokio::test]
async fn refresh_does_not_resurrect_logged_out_seat() {
    // Arrange: seed a seat, then open a flow-backed handle whose cache
    // still holds it. A sibling logs the seat OUT on disk before the
    // handle's refresh commits.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let seed = OAuthStore::open(&path).await.unwrap();
    seed.write_record("anthropic", rec_at(unix_now() + 3600))
        .await
        .unwrap();
    drop(seed);
    let flow = Arc::new(CountingFlow::new(ScriptedRefresh::Mint(
        "tok-refreshed".into(),
    )));
    let store = open_with_flow(&path, flow.clone()).await;

    // Sibling logs the seat out on disk out of band.
    let sibling = OAuthStore::open(&path).await.unwrap();
    assert!(sibling.logout("anthropic").await.unwrap());
    drop(sibling);

    // Act: force a refresh from the stale handle. The POST runs, but the
    // commit re-reads the disk-fresh state (seat gone).
    let result = store.force_refresh("anthropic", None).await;

    // Assert: the sibling logout is authoritative -- the refresh must NOT
    // re-add the seat, and the operation surfaces the logged-out state.
    assert!(
        result.is_err(),
        "refresh against a logged-out seat must not succeed"
    );
    assert_eq!(
        flow.call_count(),
        1,
        "the refresh POST ran but its result was discarded"
    );
    let reopened = OAuthStore::open(&path).await.unwrap();
    assert!(
        reopened.list().await.is_empty(),
        "a logged-out seat must not be resurrected on disk"
    );
    let changed = store.reload_from_disk().await.unwrap();
    assert!(
        changed.contains("anthropic"),
        "the watcher must still see the logout; got {changed:?}"
    );
}

#[tokio::test]
async fn transient_failure_enters_cooldown_second_call_skips_flow() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let flow = Arc::new(CountingFlow::new(ScriptedRefresh::Transient));
    let store = seed_near_expiry_with_flow(&path, flow.clone()).await;
    store.set_cooldown_clock_for_tests(1_000);

    // First get: the flow fires once and fails transiently, arming
    // the per-seat cooldown (5s base).
    let first = store.get(&anthropic_ref()).await;
    assert!(first.is_err(), "transient refresh failure must surface");
    assert_eq!(flow.call_count(), 1, "first wave POSTs exactly once");

    // Second get inside the cooldown window: must fail fast WITHOUT a
    // second POST. The flow count stays 1.
    let second = store.get(&anthropic_ref()).await;
    let err = second.expect_err("cooldown must fail fast");
    assert!(
        err.to_string().contains("temporarily unavailable"),
        "suppressed error must be the retryable cooldown message: {err}"
    );
    assert_eq!(
        flow.call_count(),
        1,
        "second call within cooldown must not invoke the flow"
    );
}

#[tokio::test]
async fn cooldown_expiry_allows_exactly_one_retry_under_concurrency() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let flow = Arc::new(CountingFlow::new(ScriptedRefresh::Transient).with_yield());
    let store = seed_near_expiry_with_flow(&path, flow.clone()).await;
    store.set_cooldown_clock_for_tests(1_000);

    // Arm the cooldown: one failed POST -> next_allowed = 1005.
    let _ = store.get(&anthropic_ref()).await;
    assert_eq!(flow.call_count(), 1);
    let (consecutive, next_allowed, _) = store.cooldown_snapshot("anthropic").unwrap();
    assert_eq!((consecutive, next_allowed), (1, 1_005));

    // Advance to the boundary (window elapsed) and fire two concurrent
    // callers. The per-seat single-flight lets exactly one through the
    // POST; the other parks on the lock, re-double-checks, and is then
    // suppressed by the freshly re-armed cooldown. Net: +1 POST only.
    store.set_cooldown_clock_for_tests(1_005);
    let ref_a = anthropic_ref();
    let ref_b = anthropic_ref();
    let (a, b) = tokio::join!(store.get(&ref_a), store.get(&ref_b));
    assert!(a.is_err() && b.is_err());
    assert_eq!(
        flow.call_count(),
        2,
        "exactly one retry POST fires past the cooldown window"
    );
    // The retry re-armed the cooldown at the next exponential step
    // (consecutive 2 -> 10s window).
    let (consecutive, next_allowed, _) = store.cooldown_snapshot("anthropic").unwrap();
    assert_eq!((consecutive, next_allowed), (2, 1_015));
}

#[tokio::test]
async fn success_clears_cooldown_and_resets_consecutive() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let flow = Arc::new(CountingFlow::new(ScriptedRefresh::Transient));
    let store = seed_near_expiry_with_flow(&path, flow.clone()).await;
    store.set_cooldown_clock_for_tests(1_000);

    // Fail once to arm the cooldown.
    let _ = store.get(&anthropic_ref()).await;
    assert!(store.cooldown_snapshot("anthropic").is_some());

    // Recover: advance past the window, flip the flow to success.
    store.set_cooldown_clock_for_tests(1_005);
    flow.set_outcome(ScriptedRefresh::Mint("tok-ok".into()));
    let tok = store.get(&anthropic_ref()).await.unwrap();
    assert_eq!(tok, "tok-ok");
    assert_eq!(flow.call_count(), 2);
    assert!(
        store.cooldown_snapshot("anthropic").is_none(),
        "a successful refresh must clear the seat's cooldown"
    );

    // A subsequent transient failure re-enters at the 5s base, proving
    // consecutive reset to zero (not carried over from before).
    store.set_cooldown_clock_for_tests(2_000);
    store.record_transient_failure("anthropic", "anthropic", &OAuthError::Network("x".into()));
    let (consecutive, next_allowed, _) = store.cooldown_snapshot("anthropic").unwrap();
    assert_eq!(
        (consecutive, next_allowed),
        (1, 2_005),
        "post-recovery backoff restarts at the 5s base"
    );
}

#[tokio::test]
async fn refresh_expired_never_enters_cooldown() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let flow = Arc::new(CountingFlow::new(ScriptedRefresh::RefreshExpired));
    let store = seed_near_expiry_with_flow(&path, flow.clone()).await;
    store.set_cooldown_clock_for_tests(1_000);

    // A terminal RefreshExpired must not arm the cooldown, so both
    // calls attempt a POST (two attempts, no suppression).
    let first = store.get(&anthropic_ref()).await;
    let second = store.get(&anthropic_ref()).await;
    assert!(first.is_err() && second.is_err());
    assert_eq!(
        flow.call_count(),
        2,
        "RefreshExpired must never be suppressed by a cooldown"
    );
    assert!(
        store.cooldown_snapshot("anthropic").is_none(),
        "RefreshExpired must never enter the cooldown"
    );
}

#[tokio::test]
async fn reset_triggers_clear_cooldown() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    // A plain store is enough; the cooldown is armed directly.
    let seed = OAuthStore::open(&path).await.unwrap();
    seed.write_record("anthropic", rec_at(unix_now() + 3600))
        .await
        .unwrap();
    drop(seed);
    let store = OAuthStore::open(&path).await.unwrap();
    store.set_cooldown_clock_for_tests(1_000);
    let arm = |s: &OAuthStore| {
        s.record_transient_failure("anthropic", "anthropic", &OAuthError::Network("x".into()));
    };

    // reload_from_disk clears the WHOLE map.
    arm(&store);
    assert!(store.cooldown_snapshot("anthropic").is_some());
    store.reload_from_disk().await.unwrap();
    assert!(
        store.cooldown_snapshot("anthropic").is_none(),
        "reload_from_disk must clear the cooldown map"
    );

    // write_record clears the seat.
    arm(&store);
    store
        .write_record("anthropic", rec_at(unix_now() + 3600))
        .await
        .unwrap();
    assert!(
        store.cooldown_snapshot("anthropic").is_none(),
        "write_record must clear the seat's cooldown"
    );

    // remove_provider clears the seat.
    arm(&store);
    store.remove_provider("anthropic").await.unwrap();
    assert!(
        store.cooldown_snapshot("anthropic").is_none(),
        "remove_provider must clear the seat's cooldown"
    );
}

#[tokio::test]
async fn a_reload_that_keeps_pauses_ends_only_that_of_a_login_with_another_token() {
    // Arrange
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let other = OAuthStore::open(&path).await.unwrap();
    for seat in ["anthropic#kept", "anthropic#new", "anthropic#gone"] {
        let record = rec_at(unix_now() + 3600);
        other.write_record(seat, record).await.unwrap();
    }
    let store = OAuthStore::open(&path).await.unwrap();
    store.set_cooldown_clock_for_tests(1_000);
    for seat in ["anthropic#kept", "anthropic#new", "anthropic#gone"] {
        store.record_transient_failure("anthropic", seat, &OAuthError::Network("x".into()));
    }
    let replaced = rec_named("another-token", unix_now() + 3600);
    other.write_record("anthropic#new", replaced).await.unwrap();
    other.remove_provider("anthropic#gone").await.unwrap();

    // Act
    let changed = store.reload_from_disk_keeping_pauses().await.unwrap();

    // Assert
    let changed: Vec<_> = changed.records.iter().map(String::as_str).collect();
    assert_eq!(changed, ["anthropic#gone", "anthropic#new"]);
    let is_paused = |seat| store.cooldown_snapshot(seat).is_some();
    assert!(is_paused("anthropic#kept"));
    assert!(!is_paused("anthropic#new"));
    assert!(!is_paused("anthropic#gone"));
}

#[tokio::test]
async fn cli_force_refresh_bypasses_active_cooldown() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let flow = Arc::new(CountingFlow::new(ScriptedRefresh::Transient));
    let store = seed_near_expiry_with_flow(&path, flow.clone()).await;
    store.set_cooldown_clock_for_tests(1_000);

    // Arm the cooldown via a request-time refresh.
    let _ = store.get(&anthropic_ref()).await;
    assert_eq!(flow.call_count(), 1);

    // A request-time get() inside the window is suppressed (no POST).
    let _ = store.get(&anthropic_ref()).await;
    assert_eq!(flow.call_count(), 1, "request-time path stays suppressed");

    // The CLI force-refresh escape hatch POSTs despite the cooldown.
    let forced = store.force_refresh("anthropic", None).await;
    assert!(forced.is_err(), "the forced POST still failed transiently");
    assert_eq!(
        flow.call_count(),
        2,
        "CLI force-refresh must bypass the cooldown and attempt the POST"
    );

    // The forced call's transient outcome must still re-arm the
    // cooldown for the request-time paths: consecutive advances 1 -> 2
    // (10s window) at the pinned clock (1_000 + 10 = 1_010).
    let (consecutive, next_allowed, _) = store.cooldown_snapshot("anthropic").unwrap();
    assert_eq!(
        (consecutive, next_allowed),
        (2, 1_010),
        "the bypassed force-refresh still records its transient outcome"
    );
}

#[test]
fn only_a_final_refusal_and_a_missing_login_are_no_passing_failure() {
    let endpoint = |text: &str| OAuthError::TokenEndpoint(text.into());
    let passing = [
        OAuthError::Network("reset".into()),
        endpoint("429 https://idp.example/token"),
        endpoint("503 https://idp.example/token"),
        endpoint("400 https://idp.example/token"),
        endpoint("401 https://idp.example/token"),
        endpoint("403 https://idp.example/token"),
        endpoint("token response is not valid UTF-8"),
        OAuthError::Io("open: No space left on device".into()),
    ];
    let access_expired = false;
    for err in passing {
        assert_eq!(
            classify_refresh_failure(&err, access_expired),
            RefreshOutcome::Transient { access_expired },
            "{err:?}"
        );
    }
    for (err, cause) in [
        (
            OAuthError::RefreshExpired("anthropic".into()),
            DefinitiveCause::Revoked,
        ),
        (
            OAuthError::NotLoggedIn("anthropic".into()),
            DefinitiveCause::NotLoggedIn,
        ),
    ] {
        assert_eq!(
            classify_refresh_failure(&err, access_expired),
            RefreshOutcome::Definitive(cause),
            "{err:?}"
        );
    }
}

#[test]
fn cooldown_reason_is_class_only_and_drops_urls() {
    // TokenEndpoint "{status} {url}" -> class + status, no URL.
    assert_eq!(
        cooldown_reason(&OAuthError::TokenEndpoint(
            "503 https://console.anthropic.com/v1/oauth/token".into()
        )),
        "token_endpoint 503"
    );
    // TokenEndpoint with no parseable leading status -> bare class.
    assert_eq!(
        cooldown_reason(&OAuthError::TokenEndpoint(
            "token response is not valid UTF-8".into()
        )),
        "token_endpoint"
    );
    // Network errors carry no endpoint detail worth retaining.
    assert_eq!(
        cooldown_reason(&OAuthError::Network(
            "connection reset by peer to https://idp.example/token".into()
        )),
        "network"
    );
}

#[test]
fn a_failure_of_the_credentials_file_is_named_without_its_path() {
    const PATH: &str = "/home/someone/credentials.json";
    let rows = [
        OAuthError::Io(format!("open {PATH}: No space left on device")),
        OAuthError::CorruptedFile {
            path: PATH.into(),
            detail: "syntax error at line 1 column 1".into(),
        },
        OAuthError::SchemaMismatch {
            found: 9,
            expected: 1,
            path: PATH.into(),
        },
    ];
    for err in rows {
        assert_eq!(cooldown_reason(&err), "credentials_file", "{err:?}");
    }
}

#[tokio::test]
async fn cooldown_observability_contract() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let store = OAuthStore::open(&path).await.unwrap();
    store.set_cooldown_clock_for_tests(1_000);
    // Provider refresh errors format as "{status} {url}"; the retained
    // reason and the log field must reduce that to a class-only label
    // with no URL.
    let url = "https://console.anthropic.com/v1/oauth/token";
    let boom = || OAuthError::TokenEndpoint(format!("503 {url}"));

    // Drive the observability surface synchronously through the
    // private state transitions so the captured subscriber sees every
    // event on this thread: one entry, two suppressed attempts, one
    // extension, then recovery.
    let events = routectl_testkit::capture_events(|| {
        store.record_transient_failure("anthropic", "anthropic", &boom());
        assert!(store.cooldown_remaining("anthropic").is_some());
        assert!(store.cooldown_remaining("anthropic").is_some());
        store.record_transient_failure("anthropic", "anthropic", &boom());
        store.clear_cooldown_on_success("anthropic", "anthropic");
    });

    let entered: Vec<_> = events
        .iter()
        .filter(|e| e.message == "oauth_refresh_cooldown_entered")
        .collect();
    assert_eq!(
        entered.len(),
        2,
        "WARN fires once per entry/extension, never per suppressed attempt"
    );
    for e in &entered {
        assert_eq!(e.level, tracing::Level::WARN);
        assert_eq!(e.field("provider"), Some("anthropic"));
        assert_eq!(e.field("seat"), Some("anthropic"));
        assert_eq!(e.field("failure_class"), Some("token_endpoint"));
        assert!(e.field("consecutive_failures").is_some());
        assert!(e.field("cooldown_ms").is_some());
        // Class-only reason: the leading status survives, the URL never
        // reaches the log field.
        assert_eq!(e.field("reason"), Some("token_endpoint 503"));
        assert!(
            !e.field("reason").unwrap().contains(url),
            "cooldown reason must not carry the token-endpoint URL"
        );
    }
    // Entry then extension: 5s then 10s windows.
    assert_eq!(entered[0].field("cooldown_ms"), Some("5000"));
    assert_eq!(entered[1].field("cooldown_ms"), Some("10000"));

    let recovered: Vec<_> = events
        .iter()
        .filter(|e| e.message == "oauth_refresh_recovered")
        .collect();
    assert_eq!(recovered.len(), 1, "recovery INFO fires exactly once");
    assert_eq!(recovered[0].level, tracing::Level::INFO);
    assert_eq!(
        recovered[0].field("suppressed_attempts"),
        Some("2"),
        "recovery reports the accumulated suppressed count"
    );
    assert_eq!(recovered[0].field("consecutive_failures"), Some("2"));
}

#[tokio::test]
async fn only_a_terminal_refresh_failure_carries_a_credential_reason() {
    let rows = [
        (
            "refresh expired",
            ScriptedRefresh::RefreshExpired,
            Some(UpstreamReason::CredentialInvalid),
        ),
        ("network", ScriptedRefresh::Transient, None),
        (
            "token endpoint 429",
            ScriptedRefresh::TokenEndpoint(429),
            None,
        ),
        (
            "token endpoint 503",
            ScriptedRefresh::TokenEndpoint(503),
            None,
        ),
    ];
    for (name, outcome, expected) in rows {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("creds.json");
        let flow = Arc::new(CountingFlow::new(outcome));
        let store = seed_near_expiry_with_flow(&path, flow.clone()).await;

        // Act
        let err = store
            .on_auth_failure(&anthropic_ref())
            .await
            .expect_err(name);

        // Assert
        assert_eq!(flow.call_count(), 1, "{name}: the refresh was attempted");
        assert_eq!(err.upstream_reason(), expected, "{name}: {err:?}");
        let msg = err.to_string();
        assert!(
            msg.contains("`anthropic`"),
            "{name}: the operator detail names the seat: {msg}"
        );
        assert!(!msg.contains("routectl"), "{name}: names no command: {msg}");
    }
}
