use futures::FutureExt as _;
use futures::channel::mpsc;
use routectl_core::{Error, UsageDelta};
use serde_json::json;

use super::*;
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::openai_responses::ResponsesIngress;
use crate::ingress::{IngressAdapter, StreamRequestContext};

fn on(index: u32, text: &str, finish: Option<&str>) -> ChatChunk {
    let choice = json!({"index": index, "delta": {"content": text}, "finish_reason": finish});
    chunk_of(serde_json::from_value(choice).expect("a choice"))
}

fn with_usage(mut chunk: ChatChunk) -> ChatChunk {
    chunk.id = "c1".into();
    chunk.usage = Some(UsageDelta::default());
    chunk
}

fn opaque() -> ChatChunk {
    ChatChunk {
        opaque_events: vec![OpaqueSseEvent::ContentBlockStop { upstream_index: 1 }],
        ..ChatChunk::default()
    }
}

/// Every chunk whole, as `Debug` shows it: serde skips the carriers.
fn whole(chunks: &[ChatChunk]) -> Vec<String> {
    chunks.iter().map(|chunk| format!("{chunk:?}")).collect()
}

/// A stream that is fed one item at a time.
struct Fed {
    upstream: mpsc::UnboundedSender<Result<ChatChunk>>,
    shown: BoxStream<'static, Result<ChatChunk>>,
}

impl Fed {
    fn new() -> Self {
        let (upstream, items) = mpsc::unbounded();
        let shown = only_shown_choice(items.boxed());
        Self { upstream, shown }
    }

    fn send(&self, item: Result<ChatChunk>) {
        self.upstream.unbounded_send(item).expect("upstream open");
    }

    /// The items there are without another one from the upstream.
    fn ready_items(&mut self) -> Vec<Result<ChatChunk>> {
        let mut items = Vec::new();
        while let Some(Some(item)) = self.shown.next().now_or_never() {
            items.push(item);
        }
        items
    }

    /// [`Self::ready_items`] of a stream that has not failed.
    fn ready(&mut self) -> Vec<ChatChunk> {
        let items = self.ready_items().into_iter();
        items.map(|item| item.expect("no error")).collect()
    }

    /// The items left once the upstream ends, up to the end of the stream.
    fn rest(self) -> Vec<Result<ChatChunk>> {
        drop(self.upstream);
        let rest = self.shown.collect::<Vec<_>>();
        rest.now_or_never().expect("the stream ends")
    }
}

#[test]
fn a_stream_of_choice_0_passes_unchanged_as_it_arrives() {
    let two_entries = ChatChunk {
        choices: [on(0, "a", None).choices, on(0, "b", None).choices].concat(),
        ..ChatChunk::default()
    };
    let streams = [
        vec![
            with_usage(on(0, "", None)),
            on(0, "hi", None),
            two_entries,
            with_usage(on(0, " there", Some("stop"))),
            with_usage(ChatChunk::default()),
        ],
        vec![
            opaque(),
            on(0, "", Some("stop")),
            with_usage(ChatChunk::default()),
        ],
    ];
    for chunks in streams {
        // Arrange
        let mut fed = Fed::new();
        for chunk in chunks {
            // Act
            fed.send(Ok(chunk.clone()));

            // Assert
            assert_eq!(whole(&fed.ready()), whole(&[chunk]));
        }
        assert!(fed.rest().is_empty());
    }
}

/// The usage and identity of a chunk go out when it arrives, also while its
/// choices are held or dropped.
#[test]
fn a_chunk_of_held_choices_passes_the_rest_of_it_at_once() {
    // Arrange
    let mut fed = Fed::new();

    // Act
    fed.send(Ok(with_usage(on(1, "No", None))));
    let before_the_pick = fed.ready();
    fed.send(Ok(on(0, "Yes", None)));
    let pick = fed.ready();
    fed.send(Ok(with_usage(on(1, " way", None))));
    let after_the_pick = fed.ready();

    // Assert
    let bare = whole(&[with_usage(ChatChunk::default())]);
    assert_eq!(whole(&before_the_pick), bare);
    assert_eq!(
        whole(&pick),
        whole(&[ChatChunk::default(), on(0, "Yes", None)])
    );
    assert_eq!(whole(&after_the_pick), bare);
}

/// Opaque blocks come from upstreams with one choice, so they are choice 0's
/// content: a later choice held before them is not shown.
#[test]
fn opaque_content_picks_choice_0() {
    // Arrange
    let mut fed = Fed::new();
    fed.send(Ok(on(1, "No", None)));
    fed.send(Ok(opaque()));
    fed.send(Ok(on(1, "No", None)));

    // Act
    let mut shown = fed.ready();
    shown.extend(fed.rest().into_iter().map(|item| item.expect("no error")));

    // Assert
    let empty = ChatChunk::default;
    assert_eq!(whole(&shown), whole(&[empty(), opaque(), empty()]));
}

/// The held chunks, then the error, both as soon as the upstream fails, and
/// nothing after it.
#[test]
fn an_error_follows_what_is_held() {
    // Arrange
    let mut fed = Fed::new();
    fed.send(Ok(on(1, "One", Some("stop"))));
    fed.ready();

    // Act
    fed.send(Err(Error::Streaming("cut".into())));
    let mut items = fed.ready_items();
    let after_the_error = fed.rest();

    // Assert
    let error = items
        .pop()
        .expect("an item")
        .expect_err("the error is last");
    assert!(matches!(error, Error::Streaming(message) if &*message == "cut"));
    let held: Vec<ChatChunk> = items
        .into_iter()
        .map(|item| item.expect("one error"))
        .collect();
    let mut finish = on(1, "", Some("stop"));
    finish.choices[0].delta = ChunkDelta::default();
    assert_eq!(whole(&held), whole(&[on(1, "One", None), finish]));
    assert!(after_the_error.is_empty());
}

#[test]
fn dropping_the_stream_while_something_is_held_drops_the_upstream() {
    // Arrange
    let mut fed = Fed::new();
    fed.send(Ok(on(1, "One", None)));
    fed.ready();
    assert!(!fed.upstream.is_closed());

    // Act
    drop(fed.shown);

    // Assert
    assert!(fed.upstream.is_closed());
}

/// Every event the `adapter` client gets of `chunks`.
fn rendered(adapter: &dyn IngressAdapter, chunks: Vec<ChatChunk>) -> Vec<String> {
    let mut state = adapter.new_stream_state(&StreamRequestContext::default());
    let mut events = Vec::new();
    for chunk in chunks {
        events.extend(adapter.render_chunk(chunk, state.as_mut()).expect("render"));
    }
    events.extend(adapter.render_eos(state.as_mut()));
    events.into_iter().map(|event| event.data).collect()
}

/// A reply without content ends as it does when every chunk is rendered.
#[test]
fn a_stream_without_content_renders_the_same_events() {
    let blank = |index, finish| {
        let mut chunk = on(index, "", finish);
        chunk.id = "c1".into();
        chunk
    };
    let usage = || with_usage(ChatChunk::default());
    let rows = [
        ("usage alone", vec![usage()]),
        (
            "a finish, then usage",
            vec![blank(0, None), blank(0, Some("length")), usage()],
        ),
        (
            "a finish with usage",
            vec![blank(0, None), with_usage(blank(0, Some("length")))],
        ),
        (
            "two empty choices",
            vec![
                blank(0, None),
                blank(1, None),
                blank(0, Some("length")),
                blank(1, Some("stop")),
                usage(),
            ],
        ),
        (
            "only choice 1",
            vec![blank(1, None), blank(1, Some("length")), usage()],
        ),
    ];
    let adapters: [&dyn IngressAdapter; 2] = [&AnthropicIngress, &ResponsesIngress];
    for adapter in adapters {
        for (row, chunks) in &rows {
            // Act
            let upstream = stream::iter(chunks.clone().into_iter().map(Ok)).boxed();
            let shown = only_shown_choice(upstream).collect::<Vec<_>>();
            let shown: Result<Vec<ChatChunk>> =
                shown.now_or_never().expect("ready").into_iter().collect();

            // Assert
            assert_eq!(
                rendered(adapter, shown.expect("chunks")),
                rendered(adapter, chunks.clone()),
                "{}, {row}",
                adapter.id()
            );
        }
    }
}
