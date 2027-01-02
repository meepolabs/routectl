//! Dropping a stub inside a task that has spent its tokio budget.
//!
//! Only `a_stub_dropped_with_a_spent_budget_does_not_block` may take servers
//! from the process-wide pool: its reused-server case has to know which one it
//! gets. The other tests bring their own listener.

use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::Duration;

use routectl_wiremock::matchers::any;
use routectl_wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};
use tokio::task::coop::{consume_budget, has_budget_remaining};

/// Only a drop that never returns reaches this.
const HANG_LIMIT: Duration = Duration::from_secs(30);

#[derive(Debug, PartialEq)]
enum Outcome {
    Returned,
    Panicked(String),
    Hung,
}

/// A body on a thread and a `current_thread` runtime of its own, so one that
/// never returns costs the limit and not the test run.
struct Running {
    returned: Receiver<()>,
    body: JoinHandle<()>,
}

impl Running {
    fn start(body: impl AsyncFnOnce() + Send + 'static) -> Self {
        let (done, returned) = channel();
        let body = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime")
                .block_on(body());
            let _ = done.send(());
        });
        Self { returned, body }
    }

    fn outcome(self) -> Outcome {
        match self.returned.recv_timeout(HANG_LIMIT) {
            Ok(()) => Outcome::Returned,
            Err(RecvTimeoutError::Timeout) => Outcome::Hung,
            Err(RecvTimeoutError::Disconnected) => {
                let panic = self.body.join().expect_err("only a panic skips the send");
                Outcome::Panicked(panic_message(&*panic))
            }
        }
    }
}

fn panic_message(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| panic.downcast_ref::<&str>().map(ToString::to_string))
        .expect("a panic with a text message")
}

async fn spend_budget() {
    while has_budget_remaining() {
        consume_budget().await;
    }
}

async fn on_own_listener() -> MockServer {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    MockServer::builder().listener(listener).start().await
}

async fn expecting_one_request() -> MockServer {
    let server = on_own_listener().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    server
}

/// One request to the stub, whose own thread answers it.
fn request(address: SocketAddr) -> String {
    let mut stream = TcpStream::connect(address).expect("connect to the stub");
    stream
        .write_all(b"GET / HTTP/1.1\r\nhost: stub\r\nconnection: close\r\n\r\n")
        .expect("send the request");
    let mut reply = String::new();
    stream.read_to_string(&mut reply).expect("read the reply");
    reply
}

#[derive(Clone, Copy, Debug)]
enum Stub {
    NewInPool,
    ReusedFromPool,
    OnOwnListener,
}

impl Stub {
    async fn start(self) -> MockServer {
        match self {
            Self::NewInPool => MockServer::start().await,
            Self::ReusedFromPool => {
                let earlier = MockServer::start().await;
                let address = *earlier.address();
                drop(earlier);
                let reused = MockServer::start().await;
                assert_eq!(*reused.address(), address, "the pool hands it out again");
                reused
            }
            Self::OnOwnListener => on_own_listener().await,
        }
    }
}

#[test]
fn a_stub_dropped_with_a_spent_budget_does_not_block() {
    for stub in [Stub::NewInPool, Stub::ReusedFromPool, Stub::OnOwnListener] {
        let outcome = Running::start(async move || {
            let server = stub.start().await;
            spend_budget().await;
            drop(server);
            assert!(
                !has_budget_remaining(),
                "the budget was still spent when the stub was dropped"
            );
        })
        .outcome();

        assert_eq!(outcome, Outcome::Returned, "{stub:?}");
    }
}

#[test]
fn an_unmet_expectation_still_panics_in_the_drop() {
    let outcome = Running::start(async || {
        let server = expecting_one_request().await;
        spend_budget().await;
        drop(server);
    })
    .outcome();

    let Outcome::Panicked(message) = outcome else {
        panic!("the drop did not panic: {outcome:?}");
    };
    assert!(message.starts_with("Verifications failed:"), "{message}");
    assert!(
        message.contains("The server did not receive any request."),
        "{message}"
    );
}

#[test]
fn a_met_expectation_does_not_panic_in_the_drop() {
    let outcome = Running::start(async || {
        let server = expecting_one_request().await;
        let reply = request(*server.address());
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
        spend_budget().await;
        drop(server);
    })
    .outcome();

    assert_eq!(outcome, Outcome::Returned);
}

/// A second panic during an unwind would abort the whole test binary.
#[test]
fn an_unmet_expectation_does_not_replace_a_panic_under_way() {
    let outcome = Running::start(async || {
        let server = expecting_one_request().await;
        spend_budget().await;
        let panic = catch_unwind(AssertUnwindSafe(move || {
            let _server = server;
            panic!("the test's own failure");
        }))
        .expect_err("the closure panics");
        assert_eq!(panic_message(&*panic), "the test's own failure");
    })
    .outcome();

    assert_eq!(outcome, Outcome::Returned);
}

/// Answers only once told to. The stub holds its lock meanwhile.
struct Held {
    arrived: Sender<()>,
    release: Mutex<Receiver<()>>,
}

impl Respond for Held {
    fn respond(&self, _: &Request) -> ResponseTemplate {
        self.arrived.send(()).expect("the test waits for this");
        let release = self.release.lock().expect("one request");
        release.recv().expect("the test releases the reply");
        ResponseTemplate::new(200)
    }
}

#[test]
fn a_drop_waits_for_a_reply_the_stub_is_still_making() {
    let (arrived, has_arrived) = channel();
    let (let_go, release) = channel();
    let (dropping, is_dropping) = channel();
    let running = Running::start(async move || {
        let server = on_own_listener().await;
        let release = Mutex::new(release);
        Mock::given(any())
            .respond_with(Held { arrived, release })
            .expect(1)
            .mount(&server)
            .await;
        let address = *server.address();
        let client = std::thread::spawn(move || request(address));
        has_arrived.recv().expect("the request arrives");
        spend_budget().await;
        dropping.send(()).expect("the test waits for this");
        drop(server);
        drop(client);
    });
    is_dropping.recv().expect("the body reaches the drop");

    let while_held = running.returned.recv_timeout(Duration::from_millis(100));
    let_go.send(()).expect("the stub waits for this");

    assert_eq!(while_held, Err(RecvTimeoutError::Timeout));
    assert_eq!(running.outcome(), Outcome::Returned);
}
