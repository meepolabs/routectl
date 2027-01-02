//! A login that the read at the start of the watch finds costs no more token
//! calls than one the daemon found when it opened the file.

use super::*;

const BOTH_DUE: &[Login] = &[A_DUE, B_DUE];
const LOGINS: [&str; 2] = ["codex#a", "codex#b"];

/// The models that one login alone can answer, in the order of [`LOGINS`].
const MODELS: [&[&str]; 2] = [&["second", "third", "direct"], &["b", "b-direct"]];

/// The file when the daemon opens it. Before the watch starts it holds both
/// logins.
fn files_at_open() -> Vec<(&'static str, File)> {
    vec![
        ("damaged", File::Damaged),
        #[cfg(unix)]
        ("readable by others", File::Open(BOTH_DUE)),
        ("without the logins", File::Holds(&[])),
    ]
}

/// What the token endpoint answers logins a and b.
fn outcomes() -> [(&'static str, [ScriptedRefresh; 2]); 5] {
    [
        ("both renewed", [renews(), renews()]),
        ("both fail", [FAILS, FAILS]),
        ("both refused", [REFUSED, REFUSED]),
        ("a renewed, b fails", [renews(), FAILS]),
        ("a fails, b renewed", [FAILS, renews()]),
    ]
}

/// The calls for one due login that is in the file from the start: each of its
/// `pools` asks at the build, and after a final refusal, which starts no pause,
/// the next pool asks again.
fn calls_found_at_open(answer: &ScriptedRefresh, pools: usize) -> [usize; 3] {
    match answer {
        answer if *answer == REFUSED => [pools, pools, pools + 1],
        answer if *answer == FAILS => [1, 1, 2],
        _ => [1, 1, 1],
    }
}

/// What one login did, up to each step.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Seen {
    /// Token calls after the start, after requests and after a background check.
    calls: [usize; 3],
    /// The answers of its models to those requests.
    answers: Vec<Answer>,
}

/// Start over `at_open`, with both logins in the file before the watch starts.
/// Login a is in three pools, login b in two.
async fn run(at_open: File, answers: &[ScriptedRefresh; 2]) -> [Seen; 2] {
    let dir = tempfile::tempdir().expect("tempdir");
    let creds = dir.path().join("credentials.json");
    let now = unix_now();
    at_open.put(&creds, now);
    let [answer, answer_for_b] = answers.clone();
    let endpoint = Arc::new(Endpoint {
        answer,
        answer_for_b: Some(answer_for_b),
        calls: Mutex::default(),
        gate: None,
    });
    let flow = Arc::new(ScriptedRefreshFlow::answered_by(endpoint.clone()));
    let store = OAuthStore::open_or_degraded_with_scripted_refresh_for_tests(&creds, flow.clone())
        .await
        .expect("open the store");
    let is_found_at_open = store.credential_keys().await.len() == LOGINS.len();
    let before_watch = move |_| File::Holds(BOTH_DUE).put(&creds, now);
    let text = config_text(true, true);
    let daemon = if is_found_at_open {
        Daemon::start_on(&text, dir, store, flow, |_| {}).await
    } else {
        Daemon::start_on(&text, dir, store, flow, before_watch).await
    };

    // A renewal after the watch has started is saved, which is a file event.
    let is_saved_later = !is_found_at_open && answers.contains(&renews());
    await_reloads(&daemon.store, 1 + u64::from(is_saved_later)).await;
    let deadline = tokio::time::Instant::now() + WAIT;
    // Model `c` alone never loads.
    while daemon.router.load().load_failures().len() != 1 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "models never loaded"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let is_renewed = answers.each_ref().map(|answer| *answer == renews());
    // A call with a renewed refresh token does not say whose it is, so it counts
    // for each login that was renewed.
    let calls = || {
        let all = endpoint.calls.lock().unwrap().len();
        let first = LOGINS.map(|login| endpoint.calls_for(login));
        let with_a_renewed_token = all - first.iter().sum::<usize>();
        std::array::from_fn::<_, 2, _>(|login| {
            first[login] + usize::from(is_renewed[login]) * with_a_renewed_token
        })
    };
    let after_the_start = calls();
    let mut answers = [Vec::new(), Vec::new()];
    for (answers, models) in answers.iter_mut().zip(MODELS) {
        for model in models {
            answers.push(daemon.send(model, false).await);
        }
    }
    let after_requests = calls();
    daemon.sweep(1).await;
    // Stopping waits for the reload task, so all its calls are made.
    daemon.stop().await;
    let after_a_check = calls();

    let mut answers = answers.into_iter();
    std::array::from_fn(|login| Seen {
        calls: [after_the_start, after_requests, after_a_check].map(|calls| calls[login]),
        answers: answers.next().expect("one per login"),
    })
}

#[tokio::test]
async fn a_login_found_by_the_start_read_costs_no_more_token_calls_than_one_found_at_the_open() {
    let mut mismatches = Vec::new();
    for (outcome, answers) in outcomes() {
        // Arrange
        let found_at_open = run(File::Holds(BOTH_DUE), &answers).await;
        for ((seen, answer), pools) in found_at_open.iter().zip(&answers).zip([3, 2]) {
            let expected = calls_found_at_open(answer, pools);
            if seen.calls != expected {
                mismatches.push(format!(
                    "{outcome}, good from the start, in {pools} pools: {seen:?}, not {expected:?}"
                ));
            }
        }

        for (at_open, file) in files_at_open() {
            // Act
            let found_later = run(file, &answers).await;

            // Assert
            for (login, answer) in answers.iter().enumerate() {
                let (expected, seen) = (&found_at_open[login], &found_later[login]);
                let is_served = |answer: &Answer| *answer == Answer::Served;
                let is_right = seen.answers == expected.answers
                    && seen
                        .answers
                        .iter()
                        .all(|a| is_served(a) != (*answer == REFUSED))
                    && [seen, expected].iter().all(|seen| seen.calls[0] > 0)
                    && seen
                        .calls
                        .iter()
                        .zip(expected.calls)
                        .all(|(n, most)| *n <= most);
                if !is_right {
                    mismatches.push(format!(
                        "{outcome}, {at_open}, {}: {seen:?}, found at the open: {expected:?}",
                        LOGINS[login]
                    ));
                }
            }
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

/// Renews every login. Where a refresh token works once, a spent one is refused.
#[derive(Debug)]
struct Renews {
    works_once: bool,
    spent: Mutex<Vec<String>>,
}

impl Renews {
    fn call_count(&self) -> usize {
        self.spent.lock().unwrap().len()
    }
}

#[async_trait::async_trait]
impl TokenEndpoint for Renews {
    async fn answer(&self, refresh_token: &str) -> ScriptedRefresh {
        let mut spent = self.spent.lock().unwrap();
        let is_spent = spent.iter().any(|token| token == refresh_token);
        spent.push(refresh_token.into());
        if self.works_once && is_spent {
            REFUSED
        } else {
            renews()
        }
    }
}

/// The start renews login a and saves it. Then the older file, with the spent
/// refresh token, is put back.
async fn run_put_back(changes: Changes, works_once: bool) -> Seen {
    let older = File::Holds(&[A_DUE]);
    let dir = tempfile::tempdir().expect("tempdir");
    let creds = dir.path().join("credentials.json");
    let now = unix_now();
    older.put(&creds, now);
    let endpoint = Arc::new(Renews {
        works_once,
        spent: Mutex::default(),
    });
    let flow = Arc::new(ScriptedRefreshFlow::answered_by(endpoint.clone()));
    let store = OAuthStore::open_with_scripted_refresh_for_tests(&creds, flow.clone())
        .await
        .expect("open the store");
    let before_watch = {
        let creds = creds.clone();
        move |_| {
            let saved = std::fs::read_to_string(&creds).expect("read");
            assert!(saved.contains(RENEWED), "premise: renewed and saved");
            if changes == Changes::DuringTheStart {
                older.put(&creds, now);
            }
        }
    };
    let text = Layout::PoolAndDirect.config_text();
    let daemon = Daemon::start_on(&text, dir, store, flow, before_watch).await;
    await_reloads(&daemon.store, 1).await;
    if changes == Changes::AfterTheWatchStarted {
        older.put(&creds, now);
        await_reloads(&daemon.store, 2).await;
    }

    let after_the_start = endpoint.call_count();
    let answers = vec![
        daemon.send("pooled", false).await,
        daemon.send("direct", false).await,
    ];
    let after_requests = endpoint.call_count();
    daemon.sweep(1).await;
    // Stopping waits for the reload task, so all its calls are made.
    daemon.stop().await;
    Seen {
        calls: [after_the_start, after_requests, endpoint.call_count()],
        answers,
    }
}

#[tokio::test]
async fn an_older_login_file_put_back_during_the_start_is_treated_like_one_put_back_later() {
    for works_once in [false, true] {
        // Act
        let during = run_put_back(Changes::DuringTheStart, works_once).await;
        let later = run_put_back(Changes::AfterTheWatchStarted, works_once).await;

        // Assert
        let case = format!("works once: {works_once}");
        assert_eq!(during, later, "{case}");
        let is_asked_again = later.calls[1] > later.calls[0];
        assert!(
            is_asked_again,
            "{case}: the older login is in use, {later:?}"
        );
        let is_served = later.answers.iter().all(|a| *a == Answer::Served);
        assert_eq!(is_served, !works_once, "{case}: {later:?}");
    }
}
