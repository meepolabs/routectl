//! Problems of the response side, each through a real server: a good reply
//! routectl cannot write, and one it changes on the way. Both are listed
//! once and outlined only when the client has its whole answer.

use std::sync::Arc;

use axum::body::Bytes;
use axum::http::HeaderMap;
use axum::routing::post;
use routectl_core::wire_check::{Leg, PathClass};
use routectl_core::{ChatChunk, ChatRequest, ChatResponse, Error, Result};

use super::tests::{CHECK_EVERY, DIALECTS, Dialect, DroppingAdapter, Render, router, upstream};
use crate::handlers::ingress_handle::ingress_handle;
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::openai::OpenAiIngress;
use crate::ingress::openai_responses::ResponsesIngress;
use crate::ingress::{
    ErrorEnvelopeShape, IngressAdapter, IngressStreamState, SseEvent, StreamErrorClass,
    StreamRequestContext,
};
use crate::server::AppState;
use crate::server::problems::{ProblemKind, ProblemStore};
use crate::server::problems_order_tests::Order;

/// `A`, unable to write any reply but an error.
struct Unwritable<A>(A);

impl<A: IngressAdapter> IngressAdapter for Unwritable<A> {
    fn id(&self) -> &str {
        self.0.id()
    }
    fn dialect(&self) -> routectl_core::wire_check::IngressDialect {
        self.0.dialect()
    }
    fn error_envelope_shape(&self) -> ErrorEnvelopeShape {
        self.0.error_envelope_shape()
    }
    fn parse_request(&self, headers: &HeaderMap, body: &[u8]) -> Result<ChatRequest> {
        self.0.parse_request(headers, body)
    }
    fn render_response(&self, _: ChatResponse) -> Result<Bytes> {
        Err(Error::Internal("synthetic".into()))
    }
    fn new_stream_state(&self, ctx: &StreamRequestContext) -> Box<dyn IngressStreamState> {
        self.0.new_stream_state(ctx)
    }
    fn render_chunk(&self, _: ChatChunk, _: &mut dyn IngressStreamState) -> Result<Vec<SseEvent>> {
        Err(Error::Internal("synthetic".into()))
    }
    fn render_eos(&self, state: &mut dyn IngressStreamState) -> Vec<SseEvent> {
        self.0.render_eos(state)
    }
    fn render_error_eos(
        &self,
        state: &mut dyn IngressStreamState,
        error: &dyn std::fmt::Display,
        class: &StreamErrorClass,
    ) -> Vec<SseEvent> {
        self.0.render_error_eos(state, error, class)
    }
}

/// Serve one request of `dialect` through `adapter`; the kinds listed for it.
async fn kinds_through<A: IngressAdapter + 'static>(
    adapter: impl Fn() -> A + Clone + Send + Sync + 'static,
    dialect: Dialect,
    streamed: bool,
) -> Vec<ProblemKind> {
    let server = upstream(dialect, streamed, None).await;
    let router = router(dialect, &server.uri(), CHECK_EVERY).await;
    let state = AppState::for_test(Arc::new(arc_swap::ArcSwap::from_pointee(router)));
    let store: Arc<ProblemStore> = Arc::clone(&state.problems);
    let app = axum::Router::new().route(
        "/",
        post(move |headers: HeaderMap, body: Bytes| {
            let (state, adapter) = (Arc::clone(&state), adapter());
            async move { ingress_handle(state, headers, None, Ok(body), adapter).await }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let origin = format!("http://{}", listener.local_addr().expect("addr"));
    let serving = tokio::spawn(async move { axum::serve(listener, app).await });

    let mut order = Order::of(&store, &origin, "/", &dialect.request_body(streamed)).await;

    order.assert_outlined_once_and_last(&format!("{dialect:?} streamed={streamed}"));
    // The sighting is stored right after the hook that `Order` waited for.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    let rows = loop {
        let rows = store.snapshot().rows;
        if !rows.is_empty() || tokio::time::Instant::now() > deadline {
            break rows;
        }
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    };
    serving.abort();
    rows.into_iter().map(|row| row.key.kind).collect()
}

#[tokio::test]
async fn a_good_reply_no_client_format_can_hold_is_not_rendered_and_no_internal_error() {
    for dialect in DIALECTS {
        for streamed in [false, true] {
            let kinds = match dialect {
                Dialect::Anthropic => {
                    kinds_through(|| Unwritable(AnthropicIngress), dialect, streamed).await
                }
                Dialect::Chat => {
                    kinds_through(|| Unwritable(OpenAiIngress), dialect, streamed).await
                }
                Dialect::Responses => {
                    kinds_through(|| Unwritable(ResponsesIngress), dialect, streamed).await
                }
            };

            let case = format!("{dialect:?} streamed={streamed}");
            assert_eq!(kinds, [ProblemKind::ReplyNotRendered], "{case}");
        }
    }
}

#[tokio::test]
async fn a_member_lost_on_the_way_to_the_client_is_a_change_of_the_response() {
    for dialect in DIALECTS {
        for streamed in [false, true] {
            let kinds = match dialect {
                Dialect::Anthropic => {
                    let adapter = || {
                        DroppingAdapter::new(AnthropicIngress, Dialect::Anthropic, Render::Dropping)
                    };
                    kinds_through(adapter, dialect, streamed).await
                }
                Dialect::Chat => {
                    let adapter =
                        || DroppingAdapter::new(OpenAiIngress, Dialect::Chat, Render::Dropping);
                    kinds_through(adapter, dialect, streamed).await
                }
                Dialect::Responses => {
                    let adapter = || {
                        DroppingAdapter::new(ResponsesIngress, Dialect::Responses, Render::Dropping)
                    };
                    kinds_through(adapter, dialect, streamed).await
                }
            };

            let expected = ProblemKind::UnexplainedChange {
                leg: Leg::Response,
                class: PathClass::Missing,
            };
            assert_eq!(kinds, [expected], "{dialect:?} streamed={streamed}");
        }
    }
}
