#![deny(rustdoc::broken_intra_doc_links)]
#![warn(missing_docs)]
//! Shared in-process `tracing` capture test double for routectl's
//! dev-dependency test suites -- both `#[cfg(test)]` unit tests and
//! `tests/` integration binaries, which are separate compilation units
//! that only see a crate's public API plus its dev-dependencies. A
//! dev-dependency crate is the only shape that reaches both.
//!
//! Three calling conventions so callers never need to hand-roll a
//! `tracing::Subscriber`:
//!
//! - [`capture_events`] -- synchronous, structured [`CapturedEvent`]s.
//! - [`with_capture`] -- async, structured [`CapturedEvent`]s.
//! - [`capture_lines`] -- async, one formatted line per event (for
//!   assertions that want to grep rendered output rather than inspect
//!   structured fields).
//!
//! [`with_subscriber`] runs a closure under a subscriber the caller brings,
//! for tests that check what a real log sink writes.
//!
//! [`block_on_with_capture`] is the one exception to the rule below: it
//! owns its runtime and also captures events emitted on that runtime's
//! `spawn_blocking` pool.
//!
//! All the others install their subscriber as the THREAD-LOCAL
//! default (`tracing::subscriber::set_default`) for the duration of
//! the captured closure/future, then restore the prior default. None
//! of them capture events emitted on a spawned thread or a spawned
//! tokio task -- only events emitted on the calling thread, inside the
//! captured closure/future, are seen. Drive the async variants on a
//! `current_thread` runtime (the `#[tokio::test]` default) so every
//! await point in the captured future stays on this thread.

use std::cell::RefCell;
use std::future::Future;
use std::sync::{Arc, LazyLock, Mutex};

use tracing::field::{Field, Visit};

pub mod bench_alloc;
pub mod bench_fixtures;

pub mod child_process;

#[cfg(unix)]
pub mod cookie_probe;

pub mod jwt;

pub mod loopback_vectors;

pub mod redirect_pin;

mod reserved_port;
pub use reserved_port::reserve_port;

mod scoped_env;
pub use scoped_env::ScopedEnv;

mod secret_file;
pub use secret_file::secret_file_ref;

pub mod temp_reaper;

pub mod tls_front;

/// One captured `tracing` event: its level, target (module path), the
/// special `message` field, and every other structured field rendered
/// to a string.
#[derive(Debug, Clone)]
pub struct CapturedEvent {
    /// Severity level the event was emitted at.
    pub level: tracing::Level,
    /// Target the event was emitted under, typically the emitting
    /// module path.
    pub target: String,
    /// The event's special `message` field, or empty if it carried none.
    pub message: String,
    /// Every structured field other than `message`, as
    /// `(name, rendered-value)` pairs in emission order.
    pub fields: Vec<(String, String)>,
}

impl CapturedEvent {
    /// Value of the named structured field, if the event carried it.
    pub fn field(&self, name: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

#[derive(Default)]
struct FieldCollector {
    message: String,
    fields: Vec<(String, String)>,
}

impl Visit for FieldCollector {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = value.to_string();
        } else {
            self.fields.push((field.name().into(), value.into()));
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        // `%value` (Display) fields reach the visitor through
        // `record_debug` wrapped in a type whose Debug forwards to
        // Display, so this yields the Display string (e.g. compact
        // JSON) without surrounding quotes. Numeric and bool fields
        // also land here via `Visit`'s default `record_u64` /
        // `record_i64` / `record_bool` methods, whose Debug output
        // equals their Display output, so this one override covers
        // every field shape callers use.
        let s = format!("{value:?}");
        if field.name() == "message" {
            self.message = s.trim_matches('"').to_string();
        } else {
            self.fields.push((field.name().into(), s));
        }
    }
}

#[derive(Default)]
struct CaptureSubscriber {
    captured: Arc<Mutex<Vec<CapturedEvent>>>,
}

impl tracing::Subscriber for CaptureSubscriber {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
        // Without an explicit TRACE hint, an emitter's own
        // `event_enabled!(TRACE)` fast-path check can short-circuit
        // before `enabled` is ever called, suppressing TRACE-level
        // lines under test.
        Some(tracing::level_filters::LevelFilter::TRACE)
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let meta = event.metadata();
        let mut visitor = FieldCollector::default();
        event.record(&mut visitor);
        let captured = CapturedEvent {
            level: *meta.level(),
            target: meta.target().to_string(),
            message: visitor.message,
            fields: visitor.fields,
        };
        if let Ok(mut guard) = self.captured.lock() {
            guard.push(captured);
        }
    }

    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// Minimal `tracing::Subscriber` that renders every event's fields
/// (via `Debug`, matching what `%field` / `?field` interpolation
/// produces) into a flat `Vec<String>`, one line per event.
struct LineVisitor<'a>(&'a mut String);

impl Visit for LineVisitor<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        use std::fmt::Write as _;
        let _ = write!(self.0, " {}={value:?}", field.name());
    }
}

#[derive(Default)]
struct LineSubscriber {
    lines: Arc<Mutex<Vec<String>>>,
}

impl tracing::Subscriber for LineSubscriber {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
        Some(tracing::level_filters::LevelFilter::TRACE)
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut line = String::new();
        let mut visitor = LineVisitor(&mut line);
        event.record(&mut visitor);
        if let Ok(mut lines) = self.lines.lock() {
            lines.push(line);
        }
    }

    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// Wants no event and reports the level `OFF`, so on its own it leaves every
/// callsite unregistered.
struct SilentSubscriber;

impl tracing::Subscriber for SilentSubscriber {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        false
    }

    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
        Some(tracing::level_filters::LevelFilter::OFF)
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, _: &tracing::Event<'_>) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// Stays alive for the rest of the process and is never anyone's default.
///
/// While at most one `Dispatch` is alive, `tracing-core` resolves a
/// callsite's first registration through the registering thread's own default
/// and takes no lock. A thread with no subscriber then answers "never", and
/// can store that after a capture starting meanwhile has refreshed the
/// callsite, which hides the event from the capture. With this one always
/// alive a capture's dispatch is at least the second, so every registration
/// reads the shared dispatcher list under its lock.
///
/// It must exist before the first capture's own dispatch: until a dispatch
/// asks for a level above `OFF`, the event macros register no callsite, so no
/// registration can already be under way. A subscriber installed earlier by
/// other means leaves that one start uncovered.
static PERMANENT_DISPATCH: LazyLock<tracing::Dispatch> =
    LazyLock::new(|| tracing::Dispatch::new(SilentSubscriber));

fn capture_dispatch<S>(subscriber: S) -> tracing::Dispatch
where
    S: tracing::Subscriber + Send + Sync + 'static,
{
    LazyLock::force(&PERMANENT_DISPATCH);
    tracing::Dispatch::new(subscriber)
}

fn install<S>(subscriber: S) -> tracing::dispatcher::DefaultGuard
where
    S: tracing::Subscriber + Send + Sync + 'static,
{
    tracing::dispatcher::set_default(&capture_dispatch(subscriber))
}

/// Run `body` with `subscriber` installed as the thread-local default and
/// return its output. For a test that needs a subscriber of its own, such as
/// one that checks rendered log text: a line another thread reaches first is
/// kept as it is for [`capture_events`], which a bare
/// `tracing::subscriber::with_default` does not ensure. Same single-thread
/// caveat as `capture_events`.
pub fn with_subscriber<S, R>(subscriber: S, body: impl FnOnce() -> R) -> R
where
    S: tracing::Subscriber + Send + Sync + 'static,
{
    let _guard = install(subscriber);
    body()
}

/// Run `f` with the capture subscriber installed as the thread-local
/// default and return every event it emitted. Single-threaded by
/// design: `f` must run synchronously on the calling thread for the
/// thread-local default to apply to it.
pub fn capture_events<F: FnOnce()>(f: F) -> Vec<CapturedEvent> {
    let captured: Arc<Mutex<Vec<CapturedEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let subscriber = CaptureSubscriber {
        captured: Arc::clone(&captured),
    };
    let guard = install(subscriber);
    f();
    // Bind before returning so the `MutexGuard` temporary is released
    // at this statement's `;`, then restore the prior default
    // subscriber.
    let events = captured.lock().expect("capture mutex poisoned").clone();
    drop(guard);
    events
}

/// Drive `fut` under the capture subscriber installed as the
/// thread-local default and return its output alongside every event it
/// emitted. `#[tokio::test]` defaults to a `current_thread` runtime,
/// which is required here: `set_default` installs a thread-local
/// subscriber, so a `multi_thread` runtime that moves `fut` to a
/// worker thread would not see it.
pub async fn with_capture<F: Future>(fut: F) -> (F::Output, Vec<CapturedEvent>) {
    let captured: Arc<Mutex<Vec<CapturedEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let subscriber = CaptureSubscriber {
        captured: Arc::clone(&captured),
    };
    let guard = install(subscriber);
    let out = fut.await;
    let events = captured.lock().expect("capture mutex poisoned").clone();
    drop(guard);
    (out, events)
}

/// Drive `fut` under the capture subscriber installed as the
/// thread-local default and return its output alongside one formatted
/// line per emitted event (each structured field appended as
/// `" name=value"`, Debug-rendered). For assertions that want to grep
/// rendered log lines (e.g. "does this token ever appear in any log
/// line") rather than inspect structured fields -- see [`with_capture`]
/// for the latter. Same single-thread caveat as `with_capture`.
pub async fn capture_lines<F: Future>(fut: F) -> (F::Output, Vec<String>) {
    let lines: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let subscriber = LineSubscriber {
        lines: Arc::clone(&lines),
    };
    let guard = install(subscriber);
    let out = fut.await;
    let out_lines = lines.lock().expect("capture mutex poisoned").clone();
    drop(guard);
    (out, out_lines)
}

/// A loopback server that reads each connection's one request whole, records
/// its head, writes what `reply` returns for that head, and closes. An empty
/// reply is a server that hangs up without answering; a head announcing more
/// body than follows it is a reply cut short.
pub struct ClosingServer {
    addr: std::net::SocketAddr,
    heads: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl ClosingServer {
    /// Start a server answering every request with `reply` of its head.
    ///
    /// # Panics
    ///
    /// When the listener cannot bind.
    pub async fn start(reply: impl Fn(&str) -> Vec<u8> + Send + Sync + 'static) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the closing server");
        let addr = listener.local_addr().expect("closing server address");
        let heads = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&heads);
        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let Some(head) = read_request_head(&mut stream).await else {
                    continue;
                };
                let answer = reply(&head);
                recorded.lock().expect("heads mutex poisoned").push(head);
                let _ = tokio::io::AsyncWriteExt::write_all(&mut stream, &answer).await;
            }
        });
        Self { addr, heads, task }
    }

    /// `http://127.0.0.1:<port>`.
    pub fn uri(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// The request line and headers of every request received so far.
    pub fn heads(&self) -> Vec<String> {
        self.heads.lock().expect("heads mutex poisoned").clone()
    }
}

impl Drop for ClosingServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Read one request to the end of its `content-length` body, so closing the
/// connection afterwards is a clean close and not a reset.
async fn read_request_head(stream: &mut tokio::net::TcpStream) -> Option<String> {
    use tokio::io::AsyncReadExt as _;
    let mut raw = Vec::new();
    let head_end = loop {
        if let Some(at) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
        if stream.read_buf(&mut raw).await.ok()? == 0 {
            return None;
        }
    };
    let head = String::from_utf8_lossy(&raw[..head_end]).into_owned();
    let body_len: usize = head
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse().ok())
        .unwrap_or(0);
    while raw.len() < head_end + body_len {
        if stream.read_buf(&mut raw).await.ok()? == 0 {
            return None;
        }
    }
    Some(head)
}

thread_local! {
    static POOL_DEFAULT: RefCell<Option<tracing::dispatcher::DefaultGuard>> =
        const { RefCell::new(None) };
}

/// Drive `fut` to completion on a fresh `current_thread` runtime with the
/// capture subscriber installed on the calling thread AND on every thread
/// the runtime starts, so events a `spawn_blocking` closure emits are
/// captured too. Builds its own runtime, so call it from a plain `#[test]`,
/// never from inside a running runtime.
pub fn block_on_with_capture<F: Future>(fut: F) -> (F::Output, Vec<CapturedEvent>) {
    let captured: Arc<Mutex<Vec<CapturedEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let dispatch = capture_dispatch(CaptureSubscriber {
        captured: Arc::clone(&captured),
    });
    let pool_dispatch = dispatch.clone();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_start(move || {
            let guard = tracing::dispatcher::set_default(&pool_dispatch);
            POOL_DEFAULT.with(|slot| *slot.borrow_mut() = Some(guard));
        })
        .on_thread_stop(|| {
            POOL_DEFAULT.with(|slot| drop(slot.borrow_mut().take()));
        })
        .build()
        .expect("build capture runtime");
    let guard = tracing::dispatcher::set_default(&dispatch);
    let out = runtime.block_on(fut);
    // Dropping the runtime joins its pool threads, so every pool event is
    // recorded before the buffer is read.
    drop(runtime);
    let events = captured.lock().expect("capture mutex poisoned").clone();
    drop(guard);
    (out, events)
}

#[cfg(test)]
#[path = "capture_tests.rs"]
mod capture_tests;
