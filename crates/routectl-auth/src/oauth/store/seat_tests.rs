use crate::oauth::store::PeekedAccessToken;
use crate::oauth::store::scripted::{ScriptedRefresh, ScriptedRefreshFlow};
use crate::oauth::store::test_support::*;
use crate::oauth::token_scope::per_request;
use crate::oauth::types::SecretToken;
use crate::{StoredLogin, UnreadableLogins};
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

/// Both project id updates through the trait, each with its error.
async fn failed_project_id_updates(
    store: &OAuthStore,
    login: &SecretRef,
) -> [routectl_core::Error; 2] {
    let set = SecretStore::set_cloud_project_id(store, login, "projects/p").await;
    let cleared = SecretStore::clear_cloud_project_id_if_matches(store, login, "projects/p").await;
    [
        set.expect_err("nothing was stored"),
        cleared.expect_err("nothing was cleared"),
    ]
}

#[tokio::test]
async fn a_project_id_update_that_the_file_fails_names_no_path() {
    type Spoil = fn(&std::path::Path);
    let rows: [(&str, Spoil); 3] = [
        ("damaged", |path| write_creds_0600(path, b"{ not json")),
        ("other version", |path| {
            write_creds_0600(path, br#"{"schema_version":999,"providers":{}}"#);
        }),
        ("not a file", |path| {
            std::fs::remove_file(path).unwrap();
            std::fs::create_dir(path).unwrap();
        }),
    ];
    for (row, spoil) in rows {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().file_name().unwrap().to_str().unwrap();
        let path = dir.path().join("credentials.json");
        let store = OAuthStore::open(&path).await.unwrap();
        let record = rec_at(unix_now() + 3600);
        store.write_record("anthropic", record).await.unwrap();
        spoil(&path);
        let in_full = OAuthStore::set_cloud_project_id(&store, "anthropic", "projects/p").await;
        let in_full = in_full.unwrap_err().to_string();
        assert!(in_full.contains(folder), "{row}: control: {in_full}");

        // Act
        let failed = failed_project_id_updates(&store, &oauth_ref("anthropic", None)).await;

        // Assert
        for err in failed {
            assert!(
                matches!(&err, routectl_core::Error::StoredLogin(text)
                    if text == "the stored Cloud Code project id could not be updated"),
                "{row}: {err:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_project_id_update_keeps_the_text_of_a_failure_that_names_no_path() {
    // Arrange
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("credentials.json");
    let store = OAuthStore::open(&path).await.unwrap();
    let record = rec_at(unix_now() + 3600);
    store.write_record("anthropic", record).await.unwrap();
    store.set_lock_wait_for_tests(std::time::Duration::from_millis(1));
    let lock = std::fs::File::options()
        .write(true)
        .open(path.with_file_name("credentials.json.lock"))
        .unwrap();
    lock.lock().unwrap();

    // Act
    let locked = failed_project_id_updates(&store, &oauth_ref("anthropic", None)).await;
    drop(lock);
    store.logout("anthropic").await.unwrap();
    let login = oauth_ref("anthropic", None);
    let missing = SecretStore::set_cloud_project_id(&store, &login, "projects/p").await;

    // Assert
    for err in locked {
        assert!(err.to_string().contains("is locked by another"), "{err}");
    }
    let missing = missing.unwrap_err().to_string();
    assert!(missing.contains("routectl login anthropic"), "{missing}");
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
            "refresh token stored, newer record in the file",
            rec_at(unix_now() + 3600),
            Some(rec_named("tok-new", unix_now() + 3600)),
            (Renewed, 0, "tok-new"),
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
    let seat = anthropic_ref();
    let both_out = tokio::sync::Barrier::new(2);
    let request = || {
        per_request(async {
            store.get(&seat).await.unwrap();
            both_out.wait().await;
            store.on_credential_rejected(&seat).await.unwrap()
        })
    };
    let recoveries = <[AuthRecovery; 2]>::from(tokio::join!(request(), request()));
    let sibling = store.peek_access_token("anthropic#seat-b").await;
    let reported = store.reload_from_disk().await.unwrap();
    let reported_again = store.reload_from_disk().await.unwrap();
    let after_the_reload = store
        .on_credential_rejected(&anthropic_ref())
        .await
        .unwrap();

    // Assert
    assert_eq!(recoveries, [AuthRecovery::Renewed; 2]);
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
        let seat = anthropic_ref();
        let both_out = tokio::sync::Barrier::new(3);
        let request = || {
            per_request(async {
                store.get(&seat).await.unwrap();
                both_out.wait().await;
                store.on_credential_rejected(&seat).await
            })
        };
        let (first, second, ()) = tokio::join!(biased; request(), request(), async {
            let queue = both_read_the_old_record.then(|| store.inner.file.try_write().unwrap());
            both_out.wait().await;
            tokio::task::yield_now().await;
            drop(queue);
        });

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
    write_creds_0600(&broken_path, b"{");
    let broken = OAuthStore::open_or_degraded(&broken_path).await.unwrap();
    let rows = [
        (&store, "oauth://codex", StoredLogin::Present),
        (&store, "oauth://codex#other", StoredLogin::Missing),
        (
            &broken,
            "oauth://codex",
            StoredLogin::Unreadable(UnreadableLogins::Damaged),
        ),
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
            seed.write_record("anthropic", rec_at(unix_now() + 5))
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
