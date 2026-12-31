//! What a login saved or removed during the start costs another one, whose
//! record nobody touched: no token call more, and its mark and its pause stay.

use super::*;
use routectl_auth::oauth::testing::TokenEndpoint;
use routectl_router::runtime_state::UnusableCause;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// Answers the logins and records whose refresh token came.
#[derive(Debug)]
struct Endpoint {
    answer: ScriptedRefresh,
    /// The answer for login b, where it is another one.
    answer_for_b: Option<ScriptedRefresh>,
    calls: Mutex<Vec<String>>,
    /// Holds each answer until it is closed.
    gate: Option<Arc<tokio::sync::Semaphore>>,
}

#[async_trait::async_trait]
impl TokenEndpoint for Endpoint {
    async fn answer(&self, refresh_token: &str) -> ScriptedRefresh {
        self.calls.lock().unwrap().push(refresh_token.into());
        if let Some(gate) = &self.gate {
            assert!(gate.acquire().await.is_err(), "the gate is only closed");
        }
        let answer_for_b = self.answer_for_b.as_ref();
        let answer = answer_for_b.filter(|_| refresh_token == "rt-codex#b");
        answer.unwrap_or(&self.answer).clone()
    }
}

impl Endpoint {
    fn calls_for(&self, seat: &str) -> usize {
        let calls = self.calls.lock().unwrap();
        calls
            .iter()
            .filter(|call| **call == format!("rt-{seat}"))
            .count()
    }
}

/// Login a in one pool beside login b, or in two more. An entry belongs to one
/// pool, so each pool has entries of its own. Model `direct` is on login a,
/// model `b` on a pool of login b, model `b-direct` on login b, and model `c` on
/// [`NO_ACCOUNT`], so it never loads.
fn config_text(is_a_in_three_pools: bool, is_b_in_two_pools: bool) -> String {
    let mut text = format!("version = {CURRENT_CONFIG_VERSION}\n[usage]\npoll = false\n\n");
    for (entry, seat) in [
        ("a", "a"),
        ("a-2", "a"),
        ("a-3", "a"),
        ("b", "b"),
        ("b-2", "b"),
        ("b-3", "b"),
        ("c", "c"),
    ] {
        text.push_str(&format!(
            "[providers.login-{entry}]\nformat = \"openai-responses\"\n\
             base_url = \"https://chatgpt.com/backend-api/codex\"\n\
             credential = \"oauth://codex#{seat}\"\nauth = \"bearer\"\n\n"
        ));
    }
    let shared = if is_b_in_two_pools {
        "\"login-a\", \"login-b\""
    } else {
        "\"login-a\""
    };
    let mut pools = vec![("pooled", shared), ("b", "\"login-b-2\"")];
    if is_a_in_three_pools {
        pools.extend([("second", "\"login-a-2\""), ("third", "\"login-a-3\"")]);
    }
    for (model, members) in pools {
        text.push_str(&format!(
            "[pools.of-{model}]\nmembers = [{members}]\n\n\
             [models.{model}]\nprovider = \"of-{model}\"\nupstream = \"gpt-5-codex\"\n\n"
        ));
    }
    for (model, entry) in [("direct", "a"), ("b-direct", "b-3"), ("c", "c")] {
        text.push_str(&format!(
            "[models.{model}]\nprovider = \"login-{entry}\"\nupstream = \"gpt-5-codex\"\n\n"
        ));
    }
    text
}

/// What happens once the start read is applied.
#[derive(Clone, Copy, Debug)]
enum Then {
    Nothing,
    BackgroundCheck,
    /// A request on login a.
    Request,
}

/// When the file changes to [`Row::file`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Changes {
    DuringTheStart,
    AfterTheWatchStarted,
}

#[derive(Clone, Debug)]
struct Row {
    case: &'static str,
    answer: ScriptedRefresh,
    is_a_in_three_pools: bool,
    at_open: File,
    file: File,
    changes: Changes,
    /// The refresh pause of login a ends during the start.
    is_pause_over: bool,
    then: Then,
    /// Login a's mark once the file is applied.
    mark: Option<UnusableCause>,
    /// The mark is the one the build set.
    is_mark_kept: bool,
    /// Whether login b serves.
    is_b_served: bool,
    /// The token calls for logins a, b and c.
    calls: [usize; 3],
}

const REFUSED: ScriptedRefresh = ScriptedRefresh::RefreshExpired;
const FAILS: ScriptedRefresh = ScriptedRefresh::TokenEndpoint(503);
const A_EXPIRED: Login = ("codex#a", STORED, EXPIRED);
const A_DUE: Login = ("codex#a", STORED, DUE);
const B: Login = ("codex#b", RENEWED, HOUR);
const B_DUE: Login = ("codex#b", RENEWED, DUE);
const C: Login = (NO_ACCOUNT, STORED, EXPIRED);

/// The calls for login a are those of a daemon that does not read the file when
/// its watch starts.
fn rows() -> Vec<Row> {
    let row = Row {
        case: "refused, expired",
        answer: REFUSED,
        is_a_in_three_pools: false,
        at_open: File::Holds(&[A_EXPIRED]),
        file: File::Holds(&[A_EXPIRED, B]),
        changes: Changes::DuringTheStart,
        is_pause_over: false,
        then: Then::Nothing,
        mark: Some(UnusableCause::Unreadable),
        is_mark_kept: true,
        is_b_served: true,
        calls: [1, 0, 0],
    };
    let failing = Row {
        case: "failing, expired, pause over",
        answer: FAILS,
        is_pause_over: true,
        ..row.clone()
    };
    let failing_due = Row {
        case: "failing, due, pause over",
        at_open: File::Holds(&[A_DUE]),
        file: File::Holds(&[A_DUE, B]),
        mark: None,
        ..failing.clone()
    };
    vec![
        row.clone(),
        Row {
            case: "refused, due",
            at_open: File::Holds(&[A_DUE]),
            file: File::Holds(&[A_DUE, B]),
            ..row.clone()
        },
        Row {
            case: "refused, then a background check",
            then: Then::BackgroundCheck,
            calls: [2, 0, 0],
            ..row.clone()
        },
        Row {
            case: "refused, login b saved after the watch started",
            changes: Changes::AfterTheWatchStarted,
            calls: [2, 0, 0],
            ..row.clone()
        },
        failing.clone(),
        failing_due.clone(),
        Row {
            case: "failing, due, pause over, then a request",
            then: Then::Request,
            calls: [2, 0, 0],
            ..failing_due.clone()
        },
        Row {
            case: "failing, expired, pause running, then a request",
            is_pause_over: false,
            then: Then::Request,
            ..failing
        },
        Row {
            case: "refused, in three pools",
            is_a_in_three_pools: true,
            calls: [3, 0, 0],
            ..row.clone()
        },
        Row {
            case: "failing, due, pause over, in three pools",
            is_a_in_three_pools: true,
            ..failing_due.clone()
        },
        Row {
            case: "refused, login b removed",
            at_open: File::Holds(&[A_EXPIRED, B]),
            file: File::Holds(&[A_EXPIRED]),
            is_b_served: false,
            ..row.clone()
        },
        Row {
            case: "failing, due, pause over, login b removed",
            at_open: File::Holds(&[A_DUE, B]),
            file: File::Holds(&[A_DUE]),
            is_b_served: false,
            ..failing_due.clone()
        },
        Row {
            case: "failing, due, pause over, login b saved with a token that is due",
            file: File::Holds(&[A_DUE, B_DUE]),
            calls: [1, 1, 0],
            ..failing_due
        },
        Row {
            case: "refused, logged out beside the login that is saved",
            file: File::Holds(&[B]),
            mark: Some(UnusableCause::NotLoggedIn),
            is_mark_kept: false,
            ..row.clone()
        },
        Row {
            case: "refused, only its session id changed",
            at_open: File::Holds(&[A_EXPIRED, B]),
            file: File::HoldsWithLocal(&[A_EXPIRED, B], "session_id"),
            ..row.clone()
        },
        Row {
            case: "refused, only its project id changed",
            at_open: File::Holds(&[A_EXPIRED, B]),
            file: File::HoldsWithLocal(&[A_EXPIRED, B], "cloud_project_id"),
            ..row.clone()
        },
        Row {
            case: "refused, its project id changed beside login b that is saved",
            file: File::HoldsWithLocal(&[A_EXPIRED, B], "cloud_project_id"),
            ..row.clone()
        },
        Row {
            case: "refused, beside a model that did not load",
            at_open: File::Holds(&[A_EXPIRED, C]),
            file: File::Holds(&[A_EXPIRED, B, C]),
            ..row
        },
    ]
}

/// Login a's mark, and whether it was set before `at`.
fn mark_of_a(daemon: &Daemon, at: Instant) -> (Option<UnusableCause>, bool) {
    let now = Instant::now();
    let targets = daemon.router.load().status_targets(now);
    let login_a = targets
        .into_iter()
        .find(|t| t.state_key == "pooled#login-a");
    let mark = login_a
        .expect("login a in the first pool")
        .gate
        .credential_unusable;
    let is_old = mark.is_none_or(|mark| mark.since_elapsed >= now.duration_since(at));
    (mark.map(|mark| mark.cause), is_old)
}

/// Whether model `b` is served, once the changed file is applied.
async fn is_b_served(daemon: &Daemon, expected: bool) -> bool {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let is_served = daemon.send("b", false).await == Answer::Served;
        if is_served == expected || tokio::time::Instant::now() >= deadline {
            return is_served;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn a_login_nobody_touched_makes_no_token_call_for_another_one_changed_during_the_start() {
    let mut mismatches = Vec::new();
    for row in rows() {
        // Arrange
        let dir = tempfile::tempdir().expect("tempdir");
        let creds = dir.path().join("credentials.json");
        let now = unix_now();
        row.at_open.put(&creds, now);
        let endpoint = Arc::new(Endpoint {
            answer: row.answer.clone(),
            answer_for_b: None,
            calls: Mutex::default(),
            gate: None,
        });
        let flow = Arc::new(ScriptedRefreshFlow::answered_by(endpoint.clone()));
        let store = OAuthStore::open_with_scripted_refresh_for_tests(&creds, flow.clone())
            .await
            .expect("open the store");
        let clock = store.clone();
        let built_at = Arc::new(OnceLock::new());
        let (file, changes, is_pause_over) = (row.file, row.changes, row.is_pause_over);
        let before_watch = {
            let (built_at, creds) = (built_at.clone(), creds.clone());
            move |_| {
                built_at.set(Instant::now()).expect("runs once");
                if is_pause_over {
                    clock.set_cooldown_clock_for_tests(unix_now() + PAUSE_OVER_SECS);
                }
                if changes == Changes::DuringTheStart {
                    file.put(&creds, now);
                }
            }
        };
        let text = config_text(row.is_a_in_three_pools, true);

        // Act
        let daemon = Daemon::start_on(&text, dir, store, flow, before_watch).await;
        if changes == Changes::AfterTheWatchStarted {
            await_reload(&daemon.store).await;
            file.put(&creds, now);
        }
        let is_b_served = is_b_served(&daemon, row.is_b_served).await;
        let mark = mark_of_a(&daemon, *built_at.get().expect("the gate ran"));
        match row.then {
            Then::Nothing => {}
            Then::BackgroundCheck => daemon.sweep(1).await,
            Then::Request => {
                daemon.send("direct", false).await;
            }
        }
        // Stopping waits for the reload task, so all its calls are made.
        daemon.stop().await;

        // Assert
        let expected = (row.is_b_served, (row.mark, row.is_mark_kept), row.calls);
        let calls = ["codex#a", "codex#b", NO_ACCOUNT].map(|seat| endpoint.calls_for(seat));
        if (is_b_served, mark, calls) != expected {
            mismatches.push(format!(
                "{}: {:?}, expected {expected:?}",
                row.case,
                (is_b_served, mark, calls)
            ));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

/// A login that changed is read again wherever it is used.
#[tokio::test]
async fn a_login_saved_during_the_start_comes_back_in_every_pool_and_entry_that_names_it() {
    // Arrange
    let at_open = File::Holds(&[A_EXPIRED]);
    let daemon = start(&config_text(true, true), at_open, REFUSED, Some(SAVED)).await;

    for model in ["pooled", "second", "third", "direct"] {
        // Act
        let answer = daemon.settled_answer(model, false).await;

        // Assert
        assert_eq!(answer, Answer::Served, "{model}");
    }
    assert!(daemon.only_the_renewed_token_was_sent().await);
    daemon.stop().await;
}

const PARALLEL: usize = 8;

/// Put request `n` of `batch` on the wire, without waiting for the daemon to
/// accept the connection.
fn put_request(address: SocketAddr, batch: &str, n: usize) -> std::net::TcpStream {
    use std::io::Write as _;

    let model = ["b", "b-direct"][n % 2];
    let body = json!({"model": model, "max_tokens": 16,
                      "messages": [{"role": "user", "content": batch}]})
    .to_string();
    let mut stream = std::net::TcpStream::connect(address).expect("connect");
    write!(
        stream,
        "POST /v1/messages HTTP/1.1\r\nhost: {address}\r\nconnection: close\r\n\
         content-type: application/json\r\nanthropic-version: 2023-06-01\r\n\
         content-length: {}\r\n\r\n{body}",
        body.len()
    )
    .expect("send the request");
    stream
}

async fn answer_on(stream: std::net::TcpStream) -> Answer {
    use tokio::io::AsyncReadExt as _;

    stream.set_nonblocking(true).expect("nonblocking");
    let mut stream = tokio::net::TcpStream::from_std(stream).expect("a tokio stream");
    let mut reply = Vec::new();
    let read = tokio::time::timeout(WAIT, stream.read_to_end(&mut reply)).await;
    read.expect("the daemon answers").expect("a reply");
    let reply = String::from_utf8_lossy(&reply);
    let status = reply.split(' ').nth(1).and_then(|code| code.parse().ok());
    match status.expect("a status line") {
        200 if reply.contains("served") => Answer::Served,
        status => Answer::Refused(status),
    }
}

/// The bearers the upstream got for the requests of `batch`.
async fn bearers_of(daemon: &Daemon, batch: &str) -> Vec<String> {
    let received = daemon.upstream.received_requests().await;
    let is_of_batch = |body: &[u8]| String::from_utf8_lossy(body).contains(batch);
    received
        .expect("recording on")
        .iter()
        .filter(|request| is_of_batch(&request.body))
        .map(|request| {
            let bearer = request.headers.get("authorization").expect("a bearer");
            bearer.to_str().expect("ASCII").replace("Bearer ", "")
        })
        .collect()
}

const OLD: &str = "tok-synthetic-old";
const B_OLD: File = File::Holds(&[("codex#b", OLD, HOUR)]);
const B_SAVED: Login = ("codex#b", STORED, DUE);

/// A start during which login b is saved with a token that is due.
#[derive(Clone, Debug)]
struct ParallelRow {
    case: &'static str,
    at_open: File,
    file: File,
    is_b_in_two_pools: bool,
    answer: ScriptedRefresh,
    /// The token login b serves with once the call has ended, if any.
    token: Option<&'static str>,
    /// Whether the start read has the router built again.
    is_rebuilt: bool,
}

impl ParallelRow {
    /// Refused for good, in two pools that are both built again.
    fn is_refused_in_two_built_pools(&self) -> bool {
        self.is_rebuilt && self.is_b_in_two_pools && self.token.is_none()
    }
}

fn parallel_rows() -> Vec<ParallelRow> {
    let shapes = [
        ("new", File::Holds(&[]), File::Holds(&[B_SAVED]), true),
        ("replaced", B_OLD, File::Holds(&[B_SAVED]), false),
        (
            "replaced beside a new one",
            B_OLD,
            File::Holds(&[B_SAVED, ("codex#a", OLD, HOUR)]),
            true,
        ),
    ];
    let answers = [
        (renews(), Some(RENEWED)),
        (FAILS, Some(STORED)),
        (REFUSED, None),
    ];
    let mut rows = Vec::new();
    for (case, at_open, file, is_rebuilt) in shapes {
        for is_b_in_two_pools in [false, true] {
            for (answer, token) in answers.clone() {
                rows.push(ParallelRow {
                    case,
                    at_open,
                    file,
                    is_b_in_two_pools,
                    answer,
                    token,
                    is_rebuilt,
                });
            }
        }
    }
    rows
}

/// The bearers the upstream got for [`PARALLEL`] requests on login b in each
/// batch, and the token calls for it.
struct ParallelRun {
    /// In the listener's queue before the start read.
    queued: Vec<String>,
    /// Sent once the token endpoint was asked, so after the read.
    during: Vec<String>,
    /// Sent once the call had ended and login b's models were loaded.
    later: Vec<String>,
    calls: usize,
}

async fn run_parallel(row: &ParallelRow) -> ParallelRun {
    let dir = tempfile::tempdir().expect("tempdir");
    let creds = dir.path().join("credentials.json");
    let now = unix_now();
    row.at_open.put(&creds, now);
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let endpoint = Arc::new(Endpoint {
        answer: row.answer.clone(),
        answer_for_b: None,
        calls: Mutex::default(),
        gate: Some(gate.clone()),
    });
    let flow = Arc::new(ScriptedRefreshFlow::answered_by(endpoint.clone()));
    let store = OAuthStore::open_with_scripted_refresh_for_tests(&creds, flow.clone())
        .await
        .expect("open the store");
    let (queue, queued) = std::sync::mpsc::channel();
    let file = row.file;
    let before_watch = move |address| {
        file.put(&creds, now);
        for n in 0..PARALLEL {
            let request = put_request(address, "queued", n);
            queue.send(request).expect("the test waits");
        }
    };
    let text = config_text(false, row.is_b_in_two_pools);
    let daemon = Daemon::start_on(&text, dir, store, flow, before_watch).await;
    let address = daemon.base_url.trim_start_matches("http://");
    let address: SocketAddr = address.parse().expect("an address");
    let batch = |name: &'static str| -> Vec<_> {
        (0..PARALLEL)
            .map(|n| put_request(address, name, n))
            .collect()
    };

    let queued: Vec<_> = queued.try_iter().collect();
    let deadline = tokio::time::Instant::now() + WAIT;
    while endpoint.calls_for("codex#b") == 0 {
        assert!(tokio::time::Instant::now() < deadline, "no token call");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let during = batch("during");
    // Lets more of them reach the held call. The outcome holds however many do.
    tokio::time::sleep(Duration::from_millis(100)).await;
    gate.close();
    let answers = futures::future::join_all(queued.into_iter().chain(during).map(answer_on));
    answers.await;
    while daemon.send("b-direct", false).await == Answer::Refused(404) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "b-direct never loaded"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    futures::future::join_all(batch("later").into_iter().map(answer_on)).await;
    let (queued, during, later) = (
        bearers_of(&daemon, "queued").await,
        bearers_of(&daemon, "during").await,
        bearers_of(&daemon, "later").await,
    );
    // Stopping waits for the reload task, so all its calls are made.
    daemon.stop().await;
    ParallelRun {
        queued,
        during,
        later,
        calls: endpoint.calls_for("codex#b"),
    }
}

/// Run `rows` and check that login b costs `calls` in each. The token call is
/// held, not the read, so a queued request may come before the read or after it.
async fn assert_parallel_starts(rows: Vec<ParallelRow>, calls: usize) {
    assert!(!rows.is_empty(), "no row");
    let mut mismatches = Vec::new();
    for row in rows {
        let run = run_parallel(&row).await;

        let all: Vec<&str> = row.token.into_iter().cycle().take(PARALLEL).collect();
        let is_new_token = |bearer: &String| Some(bearer.as_str()) == row.token;
        // Until a login that was not stored before is built, its models refuse,
        // so these requests do not all reach the upstream.
        let is_during_right = if matches!(row.at_open, File::Holds([_])) {
            run.during == all
        } else {
            run.during.iter().all(is_new_token)
        };
        let is_queued_right = run.queued.iter().all(|b| b == OLD || is_new_token(b));
        let is_right = [is_queued_right, is_during_right, run.later == all];
        if (is_right, run.calls) != ([true; 3], calls) {
            mismatches.push(format!(
                "{}: {is_right:?}, {} calls: {row:?}",
                row.case, run.calls
            ));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[tokio::test]
async fn the_start_read_and_the_requests_beside_it_share_the_token_call_of_a_login_that_is_due() {
    let mut rows = parallel_rows();
    rows.retain(|row| !row.is_refused_in_two_built_pools());

    assert_parallel_starts(rows, 1).await;
}

/// A router build asks for a login once per pool, and a final refusal starts no
/// pause, so the second pool asks again. The requests add no call.
#[tokio::test]
async fn a_due_login_refused_for_good_during_the_start_costs_one_token_call_per_pool() {
    let mut rows = parallel_rows();
    rows.retain(ParallelRow::is_refused_in_two_built_pools);

    assert_parallel_starts(rows, 2).await;
}

/// The start read has login b renewed. Its save is a file event, which finds
/// what routectl itself wrote, so login a, which is due and fails, keeps its
/// pause: also when the file was repaired during the start, because the start
/// read met the repair.
#[tokio::test]
async fn a_login_renewed_during_the_start_leaves_the_pause_of_another_one_that_fails() {
    let rows = [
        ("login b saved", File::Holds(&[A_DUE])),
        ("file repaired", File::Damaged),
    ];
    for (case, at_open) in rows {
        // Arrange
        let dir = tempfile::tempdir().expect("tempdir");
        let creds = dir.path().join("credentials.json");
        let now = unix_now();
        at_open.put(&creds, now);
        let endpoint = Arc::new(Endpoint {
            answer: FAILS,
            answer_for_b: Some(renews()),
            calls: Mutex::default(),
            gate: None,
        });
        let flow = Arc::new(ScriptedRefreshFlow::answered_by(endpoint.clone()));
        let store =
            OAuthStore::open_or_degraded_with_scripted_refresh_for_tests(&creds, flow.clone())
                .await
                .expect("open the store");
        let before_watch = move |_| File::Holds(&[A_DUE, B_DUE]).put(&creds, now);
        let text = config_text(false, true);

        // Act
        let daemon = Daemon::start_on(&text, dir, store, flow, before_watch).await;
        // The start read, then the reload that the save asks for.
        let deadline = tokio::time::Instant::now() + WAIT;
        while daemon.store.reload_generation() < 2 {
            assert!(tokio::time::Instant::now() < deadline, "{case}: no reload");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let after_the_start = endpoint.calls_for("codex#a");
        let answers = [
            daemon.send("pooled", false).await,
            daemon.send("direct", false).await,
        ];
        let after_requests = endpoint.calls_for("codex#a");
        daemon.sweep(1).await;
        let after_a_check = endpoint.calls_for("codex#a");
        daemon.stop().await;

        // Assert
        assert_eq!(answers, [Answer::Served; 2], "{case}");
        let calls = [after_the_start, after_requests, after_a_check];
        assert_eq!(calls, [1, 1, 2], "{case}");
        assert_eq!(endpoint.calls_for("codex#b"), 1, "{case}");
    }
}

#[cfg(unix)]
#[path = "offline_start_own_save_tests.rs"]
mod own_save;

#[path = "offline_start_unsaved_login_tests.rs"]
mod unsaved_login;

#[path = "offline_start_same_calls_tests.rs"]
mod same_calls;
