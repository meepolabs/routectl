//! The region a Codex request names is the one of the stored login it is sent
//! with: per pool member, and from a renewed token once it is stored.

use super::*;
use routectl_testkit::jwt::openai_access_token;

/// A login like `base` whose access token names `region`.
fn login_in(base: Login, region: &str) -> Login {
    let token = openai_access_token(&serde_json::json!({ "chatgpt_data_residency": region }));
    Login {
        token: Box::leak(token.into_boxed_str()),
        ..base
    }
}

/// The bearer and the region of every request the upstream received.
async fn received_regions(rig: &Rig) -> Vec<(String, Option<String>)> {
    let received = rig
        .upstream
        .received_requests()
        .await
        .expect("recording on");
    received
        .iter()
        .map(|request| {
            let header = |name: &str| {
                let value = request.headers.get(name)?;
                Some(value.to_str().expect("ASCII").to_string())
            };
            let bearer = header("authorization").expect("a bearer");
            (bearer, header("x-openai-internal-codex-residency"))
        })
        .collect()
}

fn sent_with(login: Login, region: &str) -> (String, Option<String>) {
    (format!("Bearer {}", login.token), Some(region.to_string()))
}

fn two_member_pool(_static_ref: &str) -> String {
    format!(
        "version = {CURRENT_CONFIG_VERSION}\n[retry]\nmax_attempts = 2\n\n{}{}\
         [pools.regions]\nmembers = [\"codex-a\", \"codex-b\"]\n\
         seat_selection = \"fill-first\"\n\n\
         [models.gpt]\nprovider = \"regions\"\nupstream = \"gpt-5-codex\"\n",
        codex_provider("codex-a", "seat-a", ""),
        codex_provider("codex-b", "seat-b", ""),
    )
}

#[tokio::test]
#[serial_test::serial]
async fn each_login_of_a_pool_names_its_own_region() {
    let (a, b) = (login_in(A1, "eu"), login_in(B1, "jp"));
    let start = || Start {
        seats: vec![(SEAT_A, a, Expiry::Far), (SEAT_B, b, Expiry::Far)],
        config: two_member_pool,
        ..Start::default()
    };
    for_each_mode_from(start, |mode, rig| async move {
        // Arrange: the first login that is asked is out of quota.
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "3600"))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&rig.upstream)
            .await;

        // Act
        let outcome = dispatch(&rig.swap.load_full(), "gpt", mode).await;

        // Assert
        assert!(outcome.error.is_none(), "{mode:?}: the request is served");
        let mut sent = received_regions(&rig).await;
        sent.sort();
        let mut expected = vec![sent_with(a, "eu"), sent_with(b, "jp")];
        expected.sort();
        assert!(sent == expected, "{mode:?}: each login with its region");
    })
    .await;
}

#[tokio::test]
#[serial_test::serial]
async fn a_renewed_token_names_its_region_from_the_next_request_on() {
    let (before, renewed) = (login_in(A1, "eu"), login_in(A1, "jp"));
    let start = || {
        let mint = ScriptedRefresh::MintWithAccount(
            renewed.token.into(),
            A1.account.expect("an account").into(),
        );
        Start {
            seats: vec![
                (SEAT_A, before, Expiry::Far),
                (SEAT_B, B1, Expiry::Far),
                (SEAT_D, D1, Expiry::Far),
            ],
            refresh: Some(Arc::new(ScriptedRefreshFlow::new(mint))),
            ..Start::default()
        }
    };
    for_each_mode_from(start, |mode, rig| async move {
        // Act
        rig.send("gpt_a", mode).await;
        let renewal = rig.oauth.force_refresh("codex", Some("seat-a")).await;
        rig.send("gpt_a", mode).await;

        // Assert
        assert!(renewal.is_ok(), "{mode:?}: the login is renewed");
        let expected = [sent_with(before, "eu"), sent_with(renewed, "jp")];
        assert!(
            received_regions(&rig).await == expected,
            "{mode:?}: each request with the region of its own token"
        );
    })
    .await;
}
