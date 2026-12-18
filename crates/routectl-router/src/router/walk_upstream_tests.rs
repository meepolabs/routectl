//! The upstream-id exclusion: which chain targets one exact upstream model
//! id covers, the larger-window spare, and the upstream id and window a walk
//! target reads off its chain target.

use std::sync::Arc;

use async_trait::async_trait;
use futures::stream::BoxStream;
use routectl_core::{ChatChunk, ChatRequest, ChatResponse, Error, Provider, Result};
use serde_json::{Value, json};

use super::*;
use crate::config::Config;
use crate::resolved::ResolvedModel;
use crate::router::chain::into_one_dispatch_target;

const SOL: &str = "openai.gpt-5.6-sol";

fn upstream_exclusion(window: Option<u32>) -> Exclusion {
    Exclusion::Upstream {
        upstream: SOL.into(),
        window,
    }
}

fn target<'a>(nickname: &'a str, upstream: &'a str, window: Option<u32>) -> WalkTarget<'a> {
    WalkTarget::fixture("p", None, nickname, 0).sending(upstream, window)
}

/// The exclusion covers every target on the exact upstream id, whatever its
/// nickname, and no target on another id: a regional or global prefix is
/// another id. Each covered target is tallied under the model scope.
#[test]
fn an_upstream_exclusion_covers_the_exact_id_under_every_nickname() {
    let rows = [
        (
            "same id, another nickname",
            target("sol-b", SOL, None),
            false,
        ),
        ("same id, same nickname", target("sol-a", SOL, None), false),
        (
            "another model",
            target("mini", "openai.gpt-5.6-mini", None),
            true,
        ),
        (
            "regional prefix",
            target("sol-us", "us.openai.gpt-5.6-sol", None),
            true,
        ),
        (
            "global prefix",
            target("sol-gl", "global.openai.gpt-5.6-sol", None),
            true,
        ),
        ("bare id", target("sol-bare", "gpt-5.6-sol", None), true),
    ];
    for (name, candidate, admitted) in rows {
        let mut walk = RequestWalk::new();
        walk.exclude(upstream_exclusion(None));

        assert_eq!(walk.admits(&candidate), admitted, "{name}");
        let tallied = u32::from(!admitted);
        assert_eq!(
            walk.excluded_by(),
            ExcludedBy {
                model: tallied,
                ..ExcludedBy::default()
            },
            "{name}"
        );
    }
}

/// A same-upstream target is spared only when both windows are known and
/// its own is strictly larger than the failed entry's.
///
/// Mutation check: make `has_larger_window` return false -> red on the
/// larger-window row.
#[test]
fn only_a_strictly_larger_declared_window_is_spared() {
    let rows = [
        ("larger window", Some(200_000), Some(1_000_000), true),
        ("equal window", Some(200_000), Some(200_000), false),
        ("smaller window", Some(1_000_000), Some(200_000), false),
        ("candidate declares none", Some(200_000), None, false),
        ("failed entry declared none", None, Some(1_000_000), false),
        ("neither declares one", None, None, false),
    ];
    for (name, failed_window, candidate_window, admitted) in rows {
        let mut walk = RequestWalk::new();
        walk.exclude(upstream_exclusion(failed_window));

        let got = walk.admits(&target("sol-wide", SOL, candidate_window));

        assert_eq!(got, admitted, "{name}");
    }
}

struct Undialed;

#[async_trait]
impl Provider for Undialed {
    fn id(&self) -> &'static str {
        "undialed"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("undialed", "unused"))
    }
    async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
        unreachable!("walk targets are never dialed")
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        unreachable!("walk targets are never dialed")
    }
}

/// A walk target sends its configured upstream with its entry's window; a
/// forwarded-credential target sends the client's model instead, and an
/// entry whose window is zero declares none.
#[test]
fn a_walk_target_reads_the_wire_upstream_and_the_entry_window() {
    let cfg = Config::default();
    let own = Arc::new(
        ResolvedModel::new("sol-a", "p", Arc::new(Undialed), SOL).with_context_window(400_000),
    );
    let zero =
        Arc::new(ResolvedModel::new("sol-z", "p", Arc::new(Undialed), SOL).with_context_window(0));
    let mut forwarded = into_one_dispatch_target(Arc::new(ResolvedModel::new(
        "fwd",
        "p",
        Arc::new(Undialed),
        "configured-id",
    )));
    forwarded.use_forwarded_credential = true;
    let chain = [
        into_one_dispatch_target(own),
        into_one_dispatch_target(zero),
        forwarded,
    ];

    let read = |i| {
        let t = WalkTarget::at(&chain, i, &cfg, "client-model").expect("in range");
        (t.upstream(), t.context_window())
    };

    assert_eq!(read(0), (SOL, Some(400_000)));
    assert_eq!(read(1), (SOL, None));
    assert_eq!(read(2), ("client-model", None));
}
