//! The outline of a request is made only when its client has the whole
//! answer. The client is a plain socket on a thread of its own, and the hook
//! that runs just before the outline waits there until that client has read
//! everything: an answer that still needed the blocked thread would never
//! arrive.

use std::io::{Read as _, Write as _};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::problems::ProblemStore;
use super::problems_rig_tests::{Answer, Client, Rig, Target, Wire};

const CLIENT_WAIT: Duration = Duration::from_secs(3);

/// Send `body` to `path` of the server at `origin` and read one whole answer.
fn exchange(origin: &str, path: &str, body: &Value) -> Vec<u8> {
    let host = origin.trim_start_matches("http://");
    let mut socket = std::net::TcpStream::connect(host).expect("connect");
    socket
        .set_read_timeout(Some(Duration::from_secs(20)))
        .expect("a timeout");
    let body = body.to_string();
    let head = format!(
        "POST {path} HTTP/1.1\r\nhost: {host}\r\ncontent-type: application/json\r\n\
         anthropic-version: 2023-06-01\r\ncontent-length: {}\r\n\r\n",
        body.len()
    );
    socket.write_all(head.as_bytes()).expect("the head");
    socket.write_all(body.as_bytes()).expect("the body");
    let mut raw = Vec::new();
    let mut buffer = [0; 4096];
    while !is_whole(&raw) {
        let read = socket.read(&mut buffer).expect("more of the answer");
        assert!(read > 0, "closed early: {}", String::from_utf8_lossy(&raw));
        raw.extend_from_slice(&buffer[..read]);
    }
    raw
}

fn is_whole(raw: &[u8]) -> bool {
    let text = String::from_utf8_lossy(raw);
    let Some((head, body)) = text.split_once("\r\n\r\n") else {
        return false;
    };
    let head = head.to_ascii_lowercase();
    match head
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
    {
        Some(length) => body.len() >= length.parse().expect("a length"),
        None => body.ends_with("0\r\n\r\n"),
    }
}

/// What a client got, and whether it had it when each outline began.
pub struct Order {
    pub answer: String,
    outlines: UnboundedReceiver<bool>,
    first: bool,
}

impl Order {
    /// One request to `path` of the server at `origin`, which lists it in
    /// `store`.
    pub async fn of(store: &Arc<ProblemStore>, origin: &str, path: &str, body: &Value) -> Self {
        let (has_all, told) = mpsc::channel();
        let (began, mut outlines) = unbounded_channel();
        store.outline_hook.set(move || {
            let _ = began.send(told.recv_timeout(CLIENT_WAIT).is_ok());
        });
        let (origin, path, body) = (origin.to_owned(), path.to_owned(), body.clone());
        let client = std::thread::spawn(move || {
            let answer = exchange(&origin, &path, &body);
            let _ = has_all.send(());
            answer
        });
        let first = tokio::time::timeout(Duration::from_secs(20), outlines.recv())
            .await
            .expect("the request is outlined")
            .expect("the hook is set");
        let answer = tokio::task::spawn_blocking(move || client.join().expect("the client"))
            .await
            .expect("joined");
        Self {
            answer: String::from_utf8_lossy(&answer).into_owned(),
            outlines,
            first,
        }
    }

    pub fn assert_outlined_once_and_last(&mut self, case: &str) {
        assert!(
            self.first,
            "{case}: outlined before the client had everything"
        );
        assert!(self.outlines.try_recv().is_err(), "{case}: outlined twice");
    }
}

async fn every_way_a_listed_request_ends() {
    let healthy = |client: Client| Target::new(client.lossy_wire(), Answer::Healthy);
    let chat = |answer| Target::new(Wire::Chat, answer);
    let down = || Answer::Status(503, "{}".into());
    let mut rows = Vec::new();
    for client in Client::ALL {
        for streamed in [false, true] {
            let lossy = client.lossy_body(streamed);
            rows.push((
                "served",
                client,
                lossy.clone(),
                vec![healthy(client)],
                "200",
            ));
            let refused = Target::new(client.lossy_wire(), down());
            rows.push(("refused", client, lossy, vec![refused], "503"));
            rows.push((
                "unreadable",
                client,
                client.body(streamed),
                vec![chat(Answer::Unreadable)],
                if streamed { "200" } else { "502" },
            ));
            rows.push((
                "unreadable, then served",
                client,
                client.body(streamed),
                vec![chat(Answer::UnreadableFirst), healthy(client)],
                "200",
            ));
        }
        let late = Target::new(client.lossy_wire(), Answer::Late(503));
        rows.push(("late", client, client.lossy_body(true), vec![late], "200"));
    }
    for client in [Client::Messages, Client::Chat] {
        let body = client.body(true);
        rows.push((
            "not rendered",
            client,
            body,
            vec![chat(Answer::Unrenderable)],
            "200",
        ));
    }
    for (name, client, body, targets, status) in rows {
        let case = format!("{name} {client:?} stream={}", body["stream"]);
        let rig = Rig::start(&targets).await;

        let mut order = Order::of(&rig.store, &rig.daemon.base_url, client.route(), &body).await;

        let expected = format!("HTTP/1.1 {status} ");
        assert!(
            order.answer.starts_with(&expected),
            "{case}: {}",
            order.answer
        );
        rig.panel_with(1).await;
        order.assert_outlined_once_and_last(&case);
    }
}

#[tokio::test]
async fn a_client_has_its_whole_answer_before_the_outline_on_one_thread() {
    every_way_a_listed_request_ends().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_client_has_its_whole_answer_before_the_outline_on_one_worker() {
    every_way_a_listed_request_ends().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_client_has_its_whole_answer_before_the_outline_on_four_workers() {
    every_way_a_listed_request_ends().await;
}

#[tokio::test]
async fn a_request_with_several_kinds_is_outlined_once() {
    let targets = [Target::new(Wire::Chat, Answer::Unreadable)];
    let rig = Rig::tapped(&targets, Some("/temperature")).await;
    let mut body = Client::Chat.body(true);
    body["temperature"] = json!(0.5);

    let mut order = Order::of(
        &rig.store,
        &rig.daemon.base_url,
        Client::Chat.route(),
        &body,
    )
    .await;

    rig.panel_with(2).await;
    order.assert_outlined_once_and_last("two kinds");
}
