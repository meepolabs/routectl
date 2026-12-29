//! Every reply routectl could not accept is counted once, in the row of the
//! format that sent it, whatever the request then ended in: through the
//! running daemon, the router and the real providers, whole and streamed.
//!
//! One request reaches the list in one step, so once a row of it is there,
//! everything it is listed for is.

use std::collections::BTreeMap;
use std::sync::Arc;

use parking_lot::Mutex;
use routectl_router::{CURRENT_CONFIG_VERSION, ResolvedModel, Router, parse_config};
use serde_json::{Value, json};

use super::malformed_success_reply_daemon_tests::Lane;
use super::observation_reconcile_daemon_tests::{Daemon, usage_dir};
use super::problems::ProblemStore;
use super::problems_reply_secrets_tests::{frame, frame_of};
use super::problems_rig_tests::{
    ALIAS, Answer, CUSTOM, Client, Rig, Target, Upstream, Wire, chat_chunk, events, head, listed,
};
use super::problems_secrets_tests::listed_now;

const CHAT: &str = "openai-compat";
const MESSAGES: &str = "anthropic-api";

/// Each format and how many of its replies are listed as unreadable.
type Refused = &'static [(&'static str, u64)];

/// `(kind, provider format, count)` of every problem, by format.
fn problems(panel: &Value) -> Vec<(String, String, u64)> {
    let rows = panel["data"]["problems"].as_array().expect("rows");
    let mut problems: Vec<_> = rows
        .iter()
        .map(|row| {
            let text = |key: &str| row[key].as_str().unwrap_or("-").to_owned();
            let count = row["count"].as_u64().expect("a count");
            (text("kind"), text("provider_format"), count)
        })
        .collect();
    problems.sort();
    problems
}

fn unreadable(rows: &[(&str, u64)]) -> Vec<(String, String, u64)> {
    let row = |(format, count): &(&str, u64)| ("reply_unreadable".into(), (*format).into(), *count);
    rows.iter().map(row).collect()
}

const fn chat(answer: Answer) -> Target {
    Target::new(Wire::Chat, answer)
}

const fn messages(answer: Answer) -> Target {
    Target::new(Wire::Messages, answer)
}

fn down() -> Answer {
    Answer::Status(503, "{}".into())
}

fn exactly(bytes: Vec<u8>) -> Answer {
    Answer::Shared(Arc::new(Mutex::new(bytes)))
}

fn answer_of(kind: &str, body: &[u8]) -> Vec<u8> {
    [head(200, kind, Some(body.len())).as_bytes(), body].concat()
}

/// A Chat turn the Messages provider refuses to build a request from.
fn unbuildable_by_messages() -> Value {
    let mut body = Client::Chat.body(false);
    body["messages"] = json!([
        {"role": "user", "content": "q"},
        {"role": "assistant", "content": null, "reasoning": "a", "reasoning_content": "b",
         "tool_calls": [{"id": "c1", "type": "custom",
                         "custom": {"name": "apply", "input": "x"}}]},
        {"role": "tool", "tool_call_id": "c1", "content": "r"},
    ]);
    body
}

struct Case {
    name: &'static str,
    targets: Vec<Target>,
    calls: &'static [usize],
    refused: Refused,
}

const fn case(
    name: &'static str,
    targets: Vec<Target>,
    calls: &'static [usize],
    refused: Refused,
) -> Case {
    Case {
        name,
        targets,
        calls,
        refused,
    }
}

/// Send `body` through the targets of `case`; what is wrong with the list
/// after it, if anything. The body loses something on every target, so it is
/// listed whatever happens.
async fn wrongly_listed(
    case: Case,
    client: Client,
    mut body: Value,
    streamed: bool,
) -> Option<String> {
    body["stream"] = json!(streamed);
    let name = format!("{} streamed={streamed}", case.name);
    let rig = Rig::start(&case.targets).await;

    rig.send(client, "r", &body).await;

    listed_now(&rig, &name).await;
    assert_eq!(rig.calls(), case.calls, "{name}: premise: the calls made");
    let panel = rig.panel().await;
    let text = panel.to_string();
    for upstream in &rig.upstreams {
        let address = upstream.base.trim_start_matches("http://");
        assert!(!text.contains(address), "{name}: {text}");
    }
    assert!(!text.contains(CUSTOM), "{name}: {text}");
    let seen = problems(&panel);
    (seen != unreadable(case.refused)).then(|| format!("{name}: {seen:?}"))
}

#[tokio::test]
async fn a_refused_reply_counts_once_in_the_row_of_its_format_when_another_target_answers() {
    let mut wrong = Vec::new();
    use Answer::{Healthy, UnreadableFirst};
    for streamed in [false, true] {
        let cases = [
            case(
                "one",
                vec![chat(UnreadableFirst), messages(Healthy)],
                &[1, 1],
                &[(CHAT, 1)],
            ),
            case(
                "two of one format",
                vec![
                    chat(UnreadableFirst),
                    chat(UnreadableFirst),
                    messages(Healthy),
                ],
                &[1, 1, 1],
                &[(CHAT, 2)],
            ),
            case(
                "two of two formats",
                vec![
                    chat(UnreadableFirst),
                    messages(UnreadableFirst),
                    chat(Healthy),
                ],
                &[1, 1, 1],
                &[(MESSAGES, 1), (CHAT, 1)],
            ),
        ];
        for case in cases {
            let client = Client::Responses;
            let body = client.lossy_body(streamed);
            wrong.extend(wrongly_listed(case, client, body, streamed).await);
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn a_refused_reply_counts_once_when_the_request_fails() {
    let mut wrong = Vec::new();
    use Answer::{ResetFirst, UnreadableFirst};
    for streamed in [false, true] {
        let cases = [
            case(
                "no other target",
                vec![chat(UnreadableFirst)],
                &[1],
                &[(CHAT, 1)],
            ),
            case(
                "every target refused",
                vec![chat(UnreadableFirst), messages(UnreadableFirst)],
                &[1, 1],
                &[(MESSAGES, 1), (CHAT, 1)],
            ),
            case(
                "then a 503",
                vec![chat(UnreadableFirst), messages(down())],
                &[1, 1],
                &[(CHAT, 1)],
            ),
            case(
                "then an outage",
                vec![chat(UnreadableFirst), messages(ResetFirst)],
                &[1, 1],
                &[(CHAT, 1)],
            ),
            case(
                "after a 503",
                vec![chat(down()), messages(UnreadableFirst)],
                &[1, 1],
                &[(MESSAGES, 1)],
            ),
        ];
        for case in cases {
            let client = Client::Responses;
            let body = client.lossy_body(streamed);
            wrong.extend(wrongly_listed(case, client, body, streamed).await);
        }
        let unbuilt = case(
            "then a target that refuses to build",
            vec![chat(UnreadableFirst), messages(Answer::Healthy)],
            &[1, 0],
            &[(CHAT, 1)],
        );
        let body = unbuildable_by_messages();
        wrong.extend(wrongly_listed(unbuilt, Client::Chat, body, streamed).await);
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn a_reply_refused_after_its_first_content_counts_once() {
    let mut wrong = Vec::new();
    use Answer::{Healthy, Unreadable, UnreadableFirst};
    let call_without_index = json!({"tool_calls": [{"function": {"name": "f", "arguments": ""}}]});
    let unpaired = [
        events(&Wire::Chat.opening()),
        events(&[chat_chunk(&call_without_index, None)]),
    ]
    .concat();
    let unpaired = answer_of("text/event-stream", unpaired.as_bytes());
    let cases = [
        case(
            "alone",
            vec![chat(Unreadable), messages(Healthy)],
            &[1, 0],
            &[(CHAT, 1)],
        ),
        case(
            "after another target's was refused before content",
            vec![chat(UnreadableFirst), messages(Unreadable)],
            &[1, 1],
            &[(MESSAGES, 1), (CHAT, 1)],
        ),
        case(
            "a tool call that cannot be paired",
            vec![chat(exactly(unpaired)), messages(Healthy)],
            &[1, 0],
            &[(CHAT, 1)],
        ),
    ];
    for case in cases {
        let client = Client::Responses;
        wrong.extend(wrongly_listed(case, client, client.lossy_body(true), true).await);
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test]
async fn a_failure_that_is_no_refused_reply_stays_unlisted_when_another_target_answers() {
    let mut wrong = Vec::new();
    let reported = json!({"error": {"message": "busy", "code": 503}});
    for streamed in [false, true] {
        let in_band = if streamed {
            answer_of(
                "text/event-stream",
                format!("data: {reported}\n\n").as_bytes(),
            )
        } else {
            answer_of("application/json", reported.to_string().as_bytes())
        };
        let answers = [
            ("outage", Answer::ResetFirst),
            ("503", down()),
            ("429", Answer::Status(429, "{}".into())),
            ("error in a success reply", exactly(in_band)),
        ];
        for (name, answer) in answers {
            let targets = vec![chat(answer), messages(Answer::Healthy)];
            let client = Client::Responses;
            let body = client.lossy_body(streamed);
            let case = case(name, targets, &[1, 1], &[]);
            wrong.extend(wrongly_listed(case, client, body, streamed).await);
        }
    }
    let cut = vec![chat(Answer::Reset), messages(Answer::Healthy)];
    let body = Client::Responses.lossy_body(false);
    let case = case("cut reply", cut, &[1, 1], &[]);
    wrong.extend(wrongly_listed(case, Client::Responses, body, false).await);
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The request loses nothing, so a row for the leaving would stand beside the
/// one for the reply.
#[tokio::test]
async fn a_refused_reply_stays_listed_when_the_client_leaves_the_next_answer() {
    use futures::StreamExt as _;
    let client = Client::Chat;
    let targets = [chat(Answer::UnreadableFirst), messages(Answer::Hangs)];
    let rig = Rig::start(&targets).await;

    let answer = rig.post(client, "r", &client.body(true)).send().await;
    let mut frames = answer.expect("a head").bytes_stream();
    let mut read = Vec::new();
    while !String::from_utf8_lossy(&read).contains("\"content\":\"ok\"") {
        read.extend(frames.next().await.expect("a frame").expect("bytes"));
    }
    drop(frames);
    rig.daemon.await_row("r").await;

    let db = routectl_usage::open_readonly(&rig.daemon.usage_db).expect("read-only open");
    let outcome: String = db
        .conn()
        .query_row("SELECT outcome FROM requests", [], |row| row.get(0))
        .expect("one row");
    assert_eq!(outcome, "client_disconnect", "premise: the client left");
    assert_eq!(rig.calls(), [1, 1], "premise: the next target answered");
    listed_now(&rig, "the client left").await;
    let panel = rig.panel().await;
    assert_eq!(problems(&panel), unreadable(&[(CHAT, 1)]), "{panel:#}");
    assert_eq!(listed(&panel).len(), 1, "{panel:#}");
}

/// The last request is listed, so the ones before it are no longer on their
/// way.
#[tokio::test]
async fn a_refused_probe_and_a_refused_token_count_stay_unlisted() {
    let targets = [messages(Answer::UnreadableFirst), messages(Answer::Healthy)];
    let rig = Rig::start(&targets).await;
    let mut probe = Client::Chat.lossy_body(false);
    probe["max_tokens"] = json!(1);
    let count = json!({"model": ALIAS, "messages": [{"role": "user", "content": "hi"}]});

    reqwest::Client::new()
        .post(format!("{}/v1/messages/count_tokens", rig.daemon.base_url))
        .header("anthropic-version", "2023-06-01")
        .header("x-request-id", "count")
        .json(&count)
        .send()
        .await
        .expect("an answer");
    rig.daemon.await_row("count").await;
    let probed = rig.send(Client::Chat, "probe", &probe).await;
    assert_eq!(probed.0, 502, "{}", probed.1);
    assert_eq!(
        rig.calls(),
        [2, 1],
        "premise: both refused, the count moved on"
    );
    rig.send(Client::Chat, "listed", &Client::Chat.lossy_body(false))
        .await;

    listed_now(&rig, "the last request").await;
    let panel = rig.panel().await;
    assert_eq!(problems(&panel), unreadable(&[(MESSAGES, 1)]), "{panel:#}");
}

/// The label of a lane, and streams of it refused before their first content.
fn refused_streams(lane: Lane) -> (&'static str, Vec<Vec<u8>>) {
    let line = || b"data: {\"type\":\n\n".to_vec();
    let bytes = || b"data: \xff\xff\n\n".to_vec();
    match lane {
        Lane::Chat => (CHAT, vec![line(), bytes()]),
        Lane::Anthropic => (MESSAGES, vec![line(), bytes()]),
        Lane::Responses => ("openai-responses", vec![line(), bytes()]),
        Lane::Gemini => ("gemini", vec![line(), bytes()]),
        Lane::Invoke => {
            let mut corrupted = frame(&json!({"type": "ping"}));
            let at = corrupted.len() - 6;
            corrupted[at] ^= 0xff;
            // The second is passed over, and the stream ends without its end.
            let streams = vec![corrupted, frame_of("chunk", "{}")];
            ("bedrock-invoke", streams)
        }
        Lane::Converse => {
            let part = frame_of("contentBlockDelta", "{\"contentBlockIndex\":");
            let start = frame_of("messageStart", "{\"role\":");
            ("bedrock-converse", vec![part, start])
        }
    }
}

/// A stream of `lane` whose connection ends inside its first event.
fn cut_stream(lane: Lane) -> Vec<u8> {
    match lane {
        Lane::Invoke | Lane::Converse => frame_of("chunk", "{}")[..20].to_vec(),
        _ => b"data: \xe2\x82".to_vec(),
    }
}

/// A chain of one `lane` target for each of `replies`, then a Chat target
/// that always answers.
async fn format_rig(lane: Lane, replies: &[Vec<u8>]) -> Rig {
    let mut upstreams = Vec::new();
    let mut lanes = Vec::new();
    for reply in replies {
        let answer = exactly(answer_of("application/octet-stream", reply));
        upstreams.push(Upstream::start(Wire::Chat, answer).await);
        lanes.push(lane);
    }
    upstreams.push(Upstream::start(Wire::Chat, Answer::Healthy).await);
    lanes.push(Lane::Chat);
    let mut text = format!("version = {CURRENT_CONFIG_VERSION}\n\n[retry]\nmax_attempts = 1\n\n");
    let mut models = BTreeMap::new();
    let mut chain = Vec::new();
    for (n, (lane, upstream)) in lanes.iter().zip(&upstreams).enumerate() {
        let (model, provider) = (format!("m{n}"), format!("p{n}"));
        text += &format!(
            "[providers.{provider}]\n{}\n[models.{model}]\nprovider = \"{provider}\"\n\
             upstream = \"{CUSTOM}\"\n\n",
            lane.provider_toml()
        );
        let built = lane.provider(&provider, &upstream.base).await;
        let resolved = ResolvedModel::new(&model, &provider, built, CUSTOM);
        models.insert(model.clone(), Arc::new(resolved));
        chain.push(model);
    }
    text += &format!("[aliases]\n{ALIAS} = {chain:?}\n");
    let mut config = parse_config(&text).expect("a valid config");
    let (usage, db_path) = usage_dir();
    config.usage.db_path = db_path;
    let mut router = Router::new(Arc::new(config.clone()));
    router.install_resolved_models(models);
    let store = Arc::<ProblemStore>::default();
    Rig {
        daemon: Daemon::spawn_listing(config, router, Arc::clone(&store)).await,
        store,
        upstreams,
        _usage: usage,
    }
}

/// The request loses nothing, so it is listed for the refused replies alone.
#[tokio::test]
async fn a_stream_refused_before_content_counts_each_time_on_every_provider_format() {
    let client = Client::Chat;
    for lane in Lane::EVERY {
        let (format, streams) = refused_streams(lane);
        let twice = [streams[0].clone(), streams[0].clone()];
        let chains: Vec<&[Vec<u8>]> = streams.chunks(1).chain([&twice[..]]).collect();
        for (n, replies) in chains.into_iter().enumerate() {
            for streamed in [true, false] {
                let name = format!("{lane:?} {n} streamed={streamed}");
                let rig = format_rig(lane, replies).await;

                let served = rig.send(client, "r", &client.body(streamed)).await;

                assert_eq!(served.0, 200, "{name}: {}", served.1);
                assert_eq!(rig.calls(), vec![1; replies.len() + 1], "{name}");
                listed_now(&rig, &name).await;
                let count = u64::try_from(replies.len()).expect("small");
                let panel = rig.panel().await;
                assert_eq!(
                    problems(&panel),
                    unreadable(&[(format, count)]),
                    "{name}: {panel:#}"
                );
            }
        }
    }
}

#[tokio::test]
async fn a_stream_cut_before_content_stays_unlisted_on_every_provider_format() {
    let client = Client::Responses;
    for lane in Lane::EVERY {
        let rig = format_rig(lane, &[cut_stream(lane)]).await;

        let served = rig.send(client, "r", &client.lossy_body(true)).await;

        assert_eq!(served.0, 200, "{lane:?}: {}", served.1);
        assert_eq!(rig.calls(), [1, 1], "{lane:?}");
        listed_now(&rig, &format!("{lane:?}")).await;
        let panel = rig.panel().await;
        assert_eq!(problems(&panel), [], "{lane:?}: {panel:#}");
    }
}
