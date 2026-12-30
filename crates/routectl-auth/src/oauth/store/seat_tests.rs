use crate::StoredLogin;
use crate::oauth::store::PeekedAccessToken;
use crate::oauth::store::scripted::{ScriptedRefresh, ScriptedRefreshFlow};
use crate::oauth::store::test_support::*;
use crate::oauth::types::SecretToken;
use routectl_core::AuthRecovery;

#[tokio::test]
async fn get_returns_token_when_fresh() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let store = OAuthStore::open(&path).await.unwrap();
    store
        .write_record("anthropic", rec_at(unix_now() + 3600))
        .await
        .unwrap();

    let tok = store
        .get(&SecretRef::OAuth {
            provider: "anthropic".into(),
            label: None,
        })
        .await
        .unwrap();
    assert_eq!(tok, "tok-abc");
}

#[tokio::test]
async fn get_errors_when_provider_not_logged_in() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let store = OAuthStore::open(&path).await.unwrap();

    let err = store
        .get(&SecretRef::OAuth {
            provider: "anthropic".into(),
            label: None,
        })
        .await
        .unwrap_err();
    assert!(err.to_string().contains("no credentials"));
}

#[tokio::test]
async fn get_errors_for_unknown_provider() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let store = OAuthStore::open(&path).await.unwrap();
    let err = store
        .get(&SecretRef::OAuth {
            provider: "made-up".into(),
            label: None,
        })
        .await
        .unwrap_err();
    assert!(err.to_string().contains("unknown oauth provider"));
}

#[tokio::test]
async fn get_rejects_non_oauth_ref() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let store = OAuthStore::open(&path).await.unwrap();
    let err = store.get(&SecretRef::Env("FOO".into())).await.unwrap_err();
    assert!(err.to_string().contains("oauth://"));
}

#[tokio::test]
async fn delete_removes_provider() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let store = OAuthStore::open(&path).await.unwrap();
    store
        .write_record("anthropic", rec_at(unix_now() + 3600))
        .await
        .unwrap();
    store
        .delete(&SecretRef::OAuth {
            provider: "anthropic".into(),
            label: None,
        })
        .await
        .unwrap();
    assert!(store.list().await.is_empty());
}

#[tokio::test]
async fn set_is_unsupported() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let store = OAuthStore::open(&path).await.unwrap();
    let err = store
        .set(
            &SecretRef::OAuth {
                provider: "anthropic".into(),
                label: None,
            },
            "tok",
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("routectl login"));
}

/// Resolving a seat with no stored login names the seat. The default seat
/// keeps the `routectl login <provider>` hint, which logs in exactly that
/// seat; a labeled seat gets no command, since the bare command would log
/// in the default seat and the store cannot print the label exactly.
#[tokio::test]
async fn get_without_record_names_the_seat_and_only_an_exact_login() {
    let rows = [
        (
            "default seat",
            None,
            "auth: no credentials for `anthropic`; run `routectl login anthropic` first",
        ),
        (
            "labeled seat",
            Some("work"),
            "auth: no credentials for `anthropic#work`",
        ),
        (
            "CSI before label",
            Some("\u{1b}[2Jwork"),
            "auth: no credentials for the seat for `anthropic` whose label holds \
             characters that cannot be printed",
        ),
    ];
    for (row, label, expected) in rows {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("creds.json");
        let store = OAuthStore::open(&path).await.unwrap();

        // Act
        let err = store
            .get(&SecretRef::OAuth {
                provider: "anthropic".into(),
                label: label.map(str::to_string),
            })
            .await
            .unwrap_err();

        // Assert
        assert_eq!(err.to_string(), expected, "row `{row}`");
    }
}

// ---- Labeled-seat resolution + per-seat single-flight ----

#[tokio::test]
async fn get_resolves_labeled_seat_token() {
    // Arrange: seed the default seat and a labeled seat with DISTINCT
    // tokens, both fresh so no refresh fires.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let store = OAuthStore::open(&path).await.unwrap();
    store
        .write_record("anthropic", rec_named("tok-default", unix_now() + 3600))
        .await
        .unwrap();
    store
        .write_record(
            "anthropic#seat-b",
            rec_named("tok-seat-b", unix_now() + 3600),
        )
        .await
        .unwrap();

    // Act / Assert: the labeled ref resolves seat-b's token; the
    // bare ref resolves the unlabeled record.
    let seat_b = store
        .get(&SecretRef::OAuth {
            provider: "anthropic".into(),
            label: Some("seat-b".into()),
        })
        .await
        .unwrap();
    assert_eq!(seat_b, "tok-seat-b");

    let default = store
        .get(&SecretRef::OAuth {
            provider: "anthropic".into(),
            label: None,
        })
        .await
        .unwrap();
    assert_eq!(default, "tok-default");
}

#[tokio::test]
async fn on_auth_failure_targets_only_the_named_seat() {
    // A 401 on a labeled seat force-refreshes that seat's record and
    // leaves the sibling default seat untouched.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let seed = OAuthStore::open(&path).await.unwrap();
    // Both seats healthy: only the force path on seat-b should run.
    seed.write_record("anthropic", rec_named("tok-a-orig", unix_now() + 3600))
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
        "tok-b-rotated".into(),
    )));
    let store = open_with_flow(&path, flow.clone()).await;

    store
        .on_auth_failure(&SecretRef::OAuth {
            provider: "anthropic".into(),
            label: Some("seat-b".into()),
        })
        .await
        .expect("forced refresh of seat-b should succeed");
    assert_eq!(flow.call_count(), 1, "exactly one refresh fired");

    // seat-b rotated; the default seat is byte-for-byte unchanged.
    let seat_b = store
        .get(&SecretRef::OAuth {
            provider: "anthropic".into(),
            label: Some("seat-b".into()),
        })
        .await
        .unwrap();
    assert_eq!(seat_b, "tok-b-rotated");
    let default = store
        .get(&SecretRef::OAuth {
            provider: "anthropic".into(),
            label: None,
        })
        .await
        .unwrap();
    assert_eq!(
        default, "tok-a-orig",
        "the default seat must be untouched by a 401 on seat-b"
    );
}

// ---- list_seats ----

#[tokio::test]
async fn oauth_list_seats_returns_default_plus_labeled_refs() {
    // A bare pool ref expands to one SecretRef per stored seat:
    // default first, then labeled seats in sorted order.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let store = OAuthStore::open(&path).await.unwrap();
    store
        .write_record("anthropic", rec_at(unix_now() + 3600))
        .await
        .unwrap();
    store
        .write_record("anthropic#seat-b", rec_at(unix_now() + 3600))
        .await
        .unwrap();
    store
        .write_record("anthropic#alpha", rec_at(unix_now() + 3600))
        .await
        .unwrap();

    let seats = store
        .list_seats(&SecretRef::OAuth {
            provider: "anthropic".into(),
            label: None,
        })
        .await
        .unwrap();

    assert_eq!(
        seats,
        vec![
            SecretRef::OAuth {
                provider: "anthropic".into(),
                label: None,
            },
            SecretRef::OAuth {
                provider: "anthropic".into(),
                label: Some("alpha".into()),
            },
            SecretRef::OAuth {
                provider: "anthropic".into(),
                label: Some("seat-b".into()),
            },
        ]
    );
}

#[tokio::test]
async fn oauth_list_seats_on_labeled_ref_returns_just_that_seat() {
    // An already-pinned ref returns only itself -- the operator
    // selected the seat, so enumeration does not widen it.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let store = OAuthStore::open(&path).await.unwrap();
    store
        .write_record("anthropic", rec_at(unix_now() + 3600))
        .await
        .unwrap();
    store
        .write_record("anthropic#seat-b", rec_at(unix_now() + 3600))
        .await
        .unwrap();

    let pinned = SecretRef::OAuth {
        provider: "anthropic".into(),
        label: Some("seat-b".into()),
    };
    let seats = store.list_seats(&pinned).await.unwrap();
    assert_eq!(seats, vec![pinned]);
}

#[tokio::test]
async fn oauth_list_seats_no_record_falls_back_to_single_ref() {
    // No stored seats (not logged in): enumeration returns the bare
    // ref so downstream "not logged in" guidance fires rather than an
    // empty pool that resolves to nothing.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let store = OAuthStore::open(&path).await.unwrap();

    let bare = SecretRef::OAuth {
        provider: "anthropic".into(),
        label: None,
    };
    let seats = store.list_seats(&bare).await.unwrap();
    assert_eq!(seats, vec![bare]);
}

#[tokio::test]
async fn peek_session_id_none_for_non_oauth_ref() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let store = OAuthStore::open(&path).await.unwrap();

    let sid = SecretStore::peek_session_id(&store, &SecretRef::Env("FOO".into())).await;
    assert!(sid.is_none(), "non-oauth ref must yield None");
}

#[tokio::test]
async fn peek_cloud_project_id_via_secret_store_trait_none_for_non_oauth_ref() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let store = OAuthStore::open(&path).await.unwrap();
    let pid = SecretStore::peek_cloud_project_id(&store, &SecretRef::Env("FOO".into())).await;
    assert!(pid.is_none(), "non-oauth ref must yield None");
}

#[tokio::test]
async fn set_cloud_project_id_via_secret_store_trait_non_oauth_ref_is_noop() {
    // Non-oauth refs use the default no-op; must not error.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let store = OAuthStore::open(&path).await.unwrap();
    let result =
        SecretStore::set_cloud_project_id(&store, &SecretRef::Env("FOO".into()), "proj").await;
    assert!(
        result.is_ok(),
        "non-oauth ref must be a no-op, not an error"
    );
}

fn oauth_ref(provider: &str, label: Option<&str>) -> SecretRef {
    SecretRef::OAuth {
        provider: provider.into(),
        label: label.map(str::to_string),
    }
}

#[tokio::test]
async fn probe_credential_classifies_each_failure_by_its_variant() {
    // Arrange: one logged-in seat, one missing seat, an unknown provider.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let store = OAuthStore::open(&path).await.unwrap();
    store
        .write_record("anthropic#a", rec_at(unix_now() + 3600))
        .await
        .unwrap();
    let rows = [
        ("logged in", oauth_ref("anthropic", Some("a")), Ok(())),
        (
            "missing seat",
            oauth_ref("anthropic", Some("b")),
            Err(crate::CredentialProbeFailure::NotLoggedIn),
        ),
        (
            "unknown provider",
            oauth_ref("made-up", None),
            Err(crate::CredentialProbeFailure::Unreadable),
        ),
        (
            "non-oauth ref",
            SecretRef::Env("FOO".into()),
            Err(crate::CredentialProbeFailure::Unreadable),
        ),
    ];

    for (name, secret_ref, expected) in rows {
        // Act
        let probed = store.probe_credential(&secret_ref).await;

        // Assert
        assert_eq!(probed, expected, "{name}");
    }
}

#[tokio::test]
async fn probe_credential_on_a_degraded_store_is_unreadable_not_logged_out() {
    // Arrange: an unparseable credentials file opens degraded.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("credentials.json");
    write_creds_0600(&path, b"{ not json");
    let store = OAuthStore::open_or_degraded(&path).await.unwrap();

    // Act
    let probed = store.probe_credential(&oauth_ref("anthropic", None)).await;

    // Assert
    assert_eq!(probed, Err(crate::CredentialProbeFailure::Unreadable));
}

// ---- on_credential_rejected ----

/// [`rec_no_refresh`] far from expiry with `access` as its access token.
fn unrefreshable(access: &str) -> TokenRecord {
    TokenRecord {
        access_token: SecretToken::new(access),
        ..rec_no_refresh(unix_now() + 3600)
    }
}

/// What a store holding `cached` for the default seat did about a rejection
/// of it, with `on_disk` written by another process meanwhile.
async fn reject(cached: TokenRecord, on_disk: Option<TokenRecord>) -> (AuthRecovery, u32, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let other = OAuthStore::open(&path).await.unwrap();
    other.write_record("anthropic", cached).await.unwrap();
    let flow = Arc::new(CountingFlow::new(ScriptedRefresh::Mint(
        "tok-minted".into(),
    )));
    let store = open_with_flow(&path, flow.clone()).await;
    if let Some(record) = on_disk {
        other.write_record("anthropic", record).await.unwrap();
    }

    let recovery = store
        .on_credential_rejected(&anthropic_ref())
        .await
        .expect("the store answers");

    let now_served = store.get(&anthropic_ref()).await.unwrap();
    (recovery, flow.call_count(), now_served)
}

#[tokio::test]
async fn a_rejected_login_is_renewed_from_the_token_endpoint_or_from_the_file_or_not_at_all() {
    use AuthRecovery::{NotRenewable, Renewed};
    let rows = [
        (
            "refresh token stored",
            rec_at(unix_now() + 3600),
            None,
            (Renewed, 1, "tok-minted"),
        ),
        (
            "no refresh token",
            unrefreshable("tok-old"),
            None,
            (NotRenewable, 0, "tok-old"),
        ),
        (
            "no refresh token, same access token written again",
            unrefreshable("tok-old"),
            Some(rec_named("tok-old", unix_now() + 7200)),
            (NotRenewable, 0, "tok-old"),
        ),
        (
            "no refresh token, newer record without one",
            unrefreshable("tok-old"),
            Some(unrefreshable("tok-new")),
            (Renewed, 0, "tok-new"),
        ),
        (
            "no refresh token, newer record with one",
            unrefreshable("tok-old"),
            Some(rec_named("tok-new", unix_now() + 3600)),
            (Renewed, 0, "tok-new"),
        ),
    ];
    for (case, cached, on_disk, (recovery, posts, served)) in rows {
        // Act
        let outcome = reject(cached, on_disk).await;

        // Assert
        assert_eq!(outcome, (recovery, posts, served.to_string()), "{case}");
    }
}

#[tokio::test]
async fn a_record_taken_from_the_file_renews_every_rejection_until_the_reload_that_reports_it() {
    // Arrange: another process replaced both seats' logins.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let other = OAuthStore::open(&path).await.unwrap();
    for seat in ["anthropic", "anthropic#seat-b"] {
        other
            .write_record(seat, unrefreshable("tok-old"))
            .await
            .unwrap();
    }
    let store = OAuthStore::open(&path).await.unwrap();
    for seat in ["anthropic", "anthropic#seat-b"] {
        other
            .write_record(seat, unrefreshable("tok-new"))
            .await
            .unwrap();
    }

    // Act: two requests come back rejected with the replaced token, then two
    // reloads run.
    let first = store
        .on_credential_rejected(&anthropic_ref())
        .await
        .unwrap();
    let second = store
        .on_credential_rejected(&anthropic_ref())
        .await
        .unwrap();
    let sibling = store.peek_access_token("anthropic#seat-b").await;
    let reported = store.reload_from_disk().await.unwrap();
    let reported_again = store.reload_from_disk().await.unwrap();
    let after_the_reload = store
        .on_credential_rejected(&anthropic_ref())
        .await
        .unwrap();

    // Assert
    assert_eq!([first, second], [AuthRecovery::Renewed; 2]);
    assert!(
        sibling == PeekedAccessToken::Ready(SecretToken::new("tok-old")),
        "only the rejected seat is taken from the file"
    );
    let both: Vec<&str> = reported.iter().map(String::as_str).collect();
    assert_eq!(both, ["anthropic", "anthropic#seat-b"]);
    assert!(reported_again.is_empty(), "a change is reported once");
    assert_eq!(after_the_reload, AuthRecovery::NotRenewable);
}

#[tokio::test]
async fn a_rejected_login_without_a_refresh_token_is_not_renewable_when_the_file_is_unreadable() {
    // Arrange
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    let store = OAuthStore::open(&path).await.unwrap();
    store
        .write_record("anthropic", unrefreshable("tok-old"))
        .await
        .unwrap();
    std::fs::write(&path, b"{ not json").unwrap();

    // Act
    let recovery = store
        .on_credential_rejected(&anthropic_ref())
        .await
        .unwrap();

    // Assert
    assert_eq!(recovery, AuthRecovery::NotRenewable);
    assert_eq!(store.get(&anthropic_ref()).await.unwrap(), "tok-old");
}

#[tokio::test]
async fn rejections_arriving_together_all_take_the_new_login_and_none_refreshes_it() {
    for both_read_the_old_record in [false, true] {
        // Arrange: another process replaced the login with one that can be
        // refreshed.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("creds.json");
        let other = OAuthStore::open(&path).await.unwrap();
        other
            .write_record("anthropic", unrefreshable("tok-old"))
            .await
            .unwrap();
        let flow = Arc::new(CountingFlow::new(ScriptedRefresh::Mint(
            "tok-minted".into(),
        )));
        let store = open_with_flow(&path, flow.clone()).await;
        other
            .write_record("anthropic", rec_named("tok-new", unix_now() + 3600))
            .await
            .unwrap();

        // Act: without the guard, the first rejection is already reading the
        // file when the second asks for the record. Releasing the guard with
        // both queued on it lets both read the old record before either
        // reads the file.
        let queue = both_read_the_old_record.then(|| store.inner.file.try_write().unwrap());
        let seat = anthropic_ref();
        let (first, second, ()) = tokio::join!(
            store.on_credential_rejected(&seat),
            store.on_credential_rejected(&seat),
            async { drop(queue) },
        );

        // Assert
        let case = format!("both read the old record: {both_read_the_old_record}");
        assert_eq!(
            [first.unwrap(), second.unwrap()],
            [AuthRecovery::Renewed; 2],
            "{case}"
        );
        assert_eq!(flow.call_count(), 0, "{case}");
        assert_eq!(store.get(&seat).await.unwrap(), "tok-new", "{case}");
    }
}

/// A store that took `tok-new`, which has a refresh token, from the file at
/// [`ADOPTED_AT`] on a pinned clock; the token endpoint mints `tok-minted`.
/// The second store stands for another process.
async fn store_that_adopted(path: &std::path::Path) -> (OAuthStore, OAuthStore, Arc<CountingFlow>) {
    let other = OAuthStore::open(path).await.unwrap();
    other
        .write_record("anthropic", unrefreshable("tok-old"))
        .await
        .unwrap();
    let flow = Arc::new(CountingFlow::new(ScriptedRefresh::Mint(
        "tok-minted".into(),
    )));
    let store = open_with_flow(path, flow.clone()).await;
    other
        .write_record("anthropic", rec_named("tok-new", unix_now() + 3600))
        .await
        .unwrap();
    store.set_cooldown_clock_for_tests(ADOPTED_AT);
    let adopted = store.on_credential_rejected(&anthropic_ref()).await;
    assert_eq!(adopted.unwrap(), AuthRecovery::Renewed);
    (store, other, flow)
}

const ADOPTED_AT: u64 = 1_000_000;

#[tokio::test]
async fn an_adopted_login_is_refreshed_again_once_the_hold_is_over() {
    let cap = OAuthStore::COOLDOWN_CAP_SECS;
    let rows: [(&str, &[u64], u32, &str); 4] = [
        ("just before the cap", &[ADOPTED_AT + cap - 1], 0, "tok-new"),
        ("at the cap", &[ADOPTED_AT + cap], 1, "tok-minted"),
        (
            "at the cap, after rejections that found the same record",
            &[ADOPTED_AT + cap / 2, ADOPTED_AT + cap - 1, ADOPTED_AT + cap],
            1,
            "tok-minted",
        ),
        (
            "clock set back to before the adoption",
            &[ADOPTED_AT - 1],
            1,
            "tok-minted",
        ),
    ];
    for (case, rejected_at, posts, served) in rows {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let (store, _other, flow) = store_that_adopted(&dir.path().join("creds.json")).await;

        // Act
        for now in rejected_at {
            store.set_cooldown_clock_for_tests(*now);
            let recovery = store.on_credential_rejected(&anthropic_ref()).await;
            assert_eq!(recovery.unwrap(), AuthRecovery::Renewed, "{case}");
        }

        // Assert
        assert_eq!(flow.call_count(), posts, "{case}");
        assert_eq!(store.get(&anthropic_ref()).await.unwrap(), served, "{case}");
    }
}

#[tokio::test]
async fn adopting_another_newer_login_starts_the_hold_again() {
    // Arrange: a third login lands while the hold on the second lasts.
    let cap = OAuthStore::COOLDOWN_CAP_SECS;
    let dir = tempfile::tempdir().unwrap();
    let (store, other, flow) = store_that_adopted(&dir.path().join("creds.json")).await;
    other
        .write_record("anthropic", rec_named("tok-newest", unix_now() + 3600))
        .await
        .unwrap();
    let adopted_again_at = ADOPTED_AT + cap / 2;

    // Act
    let mut posts = Vec::new();
    for now in [
        adopted_again_at,
        adopted_again_at + cap - 1,
        adopted_again_at + cap,
    ] {
        store.set_cooldown_clock_for_tests(now);
        store
            .on_credential_rejected(&anthropic_ref())
            .await
            .unwrap();
        posts.push((
            flow.call_count(),
            store.get(&anthropic_ref()).await.unwrap(),
        ));
    }

    // Assert
    assert_eq!(
        posts,
        [
            (0, "tok-newest".to_string()),
            (0, "tok-newest".to_string()),
            (1, "tok-minted".to_string()),
        ]
    );
}

/// The check waits behind an adoption that moves both the clock and the
/// record's time. Judged by a clock read before the wait, the new adoption
/// would look like a clock set back.
#[tokio::test]
async fn a_hold_check_that_waited_for_an_adoption_reads_the_clock_after_it() {
    // Arrange
    let dir = tempfile::tempdir().unwrap();
    let (store, _other, _flow) = store_that_adopted(&dir.path().join("creds.json")).await;
    let adopted_again_at = ADOPTED_AT + 1;

    // Act
    let is_held = std::thread::scope(|scope| {
        let mut adopted = store.inner.adopted_seats.lock().unwrap();
        let (started, has_started) = std::sync::mpsc::channel();
        let store = &store;
        let check = scope.spawn(move || {
            started.send(()).unwrap();
            store.adoption_holds_refresh("anthropic")
        });
        has_started.recv().unwrap();
        // Long enough for the check to reach the lock. Too short a wait can
        // only hide a wrong order, never fail the right one.
        std::thread::sleep(std::time::Duration::from_millis(50));
        store.set_cooldown_clock_for_tests(adopted_again_at);
        adopted.insert("anthropic".into(), adopted_again_at);
        drop(adopted);
        check.join().unwrap()
    });

    // Assert
    assert!(is_held);
}

#[tokio::test]
async fn a_reload_after_the_hold_still_reports_the_adopted_seat() {
    // Arrange
    let dir = tempfile::tempdir().unwrap();
    let (store, _other, _flow) = store_that_adopted(&dir.path().join("creds.json")).await;
    store.set_cooldown_clock_for_tests(ADOPTED_AT + OAuthStore::COOLDOWN_CAP_SECS + 1);

    // Act
    let reported = store.reload_from_disk().await.unwrap();

    // Assert
    assert!(reported.contains("anthropic"));
}

#[tokio::test]
async fn stored_login_tells_stored_missing_and_unreadable_apart_without_refreshing() {
    // Arrange: an expired login a resolving read would refresh.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("creds.json");
    OAuthStore::open(&path)
        .await
        .unwrap()
        .write_record("codex", rec_at(1))
        .await
        .unwrap();
    let flow = Arc::new(ScriptedRefreshFlow::new(ScriptedRefresh::RefreshExpired));
    let store = OAuthStore::open_with_scripted_refresh_for_tests(&path, Arc::clone(&flow))
        .await
        .unwrap();
    let broken_path = dir.path().join("broken.json");
    std::fs::write(&broken_path, "{").unwrap();
    let broken = OAuthStore::open_or_degraded(&broken_path).await.unwrap();
    let rows = [
        (&store, "oauth://codex", StoredLogin::Present),
        (&store, "oauth://codex#other", StoredLogin::Missing),
        (&broken, "oauth://codex", StoredLogin::Unreadable),
    ];

    for (store, login, expected) in rows {
        // Act
        let found = store.stored_login(&SecretRef::parse(login).unwrap()).await;

        // Assert
        assert_eq!(found.unwrap(), expected, "{login}");
    }
    assert_eq!(flow.post_count(), 0, "no token was refreshed");
}

// ---- failures of a stored login ----

/// Every way a stored login fails a request is typed as one: the login is
/// missing, its file cannot be read, its renewal failed, or the renewal is
/// held back after a failure. A refused login keeps its own reason.
#[tokio::test]
async fn every_failure_of_a_stored_login_is_typed_as_one() {
    // Arrange
    let dir = tempfile::tempdir().unwrap();
    let empty = OAuthStore::open(dir.path().join("empty.json"))
        .await
        .unwrap();
    let broken_path = dir.path().join("broken.json");
    write_creds_0600(&broken_path, b"{ not json");
    let broken = OAuthStore::open_or_degraded(&broken_path).await.unwrap();
    let expired_store = |name: &str, answer: ScriptedRefresh| {
        let path = dir.path().join(name);
        async move {
            let seed = OAuthStore::open(&path).await.unwrap();
            seed.write_record("anthropic", rec_at(unix_now() + 10))
                .await
                .unwrap();
            open_with_flow(&path, Arc::new(ScriptedRefreshFlow::new(answer))).await
        }
    };
    let unreachable = expired_store("unreachable.json", ScriptedRefresh::Transient).await;
    let refused = expired_store("refused.json", ScriptedRefresh::RefreshExpired).await;
    let rows = [
        ("missing", &empty),
        ("unreadable", &broken),
        ("renewal failed", &unreachable),
        ("renewal held back", &unreachable),
        ("refused", &refused),
    ];

    for (row, store) in rows {
        let login = oauth_ref("anthropic", None);

        // Act
        let read = store.get(&login).await.unwrap_err();
        let renewed = store.on_auth_failure(&login).await.unwrap_err();

        // Assert
        for err in [read, renewed] {
            let is_typed = match row {
                "refused" => matches!(err, routectl_core::Error::Credential { .. }),
                _ => matches!(err, routectl_core::Error::StoredLogin(_)),
            };
            assert!(is_typed, "{row}: {err:?}");
            assert!(err.is_stored_login_failure(), "{row}: {err:?}");
        }
    }
}
