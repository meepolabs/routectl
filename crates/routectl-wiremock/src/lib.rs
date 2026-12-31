#![deny(rustdoc::broken_intra_doc_links)]
#![warn(missing_docs)]
//! The `wiremock` of every workspace crate that depends on it: the published
//! crate, with a [`MockServer`] that can be dropped at any point of a tokio
//! task. Dev-only, never shipped code.
//!
//! The published server verifies its mocks in its drop by blocking the
//! thread on a tokio lock. A task that has spent its cooperative budget is
//! told to wait even for a free lock, and the wake-up comes from the
//! runtime. On a `current_thread` runtime that is the blocked thread itself,
//! so the drop never returns.
//!
//! The guard of a scoped mock (`register_as_scoped`, `mount_as_scoped`)
//! blocks the same way in its own drop, and is not covered here.

use std::future::Future as _;
use std::net::TcpListener;
use std::ops::Deref;
use std::pin::pin;
use std::task::{Context, Waker};

pub use upstream::{Mock, Request, Respond, ResponseTemplate, http, matchers};

/// The published mock server, reached through `Deref`, with a drop that a
/// spent tokio budget cannot block.
#[derive(Debug)]
pub struct MockServer(Option<upstream::MockServer>);

impl MockServer {
    /// Start a server on a free port, reusing an idle one when there is one.
    pub async fn start() -> Self {
        Self(Some(upstream::MockServer::start().await))
    }

    /// Configure a server before starting it.
    pub fn builder() -> MockServerBuilder {
        MockServerBuilder(upstream::MockServer::builder())
    }
}

impl Deref for MockServer {
    type Target = upstream::MockServer;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref().expect("only the drop takes the server")
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        let server = self.0.take();
        // The budget belongs to the thread, so lifting it for this poll also
        // lifts it for the lock the server's own drop blocks on.
        let dropped = pin!(tokio::task::unconstrained(async move { drop(server) }));
        let _ = dropped.poll(&mut Context::from_waker(Waker::noop()));
    }
}

/// Builds a [`MockServer`] on a listener of the caller's.
pub struct MockServerBuilder(upstream::MockServerBuilder);

impl MockServerBuilder {
    /// Serve on `listener` instead of a free port.
    #[must_use]
    pub fn listener(self, listener: TcpListener) -> Self {
        Self(self.0.listener(listener))
    }

    /// Start the server.
    pub async fn start(self) -> MockServer {
        MockServer(Some(self.0.start().await))
    }
}
